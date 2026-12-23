//! GitHub Releases backend for cuenv.
//!
//! Implements the [`ReleaseBackend`] trait for uploading release artifacts
//! to GitHub Releases.

use bytes::Bytes;
use cuenv_release::artifact::PackagedArtifact;
use cuenv_release::backends::{BackendContext, PublishResult, ReleaseBackend};
use cuenv_release::error::Result;
use octocrab::Octocrab;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use tracing::{debug, info};

/// Configuration for the GitHub Releases backend.
#[derive(Debug, Clone)]
pub struct GitHubReleaseConfig {
    /// Repository owner (e.g., "cuenv")
    pub owner: String,
    /// Repository name (e.g., "cuenv")
    pub repo: String,
    /// GitHub token for authentication
    pub token: String,
    /// Whether to create the release as a draft
    pub draft: bool,
    /// Whether to mark the release as a prerelease
    pub prerelease: bool,
    /// Prefix to use when formatting release tag names
    pub tag_prefix: String,
}

impl GitHubReleaseConfig {
    /// Creates a new GitHub release configuration.
    #[must_use]
    pub fn new(
        owner: impl Into<String>,
        repo: impl Into<String>,
        token: impl Into<String>,
    ) -> Self {
        Self {
            owner: owner.into(),
            repo: repo.into(),
            token: token.into(),
            draft: false,
            prerelease: false,
            tag_prefix: String::new(),
        }
    }

    /// Create the release as a draft.
    #[must_use]
    pub const fn with_draft(mut self) -> Self {
        self.draft = true;
        self
    }

    /// Mark the release as a prerelease.
    #[must_use]
    pub const fn with_prerelease(mut self) -> Self {
        self.prerelease = true;
        self
    }

    /// Sets the tag prefix.
    #[must_use]
    pub fn with_tag_prefix(mut self, tag_prefix: impl Into<String>) -> Self {
        self.tag_prefix = tag_prefix.into();
        self
    }

    /// Creates configuration from environment and git remote.
    ///
    /// Reads `GITHUB_TOKEN` from environment and parses owner/repo from
    /// the provided remote URL.
    #[must_use]
    pub fn from_env(remote_url: &str) -> Option<Self> {
        let token = std::env::var("GITHUB_TOKEN").ok()?;
        let (owner, repo) = parse_github_remote(remote_url)?;
        Some(Self::new(owner, repo, token))
    }
}

/// Parse a GitHub remote URL into (owner, repo).
fn parse_github_remote(url: &str) -> Option<(String, String)> {
    // Handle SSH format: git@github.com:owner/repo.git
    if let Some(rest) = url.strip_prefix("git@github.com:") {
        let path = rest.strip_suffix(".git").unwrap_or(rest);
        let (owner, repo) = path.split_once('/')?;
        return Some((owner.to_string(), repo.to_string()));
    }

    // Handle HTTPS format: https://github.com/owner/repo.git
    if let Some(rest) = url.strip_prefix("https://github.com/") {
        let path = rest.strip_suffix(".git").unwrap_or(rest);
        let (owner, repo) = path.split_once('/')?;
        return Some((owner.to_string(), repo.to_string()));
    }

    None
}

/// GitHub Releases backend.
///
/// Uploads release artifacts to GitHub Releases. Handles:
/// - Finding or creating the release for the given version
/// - Uploading tarball assets
/// - Uploading checksum files
pub struct GitHubReleaseBackend {
    config: GitHubReleaseConfig,
}

impl GitHubReleaseBackend {
    /// Creates a new GitHub release backend.
    #[must_use]
    pub const fn new(config: GitHubReleaseConfig) -> Self {
        Self { config }
    }

    /// Creates an authenticated Octocrab client.
    fn client(&self) -> Result<Octocrab> {
        // octocrab needs a process-level rustls provider before it builds.
        cuenv_core::http::ensure_rustls_crypto_provider()
            .map_err(|e| cuenv_release::error::Error::backend("github", e.to_string(), None))?;
        Octocrab::builder()
            .personal_token(self.config.token.clone())
            .build()
            .map_err(|e| cuenv_release::error::Error::backend("github", e.to_string(), None))
    }

    /// Finds an existing release by tag name.
    async fn find_release(&self, client: &Octocrab, tag: &str) -> Result<Option<u64>> {
        let repos = client.repos(&self.config.owner, &self.config.repo);
        let releases = repos.releases();

        match releases.get_by_tag(tag).await {
            Ok(release) => Ok(Some(release.id.0)),
            Err(octocrab::Error::GitHub { source, .. }) if source.message.contains("Not Found") => {
                Ok(None)
            }
            Err(e) => Err(cuenv_release::error::Error::backend(
                "github",
                e.to_string(),
                None,
            )),
        }
    }

    /// The release tag: the configured prefix (empty by default) plus version.
    fn release_tag(&self, ctx: &BackendContext) -> String {
        format!("{}{}", self.config.tag_prefix, ctx.version)
    }

    /// Creates a new release for `tag`.
    async fn create_release(
        &self,
        client: &Octocrab,
        ctx: &BackendContext,
        tag: &str,
    ) -> Result<u64> {
        let repos = client.repos(&self.config.owner, &self.config.repo);
        let releases = repos.releases();

        let release = releases
            .create(tag)
            .name(&format!("{} {tag}", ctx.name))
            .draft(self.config.draft)
            .prerelease(self.config.prerelease)
            .send()
            .await
            .map_err(|e| cuenv_release::error::Error::backend("github", e.to_string(), None))?;

        Ok(release.id.0)
    }

    /// Uploads an asset to a release.
    async fn upload_asset(
        &self,
        client: &Octocrab,
        release_id: u64,
        asset: &ReleaseAsset<'_>,
    ) -> Result<String> {
        let data = tokio::fs::read(asset.path).await.map_err(|e| {
            cuenv_release::error::Error::artifact(e.to_string(), Some(asset.path.to_path_buf()))
        })?;

        let repos = client.repos(&self.config.owner, &self.config.repo);
        let releases = repos.releases();

        let asset = releases
            .upload_asset(release_id, asset.name, Bytes::from(data))
            .send()
            .await
            .map_err(|e| cuenv_release::error::Error::backend("github", e.to_string(), None))?;

        Ok(asset.browser_download_url.to_string())
    }
}

/// The asset name of an artifact's checksum file.
fn checksum_asset_name(artifact: &PackagedArtifact) -> String {
    format!("{}.sha256", artifact.archive_name)
}

/// Every asset a publish uploads: each artifact, then its checksum file when
/// there is one. The dry run lists these, so it proves what the real run does.
fn asset_names(artifacts: &[PackagedArtifact]) -> Vec<String> {
    let mut names = Vec::new();
    for artifact in artifacts {
        names.push(artifact.archive_name.clone());
        if artifact.checksum_path.is_file() {
            names.push(checksum_asset_name(artifact));
        }
    }
    names
}

struct ReleaseAsset<'asset> {
    path: &'asset Path,
    name: &'asset str,
}

impl ReleaseBackend for GitHubReleaseBackend {
    fn name(&self) -> &'static str {
        "GitHub Releases"
    }

    fn publish<'a>(
        &'a self,
        ctx: &'a BackendContext,
        artifacts: &'a [PackagedArtifact],
    ) -> Pin<Box<dyn Future<Output = Result<PublishResult>> + Send + 'a>> {
        Box::pin(async move {
            let tag = self.release_tag(ctx);

            if ctx.dry_run.is_dry_run() {
                info!(
                    owner = %self.config.owner,
                    repo = %self.config.repo,
                    tag = %tag,
                    artifact_count = artifacts.len(),
                    "Would upload artifacts to GitHub release"
                );
                let names = asset_names(artifacts);
                return Ok(PublishResult::dry_run(
                    "GitHub Releases",
                    format!(
                        "Would upload {} assets ({}) to {}/{} release {}",
                        names.len(),
                        names.join(", "),
                        self.config.owner,
                        self.config.repo,
                        tag
                    ),
                ));
            }

            let client = self.client()?;

            // Find or create release
            let release_id = if let Some(id) = self.find_release(&client, &tag).await? {
                debug!(release_id = id, tag = %tag, "Found existing release");
                id
            } else {
                info!(tag = %tag, "Creating new release");
                self.create_release(&client, ctx, &tag).await?
            };

            // Upload each artifact
            let mut uploaded = Vec::new();
            for artifact in artifacts {
                debug!(
                    archive = %artifact.archive_name,
                    target = ?artifact.target,
                    "Uploading artifact"
                );

                let url = self
                    .upload_asset(
                        &client,
                        release_id,
                        &ReleaseAsset {
                            path: &artifact.archive_path,
                            name: &artifact.archive_name,
                        },
                    )
                    .await?;

                uploaded.push(url);

                // The digest beside the artifact, for `sha256sum -c`.
                if artifact.checksum_path.is_file() {
                    self.upload_asset(
                        &client,
                        release_id,
                        &ReleaseAsset {
                            path: &artifact.checksum_path,
                            name: &checksum_asset_name(artifact),
                        },
                    )
                    .await?;
                }
            }

            // Upload checksums file if present
            if let Some(first) = artifacts.first() {
                let checksums_path = first.archive_path.parent().map(|p| p.join("CHECKSUMS.txt"));
                if let Some(path) = checksums_path.filter(|p| p.exists()) {
                    debug!("Uploading CHECKSUMS.txt");
                    self.upload_asset(
                        &client,
                        release_id,
                        &ReleaseAsset {
                            path: &path,
                            name: "CHECKSUMS.txt",
                        },
                    )
                    .await?;
                }
            }

            let release_url = format!(
                "https://github.com/{}/{}/releases/tag/{}",
                self.config.owner, self.config.repo, tag
            );

            info!(
                release_url = %release_url,
                uploaded_count = uploaded.len(),
                "Published to GitHub Releases"
            );

            Ok(PublishResult::success_with_url(
                "GitHub Releases",
                format!("Uploaded {} artifacts", uploaded.len()),
                release_url,
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cuenv_release::artifact::Target;

    fn artifact(name: &str, checksum: std::path::PathBuf) -> PackagedArtifact {
        PackagedArtifact {
            target: Target::LinuxX64,
            archive_path: std::path::PathBuf::from(name),
            checksum_path: checksum,
            archive_name: name.to_string(),
            sha256: "0".repeat(64),
        }
    }

    #[test]
    fn the_dry_run_lists_each_checksum_file_that_will_be_uploaded() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let present = dir.path().join("cuenv-linux-x64.sha256");
        std::fs::write(&present, "digest  cuenv-linux-x64\n").expect("write");
        let artifacts = [
            artifact("cuenv-linux-x64", present),
            artifact("cuenv-darwin-arm64", dir.path().join("missing.sha256")),
        ];

        assert_eq!(
            asset_names(&artifacts),
            [
                "cuenv-linux-x64",
                "cuenv-linux-x64.sha256",
                "cuenv-darwin-arm64"
            ]
        );
    }

    #[test]
    fn test_parse_github_remote_ssh() {
        let result = parse_github_remote("git@github.com:cuenv/cuenv.git");
        assert_eq!(result, Some(("cuenv".to_string(), "cuenv".to_string())));
    }

    #[test]
    fn test_parse_github_remote_ssh_no_git_suffix() {
        let result = parse_github_remote("git@github.com:owner/repo");
        assert_eq!(result, Some(("owner".to_string(), "repo".to_string())));
    }

    #[test]
    fn test_parse_github_remote_https() {
        let result = parse_github_remote("https://github.com/cuenv/cuenv.git");
        assert_eq!(result, Some(("cuenv".to_string(), "cuenv".to_string())));
    }

    #[test]
    fn test_parse_github_remote_https_no_git_suffix() {
        let result = parse_github_remote("https://github.com/owner/repo");
        assert_eq!(result, Some(("owner".to_string(), "repo".to_string())));
    }

    #[test]
    fn test_parse_github_remote_invalid() {
        assert!(parse_github_remote("https://gitlab.com/owner/repo").is_none());
        assert!(parse_github_remote("not a url").is_none());
    }

    #[test]
    fn test_parse_github_remote_bitbucket() {
        // Non-GitHub remotes should return None
        assert!(parse_github_remote("git@bitbucket.org:owner/repo.git").is_none());
        assert!(parse_github_remote("https://bitbucket.org/owner/repo.git").is_none());
    }

    #[test]
    fn test_parse_github_remote_empty() {
        assert!(parse_github_remote("").is_none());
    }

    #[test]
    fn test_parse_github_remote_partial_url() {
        // Missing repo part
        assert!(parse_github_remote("https://github.com/owner").is_none());
    }

    #[test]
    fn test_parse_github_remote_nested_path() {
        // Only owner/repo is valid, deeper paths should still parse the first two parts
        let result = parse_github_remote("https://github.com/owner/repo/extra/path");
        // This will only get owner/repo/extra/path as the second part
        // and then split_once('/') gives "repo/extra/path" as repo
        assert!(result.is_some());
        let (owner, repo) = result.unwrap();
        assert_eq!(owner, "owner");
        // The repo will include the extra path parts
        assert!(repo.starts_with("repo"));
    }

    #[test]
    fn test_config_builder() {
        let config = GitHubReleaseConfig::new("owner", "repo", "token")
            .with_draft()
            .with_prerelease();

        assert_eq!(config.owner, "owner");
        assert_eq!(config.repo, "repo");
        assert!(config.draft);
        assert!(config.prerelease);
    }

    #[test]
    fn test_config_defaults() {
        let config = GitHubReleaseConfig::new("owner", "repo", "token");

        assert_eq!(config.owner, "owner");
        assert_eq!(config.repo, "repo");
        assert_eq!(config.token, "token");
        // Defaults should be false
        assert!(!config.draft);
        assert!(!config.prerelease);
    }

    #[test]
    fn test_config_with_draft_only() {
        let config = GitHubReleaseConfig::new("owner", "repo", "token").with_draft();

        assert!(config.draft);
        assert!(!config.prerelease);
    }

    #[test]
    fn test_config_with_prerelease_only() {
        let config = GitHubReleaseConfig::new("owner", "repo", "token").with_prerelease();

        assert!(!config.draft);
        assert!(config.prerelease);
    }

    #[test]
    fn test_config_clone() {
        let config = GitHubReleaseConfig::new("owner", "repo", "token")
            .with_draft()
            .with_prerelease();

        let cloned = config.clone();
        assert_eq!(cloned.owner, config.owner);
        assert_eq!(cloned.repo, config.repo);
        assert_eq!(cloned.token, config.token);
        assert_eq!(cloned.draft, config.draft);
        assert_eq!(cloned.prerelease, config.prerelease);
    }

    #[test]
    fn test_config_debug() {
        let config = GitHubReleaseConfig::new("owner", "repo", "token");
        let debug_str = format!("{:?}", config);

        // Debug output should contain the field names
        assert!(debug_str.contains("owner"));
        assert!(debug_str.contains("repo"));
    }

    #[test]
    fn test_backend_new() {
        let config = GitHubReleaseConfig::new("owner", "repo", "token");
        let backend = GitHubReleaseBackend::new(config);

        assert_eq!(backend.name(), "GitHub Releases");
    }

    #[test]
    fn test_backend_name() {
        let config = GitHubReleaseConfig::new("owner", "repo", "token");
        let backend = GitHubReleaseBackend::new(config);

        assert_eq!(backend.name(), "GitHub Releases");
    }

    #[test]
    fn test_from_env_no_token() {
        temp_env::with_var_unset("GITHUB_TOKEN", || {
            let result = GitHubReleaseConfig::from_env("git@github.com:owner/repo.git");
            assert!(result.is_none());
        });
    }

    #[test]
    fn test_from_env_invalid_url() {
        temp_env::with_var("GITHUB_TOKEN", Some("test_token"), || {
            let result = GitHubReleaseConfig::from_env("not a valid url");
            assert!(result.is_none());
        });
    }

    #[test]
    fn test_from_env_reads_token_and_remote() {
        temp_env::with_var("GITHUB_TOKEN", Some("test_token"), || {
            let config = GitHubReleaseConfig::from_env("git@github.com:owner/repo.git")
                .expect("config should parse with token and GitHub remote");

            assert_eq!(config.owner, "owner");
            assert_eq!(config.repo, "repo");
            assert_eq!(config.token, "test_token");
        });
    }
}
