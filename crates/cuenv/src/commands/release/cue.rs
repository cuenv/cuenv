//! `cuenv release cue`: publish the project's CUE module to the registry.
//!
//! The module of the checked-out commit is zipped and pushed to the registry
//! in process. With `--dry-run` the same steps run and stop before anything
//! is written. `--engine cue` runs `cue mod publish` on a recreation of the
//! commit instead.

use cuenv_release::{
    BackendContext, CargoManifest, CueEngine, CueRegistryBackend, CueRegistryConfig, FileListing,
    ReleaseBackend,
};
use std::path::Path;

/// Options for the `release cue` command.
#[derive(Debug, Clone, Default)]
pub struct ReleaseCueOptions {
    /// Project root path.
    pub path: String,
    /// Dry run mode: nothing is published.
    pub dry_run: cuenv_core::DryRun,
    /// Version to release (default: from Cargo.toml).
    pub version: Option<String>,
    /// The program that publishes the module.
    pub engine: CueEngine,
    /// What a dry run reports about the module archive.
    pub listing: FileListing,
}

impl ReleaseCueOptions {
    /// Creates options for the project at `path`.
    #[must_use]
    pub fn new(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            ..Self::default()
        }
    }

    /// Sets dry-run mode.
    #[must_use]
    pub const fn with_dry_run(mut self, dry_run: cuenv_core::DryRun) -> Self {
        self.dry_run = dry_run;
        self
    }

    /// Sets the version to release.
    #[must_use]
    pub fn with_version(mut self, version: Option<String>) -> Self {
        self.version = version;
        self
    }

    /// Sets the publishing engine.
    #[must_use]
    pub const fn with_engine(mut self, engine: CueEngine) -> Self {
        self.engine = engine;
        self
    }

    /// Sets what a dry run reports about the archive.
    #[must_use]
    pub const fn with_listing(mut self, listing: FileListing) -> Self {
        self.listing = listing;
        self
    }
}

/// Execute the `release cue` command.
///
/// # Errors
///
/// Returns an error when `release.backends.cue` is not configured, the
/// version cannot be determined, or publishing fails.
pub async fn execute_release_cue(opts: ReleaseCueOptions) -> cuenv_core::Result<String> {
    let ReleaseCueOptions {
        path,
        dry_run,
        version,
        engine,
        listing,
    } = opts;
    let root = Path::new(&path);
    let release = crate::commands::release::implementation::load_release_config(root)?;
    let cue = release
        .backends
        .as_ref()
        .and_then(|backends| backends.cue.as_ref())
        .ok_or_else(|| {
            cuenv_core::Error::configuration("release.backends.cue is not configured in env.cue")
        })?;
    let manifest = CargoManifest::new(root);
    let version = crate::commands::release::binaries::release_binary_version(version, &manifest)?;

    let backend = CueRegistryBackend::new(
        CueRegistryConfig::new(root)
            .with_module(cue.module.clone())
            .with_engine(engine)
            .with_listing(listing),
    );
    let context = BackendContext::new(release.binary.as_deref().unwrap_or("module"), &version)
        .with_dry_run(dry_run);
    let result = backend
        .publish(&context, &[])
        .await
        .map_err(|e| cuenv_core::Error::configuration(format!("CUE release failed: {e}")))?;
    Ok(format!("{}\n", result.message))
}
