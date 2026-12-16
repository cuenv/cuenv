//! CUE registry backend: publish the module of the checked-out commit.
//!
//! `cue mod publish` publishes the tracked files of a clean git checkout. A
//! release runs in a workspace that holds build output and caches, so the
//! backend first recreates `HEAD` exactly (files, executable bits and tracked
//! symlinks) in a scratch directory with its own one-commit repository and
//! publishes from there. The repository is read and written in process; the
//! only subprocess is `cue`, which the user asked cuenv to run.
//!
//! Authentication is whatever `cue` finds: `cue login` under the caller's
//! home directory or `CUE_REGISTRY` and its token variables.

use super::{BackendContext, PublishResult, ReleaseBackend};
use crate::artifact::PackagedArtifact;
use crate::error::{Error, Result};
use gix::bstr::ByteSlice;
use gix::object::tree::EntryKind;
use std::collections::BTreeSet;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Command;

const BACKEND: &str = "CUE registry";

/// Settings of the CUE registry backend.
#[derive(Debug, Clone)]
pub struct CueRegistryConfig {
    /// Root of the git checkout that holds `cue.mod`.
    pub root: PathBuf,
    /// Module path the checkout must declare, when the project pins one.
    pub module: Option<String>,
}

impl CueRegistryConfig {
    /// Settings for the checkout at `root`, with no pinned module path.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            module: None,
        }
    }

    /// Requires `cue.mod/module.cue` to declare this module path.
    #[must_use]
    pub fn with_module(mut self, module: Option<String>) -> Self {
        self.module = module;
        self
    }
}

/// Publishes a CUE module with `cue mod publish`.
#[derive(Debug, Clone)]
pub struct CueRegistryBackend {
    config: CueRegistryConfig,
}

impl CueRegistryBackend {
    /// Creates the backend.
    #[must_use]
    pub const fn new(config: CueRegistryConfig) -> Self {
        Self { config }
    }

    /// The module version `cue mod publish` is given for a release.
    #[must_use]
    pub fn module_version(version: &str) -> String {
        format!("v{}", version.trim_start_matches('v'))
    }

    fn publish_blocking(&self, ctx: &BackendContext) -> Result<PublishResult> {
        let module_cue = self.config.root.join("cue.mod/module.cue");
        let declared = declared_module(&module_cue)?;
        if let Some(expected) = &self.config.module
            && declared.split('@').next() != Some(expected.as_str())
        {
            return Err(Error::backend(
                BACKEND,
                format!("cue.mod/module.cue declares `{declared}`, not `{expected}`"),
                Some("Fix release.backends.cue.module or the module file".to_string()),
            ));
        }

        let scratch = tempfile::Builder::new()
            .prefix("cuenv-cue-publish-")
            .tempdir()
            .map_err(|e| backend_error(format!("Cannot create a scratch directory: {e}")))?;
        let tree = scratch.path().join("module");
        let cache = scratch.path().join("cache");
        fs::create_dir_all(&cache)
            .map_err(|e| backend_error(format!("Cannot create the CUE cache: {e}")))?;
        let files = recreate_head(&self.config.root, &tree)?;

        let (version, stdout) = run_cue(ctx, &tree, &cache)?;
        let summary = format!("{declared} {version} ({files} tracked files)");
        let message = if stdout.is_empty() {
            summary
        } else {
            format!("{summary}: {stdout}")
        };
        Ok(if ctx.dry_run.is_dry_run() {
            PublishResult::dry_run(BACKEND, format!("Would publish {message}"))
        } else {
            PublishResult::success(BACKEND, format!("Published {message}"))
        })
    }
}

impl ReleaseBackend for CueRegistryBackend {
    fn name(&self) -> &'static str {
        "cue"
    }

    fn publish<'a>(
        &'a self,
        ctx: &'a BackendContext,
        _artifacts: &'a [PackagedArtifact],
    ) -> Pin<Box<dyn Future<Output = Result<PublishResult>> + Send + 'a>> {
        Box::pin(async move {
            let backend = self.clone();
            let ctx = ctx.clone();
            tokio::task::spawn_blocking(move || backend.publish_blocking(&ctx))
                .await
                .map_err(|e| backend_error(format!("Publish task failed: {e}")))?
        })
    }
}

/// Runs `cue mod publish` in `tree`; returns the version and cue's output.
fn run_cue(ctx: &BackendContext, tree: &Path, cache: &Path) -> Result<(String, String)> {
    let version = CueRegistryBackend::module_version(&ctx.version);
    let mut command = Command::new("cue");
    command.args(["mod", "publish"]);
    if ctx.dry_run.is_dry_run() {
        command.arg("--dry-run");
    }
    let output = command
        .arg(&version)
        .current_dir(tree)
        .env("CUE_CACHE_DIR", cache.join("cue"))
        .env("XDG_CACHE_HOME", cache)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .map_err(|e| {
            Error::backend(
                BACKEND,
                format!("Cannot run `cue`: {e}"),
                Some("Install CUE or put it on PATH".to_string()),
            )
        })?;
    if !output.status.success() {
        return Err(backend_error(format!(
            "`cue mod publish {version}` failed: {}{}",
            String::from_utf8_lossy(&output.stdout).trim(),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }

    Ok((
        version,
        String::from_utf8_lossy(&output.stdout).trim().to_string(),
    ))
}

fn backend_error(message: String) -> Error {
    Error::backend(BACKEND, message, None)
}

/// The `module:` value of `cue.mod/module.cue`.
fn declared_module(module_cue: &Path) -> Result<String> {
    let text = fs::read_to_string(module_cue).map_err(|e| {
        Error::backend(
            BACKEND,
            format!("Cannot read {}: {e}", module_cue.display()),
            Some("Run from the root of a CUE module".to_string()),
        )
    })?;
    text.lines()
        .find_map(|line| {
            let value = line.trim().strip_prefix("module:")?.trim();
            Some(value.trim_matches('"').to_string())
        })
        .filter(|module| !module.is_empty())
        .ok_or_else(|| backend_error(format!("{} has no `module:` field", module_cue.display())))
}

/// Writes `HEAD` of the repository at `root` into `dest` and commits it there
/// as the only commit of a fresh repository, with an index that matches.
/// Returns the number of files written.
pub(crate) fn recreate_head(root: &Path, dest: &Path) -> Result<usize> {
    let git_error = |what: &str, e: &dyn std::fmt::Display| Error::git(format!("{what}: {e}"));
    let source = gix::open(root).map_err(|e| git_error("Cannot open the repository", &e))?;
    let head = source
        .head_commit()
        .map_err(|e| git_error("Cannot read HEAD", &e))?;
    let tree = head
        .tree()
        .map_err(|e| git_error("Cannot read the HEAD tree", &e))?;
    let files = head_files(&source, &tree)?;

    fs::create_dir_all(dest).map_err(|e| git_error("Cannot create the module directory", &e))?;
    let mut target = gix::init(dest).map_err(|e| git_error("Cannot create a repository", &e))?;
    {
        let mut config = target.config_snapshot_mut();
        for (key, value) in [("user.name", "cuenv"), ("user.email", "cuenv@localhost")] {
            config
                .set_raw_value(key, value)
                .map_err(|e| git_error("Cannot set the committer", &e))?;
        }
    }
    let mut editor = target
        .edit_tree(target.empty_tree().id)
        .map_err(|e| git_error("Cannot start a tree", &e))?;

    for (path, kind, data) in &files {
        let relative = gix::path::from_bstr(path.as_bstr())
            .map_err(|e| git_error("Cannot use a path of HEAD", &e))?;
        write_entry(&dest.join(relative), *kind, data)?;
        let blob = target
            .write_blob(data)
            .map_err(|e| git_error("Cannot store a file", &e))?;
        editor
            .upsert(path.clone(), *kind, blob)
            .map_err(|e| git_error("Cannot add a file to the tree", &e))?;
    }
    commit_tree(&target, editor)?;
    Ok(files.len())
}

/// What the registry cannot hold: CUE written against the provider packages
/// cuenv generates for infrastructure (`cue.mod/gen`, never committed). A
/// module that imports one is not tidy, and no consumer could load it.
const GENERATED_IMPORT: &[u8] = b"\"registry.terraform.io/";

/// A file of the `HEAD` tree: its path, kind and content.
type HeadFile = (gix::bstr::BString, EntryKind, Vec<u8>);

/// The files of the `HEAD` tree: regular files and symlinks, minus every
/// file in a directory that holds CUE importing a generated provider package.
fn head_files(source: &gix::Repository, tree: &gix::Tree<'_>) -> Result<Vec<HeadFile>> {
    let git_error = |what: &str, e: &dyn std::fmt::Display| Error::git(format!("{what}: {e}"));
    let mut recorder = gix::traverse::tree::Recorder::default();
    tree.traverse()
        .breadthfirst(&mut recorder)
        .map_err(|e| git_error("Cannot walk the HEAD tree", &e))?;

    let mut files = Vec::new();
    for entry in recorder.records {
        let kind = entry.mode.kind();
        if matches!(kind, EntryKind::Tree | EntryKind::Commit) {
            continue;
        }
        let data = source
            .find_blob(entry.oid)
            .map_err(|e| git_error("Cannot read a file of HEAD", &e))?
            .data
            .clone();
        files.push((entry.filepath, kind, data));
    }

    let excluded: BTreeSet<Vec<u8>> = files
        .iter()
        .filter(|(path, kind, data)| {
            *kind != EntryKind::Link
                && path.ends_with(b".cue")
                && data
                    .windows(GENERATED_IMPORT.len())
                    .any(|window| window == GENERATED_IMPORT)
        })
        .map(|(path, ..)| directory_of(path).to_vec())
        .collect();
    files.retain(|(path, ..)| !excluded.contains(directory_of(path)));
    Ok(files)
}

/// The directory of a path of a Git tree: everything before its last `/`,
/// empty for a file at the root. Tree paths always use `/`, so this reads the
/// bytes and needs no filesystem path.
fn directory_of(path: &gix::bstr::BString) -> &[u8] {
    path.iter()
        .rposition(|byte| *byte == b'/')
        .map_or(&[][..], |slash| &path[..slash])
}

/// Commits the tree of `editor` as the only commit of `target`, and writes an
/// index that matches it so the checkout reads as clean.
fn commit_tree(target: &gix::Repository, mut editor: gix::object::tree::Editor<'_>) -> Result<()> {
    let git_error = |what: &str, e: &dyn std::fmt::Display| Error::git(format!("{what}: {e}"));
    let tree_id = editor
        .write()
        .map_err(|e| git_error("Cannot write the tree", &e))?
        .detach();
    target
        .commit("HEAD", "CUE release source", tree_id, None::<gix::ObjectId>)
        .map_err(|e| git_error("Cannot commit the module", &e))?;
    let mut index = target
        .index_from_tree(&tree_id)
        .map_err(|e| git_error("Cannot build the index", &e))?;
    index
        .write(
            gix::index::write::Options::default(),
            gix_fs::SharedPermissions::default(),
        )
        .map_err(|e| git_error("Cannot write the index", &e))?;
    Ok(())
}

fn write_entry(path: &Path, kind: EntryKind, data: &[u8]) -> Result<()> {
    let io_error = |e: std::io::Error| Error::git(format!("Cannot write {}: {e}", path.display()));
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(io_error)?;
    }
    match kind {
        #[cfg(unix)]
        EntryKind::Link => {
            let target = gix::path::from_byte_slice(data)
                .map_err(std::io::Error::other)
                .map_err(io_error)?;
            std::os::unix::fs::symlink(target, path).map_err(io_error)
        }
        _ => {
            fs::write(path, data).map_err(io_error)?;
            #[cfg(unix)]
            if kind == EntryKind::BlobExecutable {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(path, fs::Permissions::from_mode(0o755)).map_err(io_error)?;
            }
            Ok(())
        }
    }
}

#[cfg(test)]
#[path = "cue_tests.rs"]
mod tests;
