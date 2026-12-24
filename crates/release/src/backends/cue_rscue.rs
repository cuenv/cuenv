//! The in-process CUE publisher: rscue builds the module archive and pushes
//! it to the registry, so no `cue` binary and no subprocess is involved.
//!
//! The module is the `HEAD` commit of the checkout, read with gix. Its files
//! go to a scratch directory (the archive writer reads files from disk), the
//! module is checked for tidiness there, zipped, and handed to rscue's
//! publisher together with the commit's id and time, which the registry
//! records as the module's source.
//!
//! `rscue_loader::vcs` is not used: it runs `git` as a subprocess.

use super::cue::{HeadSnapshot, read_head, write_files};
use crate::error::{Error, Result};
use chrono::{DateTime, FixedOffset};
use rscue_core::{FileSystem, OsFileSystem};
use rscue_loader::modload::{self, CacheRegistry, CheckTidyArgs, TidyOptions};
use rscue_loader::module::{self, Version};
use rscue_loader::publish::{Metadata, PublishMode, PublishOutcome, PutModuleWithOptionsArgs};
use rscue_loader::{
    CueCacheLayout, CueModFileParser, CueRegistryConfig as RscueRegistryConfig, MODULE_FILE,
    ModFileParser, ModuleFile, SourceKind, UreqOciRegistryClient, modzip, semver,
};
use std::cmp::Ordering;
use std::path::Path;

const BACKEND: &str = "CUE registry";

/// What to publish and whether to stop short of the registry.
pub(super) struct RscuePublish<'a> {
    /// Root of the git checkout that holds `cue.mod`.
    pub root: &'a Path,
    /// Scratch directory for the module's files and rscue's cache.
    pub scratch: &'a Path,
    /// The module version, with its `v`.
    pub version: &'a str,
    /// Prepare the archive and manifest without touching the registry.
    pub dry_run: cuenv_core::DryRun,
    /// The registry the module goes to.
    pub registry: &'a RscueRegistryConfig,
    /// The module path the release is configured to publish, when it names one.
    pub expected_module: Option<&'a str>,
}

/// The registry settings of the environment: `CUE_REGISTRY`, `CUE_CONFIG_DIR`
/// and the logins `cue login` saved.
pub(super) fn registry_from_env() -> Result<RscueRegistryConfig> {
    RscueRegistryConfig::from_env()
        .map_err(|e| error(format!("Cannot read the CUE registry settings: {e}")))
}

/// What the registry received, or would receive.
#[derive(Debug)]
pub(super) struct Published {
    /// The files of the module archive, in archive order.
    pub files: Vec<String>,
}

fn error(message: impl Into<String>) -> Error {
    Error::backend(BACKEND, message.into(), None)
}

/// Builds the module archive of `HEAD` and publishes it.
pub(super) fn publish(args: &RscuePublish<'_>) -> Result<Published> {
    let snapshot = read_head(args.root)?;
    let tree = args.scratch.join("module");
    write_files(&tree, &snapshot.files)?;

    let fs = OsFileSystem;
    let parser = CueModFileParser;
    let config = args.registry.clone();
    check_tidy(&tree, &args.scratch.join("cache"), &config)?;

    let module_path = tree.join(MODULE_FILE);
    let source = fs
        .read_source(&module_path)
        .map_err(|e| error(format!("Cannot read {}: {e}", module_path.display())))?;
    let module_file = parser
        .parse_strict(&module_path, &source)
        .map_err(|e| error(format!("{}: {e}", module_path.display())))?;
    // The tree that is published is the one that is checked: the working tree
    // may differ from `HEAD`.
    if let Some(expected) = args.expected_module {
        super::cue::check_expected_module(&module_file.module, expected)?;
    }
    let version = publish_version(&module_file, args.version)?;
    let kind = source_kind(&module_file)?;

    let (zip, metadata) = build_archive(&snapshot, &tree, kind)?;

    let client = UreqOciRegistryClient::new(config);
    // The archive leaves out some tracked files (nested modules, for one), so
    // what a publish reports comes from the archive: a listing run first, which
    // pushes nothing, then the push itself.
    let listing = rscue_loader::publish::put_module_with_options(PutModuleWithOptionsArgs {
        client: &client,
        module: &version,
        zip_bytes: &zip,
        metadata: metadata.as_ref(),
        mode: PublishMode::Json { out_dir: None },
    })
    .map_err(|e| error(format!("Cannot publish the module: {e}")))?;
    let PublishOutcome::Json { files, .. } = listing else {
        return Err(error("The archive listing returned no file names"));
    };
    if !args.dry_run.is_dry_run() {
        rscue_loader::publish::put_module_with_options(PutModuleWithOptionsArgs {
            client: &client,
            module: &version,
            zip_bytes: &zip,
            metadata: metadata.as_ref(),
            mode: PublishMode::Push,
        })
        .map_err(|e| error(format!("Cannot publish the module: {e}")))?;
    }
    Ok(Published { files })
}

/// Zips the module in `tree`; a git source also yields the commit's metadata.
fn build_archive(
    snapshot: &HeadSnapshot,
    tree: &Path,
    kind: SourceKind,
) -> Result<(Vec<u8>, Option<Metadata>)> {
    let fs = OsFileSystem;
    let archive_error =
        |e: &dyn std::fmt::Display| error(format!("Cannot build the module archive: {e}"));
    let mut zip = Vec::new();
    match kind {
        SourceKind::Self_ => {
            modzip::create_from_dir(&mut zip, &fs, tree).map_err(|e| archive_error(&e))?;
            Ok((zip, None))
        }
        SourceKind::Git => {
            let sources: Vec<_> = snapshot
                .files
                .iter()
                .map(|file| {
                    let path = file.path();
                    let source = tree.join(&path);
                    (path, source)
                })
                .collect();
            let archive: Vec<_> = sources
                .iter()
                .map(|(path, source)| modzip::File { path, source })
                .collect();
            modzip::create(&mut zip, &fs, &archive).map_err(|e| archive_error(&e))?;
            Ok((zip, Some(metadata(snapshot)?)))
        }
    }
}

/// The same check `cue mod publish` runs before it packs anything.
fn check_tidy(tree: &Path, cache: &Path, config: &RscueRegistryConfig) -> Result<()> {
    let fs = OsFileSystem;
    let parser = CueModFileParser;
    let layout = CueCacheLayout::from_cue_cache_dir(cache.join("cue"));
    layout
        .validate_root(&fs)
        .map_err(|e| error(format!("Cannot use the CUE cache {}: {e}", cache.display())))?;
    let registry = CacheRegistry::new(UreqOciRegistryClient::new(config.clone()), layout, parser);
    modload::check_tidy(CheckTidyArgs {
        fs: &fs,
        parser: &parser,
        root: tree,
        registry: &registry,
        options: Some(&TidyOptions::default()),
    })
    .map_err(|e| {
        Error::backend(
            BACKEND,
            format!("The module is not tidy: {e}"),
            Some("Run `cue mod tidy` and commit the result".to_string()),
        )
    })
}

/// The commit the registry records as the module's source.
fn metadata(snapshot: &HeadSnapshot) -> Result<Metadata> {
    let offset = FixedOffset::east_opt(snapshot.commit_offset)
        .ok_or_else(|| error("The HEAD commit has an invalid time zone offset"))?;
    let time = DateTime::from_timestamp(snapshot.commit_seconds, 0)
        .ok_or_else(|| error("The HEAD commit has an invalid time"))?
        .with_timezone(&offset);
    Ok(Metadata {
        vcs_type: "git".to_string(),
        vcs_commit: snapshot.commit.clone(),
        vcs_commit_time: Some(time),
    })
}

/// Checks the version the way `cue mod publish` does: valid, canonical, and of
/// the module's major version.
fn publish_version(file: &ModuleFile, version: &str) -> Result<Version> {
    if !semver::is_valid(version) {
        return Err(error(format!(
            "invalid publish version `{version}`; must be a valid semantic version"
        )));
    }
    if semver::canonical(version) != version {
        return Err(error(format!(
            "publish version `{version}` is not in canonical form"
        )));
    }
    let major = file.major_version.as_deref().unwrap_or("v0");
    if semver::major(version) != major {
        return Err(Error::backend(
            BACKEND,
            format!(
                "publish version `{version}` does not match the major version `{major}` of module `{}`; a module path without `@vN` is major version v0, so publishing {wanted}.N.N needs `@{wanted}` in cue.mod/module.cue",
                file.module,
                wanted = semver::major(version)
            ),
            None,
        ));
    }
    module::new_version(&file.qualified_module(), version)
        .map_err(|e| error(format!("Cannot form the module version: {e}")))
}

fn source_kind(file: &ModuleFile) -> Result<SourceKind> {
    if let Some(source) = &file.source {
        return Ok(source.kind);
    }
    let language = file.language.as_ref().map_or("", |lang| &lang.version);
    if semver::compare(language, "v0.9.0-alpha.2") == Ordering::Less {
        return Ok(SourceKind::Self_);
    }
    Err(Error::backend(
        BACKEND,
        "publishing a module requires a `source` field in cue.mod/module.cue".to_string(),
        Some("Add `source: kind: \"git\"`".to_string()),
    ))
}

#[cfg(test)]
#[path = "cue_rscue_tests.rs"]
mod tests;
