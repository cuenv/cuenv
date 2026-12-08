//! `cuenv release cue`: publish the project's CUE module to the registry.
//!
//! The module of the checked-out commit is recreated in a scratch repository
//! and published with `cue mod publish`. With `--dry-run` the same steps run
//! and `cue mod publish --dry-run` stops before anything is written.

use cuenv_release::ReleaseBackend;
use cuenv_release::{BackendContext, CargoManifest, CueRegistryBackend, CueRegistryConfig};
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
}

/// Execute the `release cue` command.
///
/// # Errors
///
/// Returns an error when `release.backends.cue` is not configured, the
/// version cannot be determined, or `cue mod publish` fails.
pub async fn execute_release_cue(opts: ReleaseCueOptions) -> cuenv_core::Result<String> {
    let ReleaseCueOptions {
        path,
        dry_run,
        version,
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

    let backend =
        CueRegistryBackend::new(CueRegistryConfig::new(root).with_module(cue.module.clone()));
    let context = BackendContext::new(release.binary.as_deref().unwrap_or("module"), &version)
        .with_dry_run(dry_run);
    let result = backend
        .publish(&context, &[])
        .await
        .map_err(|e| cuenv_core::Error::configuration(format!("CUE release failed: {e}")))?;
    Ok(format!("{}\n", result.message))
}
