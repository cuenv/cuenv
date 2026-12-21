//! Homebrew backend for cuenv releases.
//!
//! Generates and pushes Homebrew formulas to a tap repository.

use crate::formula::{AssetKind, BinaryInfo, FormulaData, FormulaGenerator};
use cuenv_release::PackagedArtifact;
use cuenv_release::backends::{BackendContext, PublishResult, ReleaseBackend};
use cuenv_release::error::Result;
use octocrab::Octocrab;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;
use tracing::{debug, info, warn};

/// Configuration for the Homebrew backend.
#[derive(Debug, Clone)]
pub struct HomebrewConfig {
    /// Tap repository in "owner/repo" format (e.g., "cuenv/homebrew-tap")
    pub tap: String,
    /// Formula name (defaults to project name)
    pub formula: String,
    /// License identifier (e.g., "AGPL-3.0-or-later")
    pub license: String,
    /// Project homepage URL
    pub homepage: String,
    /// One-line description (defaults to "<name> - environment management tool")
    pub desc: Option<String>,
    /// What the release's download URLs point at
    pub assets: AssetKind,
    /// GitHub token for pushing to tap (reads from env if not set)
    pub token: Option<String>,
    /// Token environment variable name (default: `HOMEBREW_TAP_TOKEN`)
    pub token_env: String,
    /// Prefix to use when formatting release tag names
    pub tag_prefix: String,
    /// GitHub API base URL (default: `https://api.github.com`)
    pub api_base: Option<String>,
}

impl HomebrewConfig {
    /// Creates a new Homebrew configuration.
    #[must_use]
    pub fn new(tap: impl Into<String>, formula: impl Into<String>) -> Self {
        Self {
            tap: tap.into(),
            formula: formula.into(),
            license: String::new(),
            homepage: String::new(),
            desc: None,
            assets: AssetKind::Archive,
            token: None,
            token_env: "HOMEBREW_TAP_TOKEN".to_string(),
            tag_prefix: String::new(),
            api_base: None,
        }
    }

    /// Sets the GitHub API base URL, for GitHub Enterprise or a test server.
    #[must_use]
    pub fn with_api_base(mut self, api_base: impl Into<String>) -> Self {
        self.api_base = Some(api_base.into());
        self
    }

    /// Sets the license.
    #[must_use]
    pub fn with_license(mut self, license: impl Into<String>) -> Self {
        self.license = license.into();
        self
    }

    /// Sets the homepage.
    #[must_use]
    pub fn with_homepage(mut self, homepage: impl Into<String>) -> Self {
        self.homepage = homepage.into();
        self
    }

    /// Sets the formula description.
    #[must_use]
    pub fn with_desc(mut self, desc: impl Into<String>) -> Self {
        self.desc = Some(desc.into());
        self
    }

    /// Sets what the release's download URLs point at.
    #[must_use]
    pub const fn with_assets(mut self, assets: AssetKind) -> Self {
        self.assets = assets;
        self
    }

    /// Sets the GitHub token directly.
    #[must_use]
    pub fn with_token(mut self, token: impl Into<String>) -> Self {
        self.token = Some(token.into());
        self
    }

    /// Sets the token environment variable name.
    #[must_use]
    pub fn with_token_env(mut self, env_var: impl Into<String>) -> Self {
        self.token_env = env_var.into();
        self
    }

    /// Sets the tag prefix.
    #[must_use]
    pub fn with_tag_prefix(mut self, tag_prefix: impl Into<String>) -> Self {
        self.tag_prefix = tag_prefix.into();
        self
    }

    /// Gets the token, either from config or environment.
    fn get_token(&self) -> Option<String> {
        self.token
            .clone()
            .or_else(|| std::env::var(&self.token_env).ok())
    }
}

/// Parse a tap string into (owner, repo).
fn parse_tap(tap: &str) -> Option<(String, String)> {
    let (owner, repo) = tap.split_once('/')?;
    Some((owner.to_string(), repo.to_string()))
}

/// Homebrew backend for updating tap repositories.
pub struct HomebrewBackend {
    config: HomebrewConfig,
}

impl HomebrewBackend {
    /// Creates a new Homebrew backend.
    #[must_use]
    pub const fn new(config: HomebrewConfig) -> Self {
        Self { config }
    }

    /// Creates formula data from packaged artifacts.
    fn create_formula_data(
        &self,
        ctx: &BackendContext,
        artifacts: &[PackagedArtifact],
    ) -> FormulaData {
        let mut binaries = HashMap::new();

        let base_url = ctx
            .download_base_url
            .as_deref()
            .unwrap_or("https://github.com/OWNER/REPO/releases/download");

        for artifact in artifacts {
            let url = format!(
                "{}/{}{}/{}",
                base_url, self.config.tag_prefix, ctx.version, artifact.archive_name
            );
            binaries.insert(
                artifact.target,
                BinaryInfo {
                    url,
                    sha256: artifact.sha256.clone(),
                },
            );
        }

        // Convert formula name to class name (capitalize first letter)
        let class_name = self
            .config
            .formula
            .chars()
            .enumerate()
            .map(|(i, c)| if i == 0 { c.to_ascii_uppercase() } else { c })
            .collect();

        FormulaData {
            class_name,
            desc: self
                .config
                .desc
                .clone()
                .unwrap_or_else(|| format!("{} - environment management tool", ctx.name)),
            homepage: self.config.homepage.clone(),
            license: self.config.license.clone(),
            version: ctx.version.clone(),
            binaries,
        }
    }

    /// Generates the formula content without publishing.
    #[must_use]
    pub fn generate_formula(&self, ctx: &BackendContext, artifacts: &[PackagedArtifact]) -> String {
        let data = self.create_formula_data(ctx, artifacts);
        FormulaGenerator::generate_for(&data, self.config.assets)
    }

    /// Creates an authenticated Octocrab client.
    fn client(&self) -> Result<Octocrab> {
        let token = self.config.get_token().ok_or_else(|| {
            cuenv_release::error::Error::backend(
                "Homebrew",
                format!(
                    "No token found. Set {} environment variable or provide token in config",
                    self.config.token_env
                ),
                Some(format!(
                    "export {}=<your-github-token>",
                    self.config.token_env
                )),
            )
        })?;

        // octocrab needs a process-level rustls provider before it builds.
        cuenv_core::http::ensure_rustls_crypto_provider()
            .map_err(|e| cuenv_release::error::Error::backend("Homebrew", e.to_string(), None))?;

        let mut builder = Octocrab::builder().personal_token(token);
        if let Some(api_base) = &self.config.api_base {
            builder = builder.base_uri(api_base.as_str()).map_err(|e| {
                cuenv_release::error::Error::backend("Homebrew", e.to_string(), None)
            })?;
        }
        builder
            .build()
            .map_err(|e| cuenv_release::error::Error::backend("Homebrew", e.to_string(), None))
    }

    /// Pushes the formula to the tap repository.
    async fn push_formula(
        &self,
        client: &Octocrab,
        formula_content: &str,
        version: &str,
    ) -> Result<String> {
        let (owner, repo) = parse_tap(&self.config.tap).ok_or_else(|| {
            cuenv_release::error::Error::backend(
                "Homebrew",
                format!(
                    "Invalid tap format: '{}'. Expected 'owner/repo'",
                    self.config.tap
                ),
                None,
            )
        })?;

        let path = format!("Formula/{}.rb", self.config.formula);
        let commit_message = format!("Update {} to {}", self.config.formula, version);

        debug!(
            owner = %owner,
            repo = %repo,
            path = %path,
            "Pushing formula to tap"
        );

        let target = FormulaTarget {
            owner: &owner,
            repo: &repo,
            path: &path,
            message: &commit_message,
        };
        put_with_retry(client, &target, formula_content).await?;

        let formula_url = format!("https://github.com/{owner}/{repo}/blob/main/{path}");

        info!(url = %formula_url, "Formula pushed to tap");

        Ok(formula_url)
    }
}

/// Attempts made to push the formula before giving up.
const PUSH_ATTEMPTS: u32 = 4;

/// Pause before the first retry; each further retry waits one more step.
const PUSH_BACKOFF: Duration = if cfg!(test) {
    Duration::from_millis(1)
} else {
    Duration::from_secs(2)
};

/// Where in the tap a formula goes.
struct FormulaTarget<'a> {
    owner: &'a str,
    repo: &'a str,
    path: &'a str,
    message: &'a str,
}

/// [`put_formula`], retried on transient failures.
async fn put_with_retry(
    client: &Octocrab,
    target: &FormulaTarget<'_>,
    content: &str,
) -> Result<()> {
    let mut attempt = 1;
    loop {
        match put_formula(client, target, content).await {
            Ok(()) => return Ok(()),
            Err(e) if is_transient(&e) && attempt < PUSH_ATTEMPTS => {
                warn!(attempt, error = %describe_error(&e), "Tap request failed; retrying");
                tokio::time::sleep(PUSH_BACKOFF * attempt).await;
                attempt += 1;
            }
            Err(e) => {
                return Err(cuenv_release::error::Error::backend(
                    "Homebrew",
                    format!(
                        "Cannot push {} to {}/{} after {attempt} attempt(s): {}",
                        target.path,
                        target.owner,
                        target.repo,
                        describe_error(&e)
                    ),
                    Some("Check that the tap token can write to the tap repository".to_string()),
                ));
            }
        }
    }
}

/// Creates or updates the formula file. Only a 404 on the lookup means the
/// file does not exist yet; any other failure is returned, never mistaken for
/// a missing file.
async fn put_formula(
    client: &Octocrab,
    target: &FormulaTarget<'_>,
    content: &str,
) -> std::result::Result<(), octocrab::Error> {
    let repos = client.repos(target.owner, target.repo);
    let existing_sha = match repos.get_content().path(target.path).send().await {
        Ok(found) => found.items.first().map(|item| item.sha.clone()),
        Err(e) if status_of(&e) == Some(404) => None,
        Err(e) => return Err(e),
    };
    // octocrab base64-encodes the content itself; pass the formula as text.
    if let Some(sha) = existing_sha {
        debug!(sha = %sha, "Updating existing formula");
        repos
            .update_file(target.path, target.message, content, &sha)
            .branch("main")
            .send()
            .await
            .map(|_| ())
    } else {
        debug!("Creating new formula");
        repos
            .create_file(target.path, target.message, content)
            .branch("main")
            .send()
            .await
            .map(|_| ())
    }
}

/// The HTTP status GitHub answered with, when it answered.
fn status_of(error: &octocrab::Error) -> Option<u16> {
    match error {
        octocrab::Error::GitHub { source, .. } => Some(source.status_code.as_u16()),
        _ => None,
    }
}

/// A failure worth retrying: no usable answer (timeout, dropped connection,
/// an empty or unparsable body) or a 5xx / rate-limit answer.
fn is_transient(error: &octocrab::Error) -> bool {
    match status_of(error) {
        Some(status) => status >= 500 || status == 429,
        None => true,
    }
}

/// The error with its status and underlying cause; octocrab's own `Display`
/// shows only a bare "Serde Error: EOF" for an empty response.
fn describe_error(error: &octocrab::Error) -> String {
    let mut text = match status_of(error) {
        Some(status) => format!("GitHub answered {status}: {error}"),
        None => error.to_string(),
    };
    let mut cause = std::error::Error::source(error);
    while let Some(inner) = cause {
        let _ = write!(text, " (caused by: {inner})");
        cause = inner.source();
    }
    text
}

impl ReleaseBackend for HomebrewBackend {
    fn name(&self) -> &'static str {
        "Homebrew"
    }

    fn publish<'a>(
        &'a self,
        ctx: &'a BackendContext,
        artifacts: &'a [PackagedArtifact],
    ) -> Pin<Box<dyn Future<Output = Result<PublishResult>> + Send + 'a>> {
        Box::pin(async move {
            let formula_content = self.generate_formula(ctx, artifacts);

            debug!(
                formula_name = %self.config.formula,
                formula_len = formula_content.len(),
                "Generated formula"
            );

            if ctx.dry_run.is_dry_run() {
                info!(
                    tap = %self.config.tap,
                    formula = %self.config.formula,
                    "Would update Homebrew formula"
                );
                return Ok(PublishResult::dry_run(
                    "Homebrew",
                    format!(
                        "Would update formula {} in {}",
                        self.config.formula, self.config.tap
                    ),
                ));
            }

            let client = self.client()?;
            let formula_url = self
                .push_formula(&client, &formula_content, &ctx.version)
                .await?;

            Ok(PublishResult::success_with_url(
                "Homebrew",
                format!(
                    "Updated formula {} in {}",
                    self.config.formula, self.config.tap
                ),
                formula_url,
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cuenv_release::{DryRun, Target};

    #[test]
    fn test_parse_tap() {
        let result = parse_tap("cuenv/homebrew-tap");
        assert_eq!(
            result,
            Some(("cuenv".to_string(), "homebrew-tap".to_string()))
        );
    }

    #[test]
    fn test_parse_tap_invalid() {
        assert!(parse_tap("invalid").is_none());
        assert!(parse_tap("").is_none());
    }

    #[test]
    fn test_config_builder() {
        let config = HomebrewConfig::new("owner/tap", "formula")
            .with_license("MIT")
            .with_homepage("https://example.com")
            .with_token_env("MY_TOKEN");

        assert_eq!(config.tap, "owner/tap");
        assert_eq!(config.formula, "formula");
        assert_eq!(config.license, "MIT");
        assert_eq!(config.homepage, "https://example.com");
        assert_eq!(config.token_env, "MY_TOKEN");
    }

    #[test]
    fn test_config_new_defaults() {
        let config = HomebrewConfig::new("owner/tap", "myformula");
        assert_eq!(config.tap, "owner/tap");
        assert_eq!(config.formula, "myformula");
        assert_eq!(config.license, "");
        assert_eq!(config.homepage, "");
        assert!(config.token.is_none());
        assert_eq!(config.token_env, "HOMEBREW_TAP_TOKEN");
    }

    #[test]
    fn test_config_with_token() {
        let config = HomebrewConfig::new("owner/tap", "formula").with_token("my-secret-token");
        assert_eq!(config.token, Some("my-secret-token".to_string()));
    }

    #[test]
    fn test_config_clone() {
        let config = HomebrewConfig::new("owner/tap", "formula")
            .with_license("MIT")
            .with_homepage("https://example.com");
        let cloned = config.clone();
        assert_eq!(config.tap, cloned.tap);
        assert_eq!(config.formula, cloned.formula);
        assert_eq!(config.license, cloned.license);
    }

    #[test]
    fn test_config_debug() {
        let config = HomebrewConfig::new("owner/tap", "formula");
        let debug_str = format!("{config:?}");
        assert!(debug_str.contains("HomebrewConfig"));
        assert!(debug_str.contains("owner/tap"));
        assert!(debug_str.contains("formula"));
    }

    #[test]
    fn test_parse_tap_multiple_slashes() {
        let result = parse_tap("owner/repo/extra");
        // Should only split on first slash
        assert_eq!(
            result,
            Some(("owner".to_string(), "repo/extra".to_string()))
        );
    }

    #[test]
    fn test_parse_tap_org_with_dash() {
        let result = parse_tap("my-org/homebrew-formulas");
        assert_eq!(
            result,
            Some(("my-org".to_string(), "homebrew-formulas".to_string()))
        );
    }

    #[test]
    fn test_backend_name() {
        let config = HomebrewConfig::new("owner/tap", "formula");
        let backend = HomebrewBackend::new(config);
        assert_eq!(backend.name(), "Homebrew");
    }

    #[test]
    fn test_generate_formula_with_artifacts() {
        let config = HomebrewConfig::new("owner/tap", "cuenv")
            .with_license("AGPL-3.0")
            .with_homepage("https://cuenv.io");
        let backend = HomebrewBackend::new(config);

        let ctx = BackendContext {
            name: "cuenv".to_string(),
            version: "1.0.0".to_string(),
            download_base_url: Some("https://github.com/cuenv/cuenv/releases/download".to_string()),
            dry_run: DryRun::No,
        };

        let artifacts = vec![PackagedArtifact {
            target: Target::DarwinArm64,
            archive_name: "cuenv-darwin-arm64.tar.gz".to_string(),
            sha256: "abcdef123456".to_string(),
            archive_path: std::path::PathBuf::from("/tmp/cuenv-darwin-arm64.tar.gz"),
            checksum_path: std::path::PathBuf::from("/tmp/cuenv-darwin-arm64.tar.gz.sha256"),
        }];

        let formula = backend.generate_formula(&ctx, &artifacts);
        assert!(formula.contains("class Cuenv < Formula"));
        assert!(formula.contains("version \"1.0.0\""));
        assert!(formula.contains("abcdef123456"));
        assert!(formula.contains("cuenv-darwin-arm64.tar.gz"));
    }

    #[test]
    fn test_generate_formula_default_base_url() {
        let config = HomebrewConfig::new("owner/tap", "myapp");
        let backend = HomebrewBackend::new(config);

        let ctx = BackendContext {
            name: "myapp".to_string(),
            version: "2.0.0".to_string(),
            download_base_url: None, // Uses default
            dry_run: DryRun::No,
        };

        let artifacts = vec![PackagedArtifact {
            target: Target::LinuxX64,
            archive_name: "myapp-linux-x64.tar.gz".to_string(),
            sha256: "789xyz".to_string(),
            archive_path: std::path::PathBuf::from("/tmp/myapp.tar.gz"),
            checksum_path: std::path::PathBuf::from("/tmp/myapp.tar.gz.sha256"),
        }];

        let formula = backend.generate_formula(&ctx, &artifacts);
        // Should use default base URL
        assert!(formula.contains("https://github.com/OWNER/REPO/releases/download"));
    }

    #[test]
    fn test_generate_formula_capitalizes_class_name() {
        let config = HomebrewConfig::new("owner/tap", "myapp");
        let backend = HomebrewBackend::new(config);

        let ctx = BackendContext {
            name: "myapp".to_string(),
            version: "1.0.0".to_string(),
            download_base_url: None,
            dry_run: DryRun::No,
        };

        let formula = backend.generate_formula(&ctx, &[]);
        assert!(formula.contains("class Myapp < Formula"));
    }

    #[test]
    fn test_generate_formula_with_multiple_artifacts() {
        let config = HomebrewConfig::new("owner/tap", "tool")
            .with_license("MIT")
            .with_homepage("https://tool.dev");
        let backend = HomebrewBackend::new(config);

        let ctx = BackendContext {
            name: "tool".to_string(),
            version: "3.0.0".to_string(),
            download_base_url: Some("https://releases.tool.dev".to_string()),
            dry_run: DryRun::No,
        };

        let artifacts = vec![
            PackagedArtifact {
                target: Target::DarwinArm64,
                archive_name: "tool-darwin-arm64.tar.gz".to_string(),
                sha256: "darwin_hash".to_string(),
                archive_path: std::path::PathBuf::from("/tmp/tool-darwin.tar.gz"),
                checksum_path: std::path::PathBuf::from("/tmp/tool-darwin.tar.gz.sha256"),
            },
            PackagedArtifact {
                target: Target::LinuxX64,
                archive_name: "tool-linux-x64.tar.gz".to_string(),
                sha256: "linux_hash".to_string(),
                archive_path: std::path::PathBuf::from("/tmp/tool-linux.tar.gz"),
                checksum_path: std::path::PathBuf::from("/tmp/tool-linux.tar.gz.sha256"),
            },
        ];

        let formula = backend.generate_formula(&ctx, &artifacts);
        assert!(formula.contains("darwin_hash"));
        assert!(formula.contains("linux_hash"));
        assert!(formula.contains("on_macos do"));
        assert!(formula.contains("on_linux do"));
    }

    #[test]
    fn test_config_get_token_from_direct() {
        let config = HomebrewConfig::new("owner/tap", "formula").with_token("direct-token");
        assert_eq!(config.get_token(), Some("direct-token".to_string()));
    }

    #[test]
    fn test_config_get_token_missing() {
        // Use a unique env var name that won't be set
        let config = HomebrewConfig::new("owner/tap", "formula")
            .with_token_env("CUENV_TEST_HOMEBREW_TOKEN_DEFINITELY_MISSING_12345");
        assert!(config.get_token().is_none());
    }

    #[test]
    fn test_generate_formula_binary_assets_and_desc() {
        let config = HomebrewConfig::new("owner/tap", "cuenv")
            .with_license("AGPL-3.0-or-later")
            .with_homepage("https://github.com/cuenv/cuenv")
            .with_desc("Typed environments")
            .with_assets(AssetKind::Binary);
        let backend = HomebrewBackend::new(config);
        let ctx = BackendContext::new("cuenv", "0.82.0")
            .with_download_url("https://github.com/cuenv/cuenv/releases/download");
        let artifacts = vec![PackagedArtifact {
            target: Target::LinuxX64,
            archive_name: "cuenv-linux-x64".to_string(),
            sha256: "abc".to_string(),
            archive_path: std::path::PathBuf::new(),
            checksum_path: std::path::PathBuf::new(),
        }];

        let formula = backend.generate_formula(&ctx, &artifacts);

        assert!(formula.contains("desc \"Typed environments\""));
        assert!(formula.contains(
            "url \"https://github.com/cuenv/cuenv/releases/download/0.82.0/cuenv-linux-x64\""
        ));
        assert!(formula.contains("bin.install binary => \"cuenv\""));
    }

    /// Serves one GitHub contents API exchange for a formula that does not
    /// exist yet, and returns the JSON body of the request that created it.
    async fn capture_formula_upload() -> (String, tokio::task::JoinHandle<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let handle = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut chunk = [0_u8; 4096];
                let body_start = loop {
                    let read = socket.read(&mut chunk).await.unwrap();
                    request.extend_from_slice(&chunk[..read]);
                    if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        break end + 4;
                    }
                    assert!(read > 0, "connection closed before the headers ended");
                };
                let head = String::from_utf8_lossy(&request[..body_start]).to_lowercase();
                let length: usize = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .map_or(0, |value| value.trim().parse().unwrap());
                while request.len() < body_start + length {
                    let read = socket.read(&mut chunk).await.unwrap();
                    assert!(read > 0, "connection closed before the body ended");
                    request.extend_from_slice(&chunk[..read]);
                }
                let is_put = head.starts_with("put ");
                let (status, body) = if is_put {
                    ("201 Created", "{}")
                } else {
                    ("404 Not Found", r#"{"message":"Not Found"}"#)
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
                if is_put {
                    return String::from_utf8(request[body_start..].to_vec()).unwrap();
                }
            }
        });
        (base, handle)
    }

    /// Answers each request with the next scripted `(status, body)`, repeating
    /// the last one, and records the request lines it saw.
    async fn serve_script(
        script: Vec<(&'static str, &'static str)>,
    ) -> (
        String,
        std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        tokio::task::JoinHandle<()>,
    ) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = std::sync::Arc::clone(&seen);
        let handle = tokio::spawn(async move {
            let mut served = 0_usize;
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut chunk = [0_u8; 4096];
                let body_start = loop {
                    let read = socket.read(&mut chunk).await.unwrap();
                    request.extend_from_slice(&chunk[..read]);
                    if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        break end + 4;
                    }
                    assert!(read > 0, "connection closed before the headers ended");
                };
                let head = String::from_utf8_lossy(&request[..body_start]).to_lowercase();
                let length: usize = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .map_or(0, |value| value.trim().parse().unwrap());
                while request.len() < body_start + length {
                    let read = socket.read(&mut chunk).await.unwrap();
                    assert!(read > 0, "connection closed before the body ended");
                    request.extend_from_slice(&chunk[..read]);
                }
                let method = head.split_whitespace().next().unwrap_or("").to_string();
                log.lock().unwrap().push(method);
                let (status, body) = script[served.min(script.len() - 1)];
                served += 1;
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        (base, seen, handle)
    }

    fn backend_for(base: String) -> HomebrewBackend {
        HomebrewBackend::new(
            HomebrewConfig::new("owner/tap", "cuenv")
                .with_assets(AssetKind::Binary)
                .with_token("test-token")
                .with_api_base(base),
        )
    }

    fn push_args() -> (BackendContext, Vec<PackagedArtifact>) {
        let ctx = BackendContext::new("cuenv", "1.0.0")
            .with_download_url("https://github.com/cuenv/cuenv/releases/download");
        let artifacts = vec![PackagedArtifact {
            target: Target::LinuxX64,
            archive_name: "cuenv-linux-x64".to_string(),
            sha256: "abc".to_string(),
            archive_path: std::path::PathBuf::new(),
            checksum_path: std::path::PathBuf::new(),
        }];
        (ctx, artifacts)
    }

    #[tokio::test]
    async fn a_failed_lookup_is_an_error_not_a_missing_formula() {
        let (base, seen, server) =
            serve_script(vec![("500 Internal Server Error", r#"{"message":"boom"}"#)]).await;
        let (ctx, artifacts) = push_args();
        let error = backend_for(base)
            .publish(&ctx, &artifacts)
            .await
            .expect_err("a 500 must fail the publish");
        server.abort();

        assert!(error.to_string().contains("500"), "{error}");
        let seen = seen.lock().unwrap();
        // octocrab retries 5xx answers itself, so there are at least as many
        // requests as attempts.
        assert!(
            seen.len() >= usize::try_from(PUSH_ATTEMPTS).unwrap(),
            "{seen:?}"
        );
        assert!(seen.iter().all(|method| method == "get"), "{seen:?}");
    }

    #[tokio::test]
    async fn a_forbidden_lookup_is_not_retried() {
        let (base, seen, server) =
            serve_script(vec![("403 Forbidden", r#"{"message":"no access"}"#)]).await;
        let (ctx, artifacts) = push_args();
        let error = backend_for(base)
            .publish(&ctx, &artifacts)
            .await
            .expect_err("a 403 must fail the publish");
        server.abort();

        assert!(error.to_string().contains("403"), "{error}");
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_transient_lookup_failure_is_retried_before_the_formula_is_written() {
        let (base, seen, server) = serve_script(vec![
            ("502 Bad Gateway", ""),
            ("404 Not Found", r#"{"message":"Not Found"}"#),
            ("201 Created", "{}"),
        ])
        .await;
        let (ctx, artifacts) = push_args();
        let _ = backend_for(base).publish(&ctx, &artifacts).await;
        server.abort();

        let seen = seen.lock().unwrap();
        assert_eq!(seen[..3], ["get", "get", "put"], "{seen:?}");
    }

    /// Publishes a formula for `version` to the stub and returns what the
    /// formula generator produced and what the GitHub API was sent.
    async fn pushed_formula(version: &str, sha256: &str) -> (String, String) {
        use base64::Engine;

        let (base, upload) = capture_formula_upload().await;
        let config = HomebrewConfig::new("owner/tap", "cuenv")
            .with_license("AGPL-3.0-or-later")
            .with_homepage("https://github.com/cuenv/cuenv")
            .with_assets(AssetKind::Binary)
            .with_token("test-token")
            .with_api_base(base);
        let backend = HomebrewBackend::new(config);
        let ctx = BackendContext::new("cuenv", version)
            .with_download_url("https://github.com/cuenv/cuenv/releases/download");
        let artifacts = vec![PackagedArtifact {
            target: Target::LinuxX64,
            archive_name: "cuenv-linux-x64".to_string(),
            sha256: sha256.to_string(),
            archive_path: std::path::PathBuf::new(),
            checksum_path: std::path::PathBuf::new(),
        }];
        let formula = backend.generate_formula(&ctx, &artifacts);

        // The stub's `{}` reply is not a valid commit response, so the result
        // is ignored; the request it received is what matters.
        let _ = backend.publish(&ctx, &artifacts).await;

        let request: serde_json::Value = serde_json::from_str(&upload.await.unwrap()).unwrap();
        let content = request["content"].as_str().expect("content field");
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(content)
            .expect("content is base64");
        (
            formula,
            String::from_utf8(decoded).expect("content decodes to text"),
        )
    }

    #[tokio::test]
    async fn test_pushed_formula_decodes_to_the_generated_formula() {
        let (formula, decoded) = pushed_formula("0.82.0", "abc").await;
        // Brew reads the decoded file: it must be the formula itself, not a
        // second layer of base64 (the 0.82.0 bug).
        assert_eq!(decoded, formula);
        assert!(decoded.starts_with("class Cuenv < Formula"));
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(12))]

        /// Whatever the release, the file in the tap is the formula, one layer
        /// of base64 away and no more.
        #[test]
        fn the_pushed_formula_round_trips_for_any_release(
            version in "[0-9]{1,3}\\.[0-9]{1,3}\\.[0-9]{1,3}(-[a-z]{1,6}\\.[0-9]{1,2})?",
            sha256 in "[0-9a-f]{64}",
        ) {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let (formula, decoded) = runtime.block_on(pushed_formula(&version, &sha256));
            proptest::prop_assert!(decoded.contains(&sha256));
            proptest::prop_assert!(decoded.contains(&version));
            proptest::prop_assert_eq!(decoded, formula);
        }
    }
}
