//! CUE registry backend: publish the module of the checked-out commit.
//!
//! Two engines publish the module. The default builds the archive from the
//! `HEAD` commit and pushes it in process with rscue (`cue_rscue.rs`), with no
//! `cue` binary and no subprocess. The fallback, [`CueEngine::Cue`], runs
//! `cue mod publish`, which publishes the tracked files of a clean git
//! checkout: a release runs in a workspace that holds build output and caches,
//! so that engine first recreates `HEAD` exactly (files, executable bits and
//! tracked symlinks) in a scratch directory with its own one-commit
//! repository and publishes from there. The repository is read and written in
//! process; the only subprocess is `cue`, which the user asked cuenv to run.
//!
//! Authentication is the same for both: `cue login` under the caller's home
//! directory (`logins.json`), the Docker config, or `CUE_REGISTRY` and its
//! token variables.

use super::cue_rscue::{self, RscuePublish};
use super::{BackendContext, PublishResult, ReleaseBackend};
use crate::artifact::PackagedArtifact;
use crate::error::{Error, Result};
use gix::bstr::ByteSlice;
use gix::object::tree::EntryKind;
use rscue_loader::{CueModFileParser, ModFileParser, ModuleFile};
use std::collections::BTreeSet;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Command;

const BACKEND: &str = "CUE registry";

/// The program that publishes the module.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CueEngine {
    /// rscue, in process.
    #[default]
    Rscue,
    /// The `cue` binary, kept as a fallback for one release.
    Cue,
}

/// Whether a dry run lists the files of the module archive.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FileListing {
    /// Report the number of files only.
    #[default]
    Count,
    /// Report every file of the archive after the summary.
    Paths,
}

/// Settings of the CUE registry backend.
#[derive(Debug, Clone)]
pub struct CueRegistryConfig {
    /// Root of the git checkout that holds `cue.mod`.
    pub root: PathBuf,
    /// Module path the checkout must declare, when the project pins one.
    pub module: Option<String>,
    /// The program that publishes the module.
    pub engine: CueEngine,
    /// What a dry run reports about the archive.
    pub listing: FileListing,
}

impl CueRegistryConfig {
    /// Settings for the checkout at `root`, with no pinned module path.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            module: None,
            engine: CueEngine::default(),
            listing: FileListing::default(),
        }
    }

    /// Publishes with this engine.
    #[must_use]
    pub const fn with_engine(mut self, engine: CueEngine) -> Self {
        self.engine = engine;
        self
    }

    /// Chooses what a dry run reports about the archive.
    #[must_use]
    pub const fn with_listing(mut self, listing: FileListing) -> Self {
        self.listing = listing;
        self
    }

    /// Requires `cue.mod/module.cue` to declare this module path.
    #[must_use]
    pub fn with_module(mut self, module: Option<String>) -> Self {
        self.module = module;
        self
    }
}

/// Publishes a CUE module to the registry.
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

    /// Checks, without a registry, that `version` is of the major version the
    /// module path declares (`@v1`, or v0 when the path has no suffix): the
    /// publish is refused otherwise, which a release should learn before it
    /// is tagged.
    ///
    /// # Errors
    ///
    /// Returns an error when `cue.mod/module.cue` cannot be read or the
    /// version is of another major.
    pub fn check_module_major(root: &Path, version: &str) -> Result<()> {
        let declared = declared_module(&root.join("cue.mod/module.cue"))?;
        let declared_major = declared
            .major_version
            .as_deref()
            .map_or("0", |major| major.trim_start_matches('v'));
        let release = semver::Version::parse(version.trim_start_matches('v'))
            .map_err(|e| backend_error(format!("`{version}` is not a semantic version: {e}")))?;
        if release.major.to_string() == declared_major {
            return Ok(());
        }
        Err(backend_error(format!(
            "release {version} cannot be published as module `{}`: a module path without `@vN` is major version v0, so a {}.x release needs `@v{}` in cue.mod/module.cue",
            declared.module, release.major, release.major
        )))
    }

    fn publish_blocking(&self, ctx: &BackendContext) -> Result<PublishResult> {
        let module_cue = self.config.root.join("cue.mod/module.cue");
        let declared = declared_module(&module_cue)?.module;
        if let Some(expected) = &self.config.module {
            check_expected_module(&declared, expected)?;
        }

        let scratch = tempfile::Builder::new()
            .prefix("cuenv-cue-publish-")
            .tempdir()
            .map_err(|e| backend_error(format!("Cannot create a scratch directory: {e}")))?;
        let version = Self::module_version(&ctx.version);
        let (files, listed) = match self.config.engine {
            CueEngine::Rscue => {
                tracing::info!("Publishing the CUE module with rscue");
                let registry = cue_rscue::registry_from_env()?;
                let published = cue_rscue::publish(&RscuePublish {
                    root: &self.config.root,
                    scratch: scratch.path(),
                    version: &version,
                    dry_run: ctx.dry_run,
                    registry: &registry,
                    expected_module: self.config.module.as_deref(),
                })?;
                (published.files.len(), Some(published.files))
            }
            CueEngine::Cue => {
                tracing::info!("Publishing the CUE module with the cue binary");
                self.publish_with_cue(ctx, scratch.path(), &version)?
            }
        };
        let summary = format!("{declared} {version} ({files} files)");
        let message = match (&listed, self.config.listing) {
            (Some(paths), FileListing::Paths) if ctx.dry_run.is_dry_run() => {
                format!("{summary}\n{}", paths.join("\n"))
            }
            _ => summary,
        };
        Ok(if ctx.dry_run.is_dry_run() {
            PublishResult::dry_run(BACKEND, format!("Would publish {message}"))
        } else {
            PublishResult::success(BACKEND, format!("Published {message}"))
        })
    }

    /// Runs `cue mod publish` on a recreation of `HEAD`; returns the number of
    /// files and, for a dry run, their paths.
    fn publish_with_cue(
        &self,
        ctx: &BackendContext,
        scratch: &Path,
        version: &str,
    ) -> Result<(usize, Option<Vec<String>>)> {
        let tree = scratch.join("module");
        let cache = scratch.join("cache");
        fs::create_dir_all(&cache)
            .map_err(|e| backend_error(format!("Cannot create the CUE cache: {e}")))?;
        let tracked = recreate_head(&self.config.root, &tree)?;
        // `--json` is a dry run that also prints the archive, so a dry run
        // reports the same file count as the in-process engine.
        let stdout = run_cue(&CueRun {
            version,
            tree: &tree,
            cache: &cache,
            dry_run: ctx.dry_run,
        })?;
        if !ctx.dry_run.is_dry_run() {
            return Ok((tracked, None));
        }
        let files = listed_files(&stdout)?;
        Ok((files.len(), Some(files)))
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

/// What `cue mod publish` is asked to do.
struct CueRun<'a> {
    version: &'a str,
    tree: &'a Path,
    cache: &'a Path,
    dry_run: cuenv_core::DryRun,
}

/// Runs `cue mod publish` in the scratch tree; returns what cue printed.
fn run_cue(run: &CueRun<'_>) -> Result<String> {
    let mut command = Command::new("cue");
    command.args(["mod", "publish"]);
    if run.dry_run.is_dry_run() {
        // Prints the archive as JSON; cue treats that as a dry run.
        command.arg("--json");
    }
    let output = command
        .arg(run.version)
        .current_dir(run.tree)
        .env("CUE_CACHE_DIR", run.cache.join("cue"))
        .env("XDG_CACHE_HOME", run.cache)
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
            "`cue mod publish {}` failed: {}{}",
            run.version,
            String::from_utf8_lossy(&output.stdout).trim(),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// The `files` of the JSON `cue mod publish --json` prints.
fn listed_files(json: &str) -> Result<Vec<String>> {
    let value: serde_json::Value = serde_json::from_str(json)
        .map_err(|e| backend_error(format!("`cue mod publish --json` printed no JSON: {e}")))?;
    value
        .get("files")
        .and_then(serde_json::Value::as_array)
        .map(|files| {
            files
                .iter()
                .filter_map(|file| file.as_str().map(str::to_string))
                .collect()
        })
        .ok_or_else(|| backend_error("`cue mod publish --json` listed no files".to_string()))
}

fn backend_error(message: String) -> Error {
    Error::backend(BACKEND, message, None)
}

/// `cue.mod/module.cue`, read by the module file parser the evaluator and the
/// publisher use, so that formatting, comments and fields such as `custom` can
/// never change which module a release believes it is publishing.
fn declared_module(module_cue: &Path) -> Result<ModuleFile> {
    let text = fs::read_to_string(module_cue).map_err(|e| {
        Error::backend(
            BACKEND,
            format!("Cannot read {}: {e}", module_cue.display()),
            Some("Run from the root of a CUE module".to_string()),
        )
    })?;
    parse_module_file(module_cue, &text)
}

/// Parse the text of a `cue.mod/module.cue`.
pub(super) fn parse_module_file(module_cue: &Path, text: &str) -> Result<ModuleFile> {
    let parsed = CueModFileParser
        .parse_non_strict(module_cue, text)
        .map_err(|e| backend_error(format!("{}: {e}", module_cue.display())))?;
    if parsed.module.is_empty() {
        return Err(backend_error(format!(
            "{} has no `module:` field",
            module_cue.display()
        )));
    }
    Ok(parsed)
}

/// Refuse a module path that is not the one the release configuration names.
pub(super) fn check_expected_module(declared: &str, expected: &str) -> Result<()> {
    if declared.split('@').next() == Some(expected) {
        return Ok(());
    }
    Err(Error::backend(
        BACKEND,
        format!("cue.mod/module.cue declares `{declared}`, not `{expected}`"),
        Some("Fix release.backends.cue.module or the module file".to_string()),
    ))
}

/// Writes `HEAD` of the repository at `root` into `dest` and commits it there
/// as the only commit of a fresh repository, with an index that matches.
/// Returns the number of files written.
pub(crate) fn recreate_head(root: &Path, dest: &Path) -> Result<usize> {
    let git_error = |what: &str, e: &dyn std::fmt::Display| Error::git(format!("{what}: {e}"));
    let snapshot = read_head(root)?;
    write_files(dest, &snapshot.files)?;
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
    for file in &snapshot.files {
        let blob = target
            .write_blob(&file.data)
            .map_err(|e| git_error("Cannot store a file", &e))?;
        editor
            .upsert(file.path.clone(), file.kind, blob)
            .map_err(|e| git_error("Cannot add a file to the tree", &e))?;
    }
    commit_tree(&target, editor)?;
    Ok(snapshot.files.len())
}

/// The `HEAD` commit of a checkout: what a module is published from.
pub(super) struct HeadSnapshot {
    /// The files of the module (see [`head_files`]).
    pub files: Vec<HeadFile>,
    /// The commit id, in hex.
    pub commit: String,
    /// The commit time in seconds since the Unix epoch.
    pub commit_seconds: i64,
    /// The commit's UTC offset in seconds, east of UTC.
    pub commit_offset: i32,
}

/// Reads the `HEAD` commit of the repository at `root` in process.
pub(super) fn read_head(root: &Path) -> Result<HeadSnapshot> {
    let git_error = |what: &str, e: &dyn std::fmt::Display| Error::git(format!("{what}: {e}"));
    let source = gix::open(root).map_err(|e| git_error("Cannot open the repository", &e))?;
    let head = source
        .head_commit()
        .map_err(|e| git_error("Cannot read HEAD", &e))?;
    let tree = head
        .tree()
        .map_err(|e| git_error("Cannot read the HEAD tree", &e))?;
    let time = head
        .time()
        .map_err(|e| git_error("Cannot read the HEAD commit time", &e))?;
    Ok(HeadSnapshot {
        files: head_files(&source, &tree)?,
        commit: head.id().to_string(),
        commit_seconds: time.seconds,
        commit_offset: time.offset,
    })
}

/// Writes `files` under `dest`: contents, executable bits and symlinks.
pub(super) fn write_files(dest: &Path, files: &[HeadFile]) -> Result<()> {
    let git_error = |what: &str, e: &dyn std::fmt::Display| Error::git(format!("{what}: {e}"));
    fs::create_dir_all(dest).map_err(|e| git_error("Cannot create the module directory", &e))?;
    for file in files {
        let relative = gix::path::from_bstr(file.path.as_bstr())
            .map_err(|e| git_error("Cannot use a path of HEAD", &e))?;
        write_entry(&dest.join(relative), file.kind, &file.data)?;
    }
    Ok(())
}

/// What the registry cannot hold: CUE written against the provider packages
/// cuenv generates for infrastructure (`cue.mod/gen`, never committed). A
/// module that imports one is not tidy, and no consumer could load it.
const GENERATED_IMPORT: &[u8] = b"\"registry.terraform.io/";

/// A file of the `HEAD` tree: its path, kind and content.
pub(super) struct HeadFile {
    path: gix::bstr::BString,
    kind: EntryKind,
    data: Vec<u8>,
}

impl HeadFile {
    /// The path within the module, with `/` separators.
    pub(super) fn path(&self) -> String {
        self.path.to_str_lossy().into_owned()
    }
}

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
        files.push(HeadFile {
            path: entry.filepath,
            kind,
            data,
        });
    }

    let excluded: BTreeSet<Vec<u8>> = files
        .iter()
        .filter(|file| {
            file.kind != EntryKind::Link
                && file.path.ends_with(b".cue")
                && file
                    .data
                    .windows(GENERATED_IMPORT.len())
                    .any(|window| window == GENERATED_IMPORT)
        })
        .map(|file| directory_of(&file.path).to_vec())
        .collect();
    files.retain(|file| !excluded.contains(directory_of(&file.path)));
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
