//! `cuenv release homebrew`: publish the Homebrew formula for a release whose
//! binaries are already uploaded.
//!
//! `release binaries` builds and packages archives itself. A project that
//! uploads its own bare binaries (one file per platform, named
//! `<binary>-<target>`) points `release.backends.homebrew.assets` at `"binary"`
//! and runs this command after the upload: it downloads each asset from the
//! GitHub release, checksums it, and pushes the formula to the tap.

/// Options for the `release homebrew` command.
#[derive(Debug, Clone, Default)]
pub struct ReleaseHomebrewOptions {
    /// Project root path.
    pub path: String,
    /// Dry run mode: the assets are read and the formula built, nothing is pushed.
    pub dry_run: cuenv_core::DryRun,
    /// Version to release (default: from Cargo.toml).
    pub version: Option<String>,
}

impl ReleaseHomebrewOptions {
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

#[cfg(feature = "homebrew")]
mod imp {
    use super::ReleaseHomebrewOptions;
    use cuenv_release::{
        BackendContext, CargoManifest, PackagedArtifact, ReleaseBackend, ReleaseConfig, Target,
    };
    use sha2::{Digest, Sha256};
    use std::fmt::Write;
    use std::path::{Path, PathBuf};

    pub(super) async fn execute_release_homebrew(
        opts: ReleaseHomebrewOptions,
    ) -> cuenv_core::Result<String> {
        let ReleaseHomebrewOptions {
            path,
            dry_run,
            version,
        } = opts;
        let root = Path::new(&path);
        let release = crate::commands::release::implementation::load_release_config(root)?;
        let manifest = CargoManifest::new(root);
        let version =
            crate::commands::release::binaries::release_binary_version(version, &manifest)?;
        let binary = crate::commands::release::binaries::release_binary_name(
            &manifest,
            release.binary.as_deref(),
        )?;

        let homebrew = release
            .backends
            .as_ref()
            .and_then(|backends| backends.homebrew.as_ref())
            .ok_or_else(|| {
                cuenv_core::Error::configuration(
                    "release.backends.homebrew is not configured in env.cue",
                )
            })?;
        let tap = if homebrew.tap.is_empty() {
            format!("{binary}/homebrew-tap")
        } else {
            homebrew.tap.clone()
        };
        let formula = homebrew.formula.as_deref().unwrap_or(&binary);
        let (owner, repo) = crate::commands::release::binaries::release_repo(root, &release).ok_or_else(|| {
            cuenv_core::Error::configuration(
                "Cannot tell which GitHub repository holds the release: set release.backends.github.repo",
            )
        })?;

        let base_url = format!("https://github.com/{owner}/{repo}/releases/download");
        let tag = format!("{}{version}", release.git.tag_prefix);
        let targets = release_targets(&release)?;
        let artifacts = download_assets(&format!("{base_url}/{tag}"), &binary, &targets).await?;

        let config = crate::commands::release::binaries::homebrew_config(&tap, formula, &release)
            .with_assets(cuenv_homebrew::AssetKind::Binary);
        let backend = cuenv_homebrew::HomebrewBackend::new(config);
        let context = BackendContext::new(&binary, &version)
            .with_dry_run(dry_run)
            .with_download_url(base_url);

        let formula_text = backend.generate_formula(&context, &artifacts);
        let result = backend.publish(&context, &artifacts).await.map_err(|e| {
            cuenv_core::Error::configuration(format!("Homebrew release failed: {e}"))
        })?;

        let mut output = format!("{}\n", result.message);
        if let Some(url) = &result.url {
            let _ = writeln!(output, "{url}");
        }
        if dry_run.is_dry_run() {
            let _ = write!(output, "\n{formula_text}");
        }
        Ok(output)
    }

    fn release_targets(release: &ReleaseConfig) -> cuenv_core::Result<Vec<Target>> {
        crate::commands::release::binaries::release_binary_targets(None, &release.targets)
    }

    /// Downloads `<binary>-<target>` of each target from the release at
    /// `release_url`, and checksums it.
    async fn download_assets(
        release_url: &str,
        binary: &str,
        targets: &[Target],
    ) -> cuenv_core::Result<Vec<PackagedArtifact>> {
        let client = reqwest::Client::new();
        let mut artifacts = Vec::with_capacity(targets.len());
        for target in targets {
            let asset = format!("{binary}-{}", target.short_id());
            let sha256 =
                checksum_asset(&client, *target, &format!("{release_url}/{asset}")).await?;
            artifacts.push(PackagedArtifact {
                target: *target,
                archive_path: PathBuf::new(),
                checksum_path: PathBuf::new(),
                archive_name: asset,
                sha256,
            });
        }
        Ok(artifacts)
    }

    /// Downloads the asset at `url`, refuses it unless it is portable, and
    /// returns its checksum. A formula must never point at a binary that only
    /// runs where it was built.
    async fn checksum_asset(
        client: &reqwest::Client,
        target: Target,
        url: &str,
    ) -> cuenv_core::Result<String> {
        let fetch_error = |e: reqwest::Error| {
            cuenv_core::Error::configuration(format!("Failed to download {url}: {e}"))
        };
        let mut response = client
            .get(url)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(fetch_error)?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(fetch_error)? {
            bytes.extend_from_slice(&chunk);
        }
        cuenv_release::ensure_built_for(&bytes, target, url)
            .map_err(|e| cuenv_core::Error::configuration(e.to_string()))?;
        cuenv_release::ensure_portable(&bytes, url)
            .map_err(|e| cuenv_core::Error::configuration(e.to_string()))?;
        Ok(hex::encode(Sha256::digest(&bytes)))
    }
}

/// Execute the `release homebrew` command.
///
/// # Errors
///
/// Returns an error when `release.backends.homebrew` is not configured, an
/// asset of the release cannot be downloaded, or the tap cannot be updated.
#[cfg(feature = "homebrew")]
pub async fn execute_release_homebrew(opts: ReleaseHomebrewOptions) -> cuenv_core::Result<String> {
    imp::execute_release_homebrew(opts).await
}

/// Without the `homebrew` feature the command has nothing to publish with.
///
/// # Errors
///
/// Always fails: this build does not include the Homebrew backend.
#[cfg(not(feature = "homebrew"))]
pub fn execute_release_homebrew(
    _opts: ReleaseHomebrewOptions,
) -> impl std::future::Future<Output = cuenv_core::Result<String>> {
    std::future::ready(Err(cuenv_core::Error::configuration(
        "This cuenv build does not include the Homebrew backend",
    )))
}
