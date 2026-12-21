//! Provider detection functions.
//!
//! This module provides functions to detect and instantiate the appropriate
//! providers based on the repository structure and CI environment.

use cuenv_codeowners::provider::CodeOwnersProvider;
use std::path::Path;

#[cfg(feature = "bitbucket")]
use cuenv_bitbucket::BitbucketCodeOwnersProvider;
#[cfg(feature = "buildkite")]
use cuenv_buildkite::BuildkiteCIProvider;
#[cfg(feature = "github")]
use cuenv_github::GitHubCodeOwnersProvider;
#[cfg(feature = "gitlab")]
use cuenv_gitlab::GitLabCodeOwnersProvider;

/// Detect the appropriate CODEOWNERS provider based on repository structure.
///
/// Checks for platform-specific files/directories:
/// - `.github/` directory -> GitHub
/// - `.gitlab-ci.yml` file -> GitLab
/// - `bitbucket-pipelines.yml` file -> Bitbucket
/// - Falls back to GitHub if none detected (when github feature is enabled)
///
/// # Panics
///
/// Panics at compile time if no platform features are enabled.
#[must_use]
pub fn detect_code_owners_provider(repo_root: &Path) -> Box<dyn CodeOwnersProvider> {
    #[cfg(feature = "github")]
    if repo_root.join(".github").is_dir() {
        return Box::new(GitHubCodeOwnersProvider);
    }

    #[cfg(feature = "gitlab")]
    if repo_root.join(".gitlab-ci.yml").exists() {
        return Box::new(GitLabCodeOwnersProvider);
    }

    #[cfg(feature = "bitbucket")]
    if repo_root.join("bitbucket-pipelines.yml").exists() {
        return Box::new(BitbucketCodeOwnersProvider);
    }

    // Fallback to first available provider
    #[cfg(feature = "github")]
    return Box::new(GitHubCodeOwnersProvider);

    #[cfg(all(not(feature = "github"), feature = "gitlab"))]
    return Box::new(GitLabCodeOwnersProvider);

    #[cfg(all(
        not(feature = "github"),
        not(feature = "gitlab"),
        feature = "bitbucket"
    ))]
    return Box::new(BitbucketCodeOwnersProvider);

    #[cfg(not(any(feature = "github", feature = "gitlab", feature = "bitbucket")))]
    compile_error!("At least one platform feature must be enabled (github, gitlab, or bitbucket)");
}

/// Options controlling how the CI provider is resolved.
#[derive(Debug, Default, Clone)]
pub struct ProviderOptions {
    /// Explicit path to a JSON CI context file (`--context-file`).
    pub context_file: Option<std::path::PathBuf>,
    /// Optional base ref for `LocalProvider` when no CI provider is detected (`--from`).
    pub from_ref: Option<String>,
}

/// Resolve the CI provider for a `cuenv ci` run.
///
/// When `options.context_file` is provided, explicitly loads and validates
/// `ContextFileProvider` without checking ambient environment variables and
/// without falling back to `LocalProvider`.
///
/// When `options.context_file` is `None`, delegates to the standard
/// `Buildkite -> GitHub -> LocalProvider` detection chain.
///
/// # Errors
///
/// Returns an error if `options.context_file` is set and the file cannot be
/// read, parsed, or validated.
pub fn resolve_ci_provider(
    options: ProviderOptions,
) -> cuenv_core::Result<std::sync::Arc<dyn cuenv_ci::provider::CIProvider>> {
    if let Some(context_path) = options.context_file {
        let provider = cuenv_ci::provider::ContextFileProvider::from_path(&context_path)?;
        return Ok(std::sync::Arc::new(provider));
    }
    Ok(detect_ci_provider(options.from_ref))
}

/// Detect the appropriate CI provider.
///
/// Tries to detect the CI environment in order:
/// 1. Buildkite (if buildkite feature is enabled)
/// 2. GitHub Actions (if github feature is enabled)
/// 3. Falls back to `LocalProvider` (always available in cuenv-ci)
///
/// A detected provider decides what the run is compared with and ignores
/// `from_ref`. Without one, `from_ref` is the base. Without either, a run
/// with `CI` set is on a CI system cuenv does not recognise and has no base,
/// so it runs its whole pipeline; a local run compares with `HEAD`.
///
/// # Arguments
///
/// * `from_ref` - Optional base ref for local provider (e.g., "main" to compare against)
#[must_use]
#[cfg(feature = "github")]
pub fn detect_ci_provider(
    from_ref: Option<String>,
) -> std::sync::Arc<dyn cuenv_ci::provider::CIProvider> {
    use cuenv_ci::provider::CIProvider;
    use std::sync::Arc;

    // Try Buildkite first (most specific)
    #[cfg(feature = "buildkite")]
    if let Some(provider) = BuildkiteCIProvider::detect() {
        return Arc::new(provider);
    }

    // Try GitHub
    if let Some(provider) = cuenv_github::GitHubCIProvider::detect() {
        return Arc::new(provider);
    }

    // Fall back to local provider
    if let Some(base_ref) = from_ref {
        Arc::new(cuenv_ci::provider::LocalProvider::with_base_ref(base_ref))
    } else {
        // LocalProvider::detect() should always succeed for local environments,
        // but fall back to a default with "main" as base ref if it somehow fails
        Arc::new(
            cuenv_ci::provider::LocalProvider::detect().unwrap_or_else(|| {
                cuenv_ci::provider::LocalProvider::with_base_ref("main".to_string())
            }),
        )
    }
}

/// Detect the appropriate CI provider (no GitHub support).
///
/// # Arguments
///
/// * `from_ref` - Optional base ref for local provider (e.g., "main" to compare against)
#[must_use]
#[cfg(not(feature = "github"))]
pub fn detect_ci_provider(
    from_ref: Option<String>,
) -> std::sync::Arc<dyn cuenv_ci::provider::CIProvider> {
    use cuenv_ci::provider::CIProvider;
    use std::sync::Arc;

    // Try Buildkite first
    #[cfg(feature = "buildkite")]
    if let Some(provider) = BuildkiteCIProvider::detect() {
        return Arc::new(provider);
    }

    // Fall back to local provider
    if let Some(base_ref) = from_ref {
        Arc::new(cuenv_ci::provider::LocalProvider::with_base_ref(base_ref))
    } else {
        // LocalProvider::detect() should always succeed for local environments,
        // but fall back to a default with "main" as base ref if it somehow fails
        Arc::new(
            cuenv_ci::provider::LocalProvider::detect().unwrap_or_else(|| {
                cuenv_ci::provider::LocalProvider::with_base_ref("main".to_string())
            }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    #[cfg(feature = "github")]
    fn test_detect_github() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join(".github")).unwrap();

        let provider = detect_code_owners_provider(temp.path());
        assert_eq!(provider.output_path(), ".github/CODEOWNERS");
    }

    #[test]
    #[cfg(feature = "gitlab")]
    fn test_detect_gitlab() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join(".gitlab-ci.yml"), "").unwrap();

        let provider = detect_code_owners_provider(temp.path());
        assert_eq!(provider.output_path(), "CODEOWNERS");
        assert_eq!(
            provider.section_style(),
            cuenv_codeowners::SectionStyle::Bracket
        );
    }

    #[test]
    #[cfg(feature = "bitbucket")]
    fn test_detect_bitbucket() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("bitbucket-pipelines.yml"), "").unwrap();

        let provider = detect_code_owners_provider(temp.path());
        assert_eq!(provider.output_path(), ".bitbucket/CODEOWNERS");
        assert_eq!(
            provider.section_style(),
            cuenv_codeowners::SectionStyle::Comment
        );
    }

    #[test]
    #[cfg(feature = "github")]
    fn test_detect_default_github() {
        let temp = tempfile::tempdir().unwrap();
        let provider = detect_code_owners_provider(temp.path());
        // Should fall back to GitHub when no platform indicators found
        assert_eq!(provider.output_path(), ".github/CODEOWNERS");
    }

    #[test]
    fn resolve_ci_provider_uses_context_file_over_ambient_ci_env() {
        let temp = tempfile::tempdir().unwrap();
        let ctx_path = temp.path().join("context.json");
        fs::write(
            &ctx_path,
            serde_json::json!({
                "version": "1",
                "provider": "external-ci",
                "event": "push",
                "ref_name": "refs/heads/main",
                "sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "base": { "kind": "no_base", "reason": "manual" }
            })
            .to_string(),
        )
        .unwrap();

        let provider = temp_env::with_vars(
            [
                ("GITHUB_ACTIONS", Some("true")),
                ("GITHUB_REPOSITORY", Some("org/repo")),
                ("BUILDKITE", Some("true")),
            ],
            || {
                resolve_ci_provider(ProviderOptions {
                    context_file: Some(ctx_path),
                    from_ref: None,
                })
            },
        )
        .unwrap();

        assert_eq!(provider.context().provider, "external-ci");
        assert_eq!(
            provider.context().sha,
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        );
    }

    #[test]
    fn resolve_ci_provider_fails_on_bad_context_file_without_fallback() {
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("does-not-exist.json");
        let err = resolve_ci_provider(ProviderOptions {
            context_file: Some(missing),
            from_ref: None,
        });
        assert!(err.is_err());

        let invalid = temp.path().join("invalid.json");
        fs::write(&invalid, r#"{"version":"1","provider":"current"}"#).unwrap();
        let err = resolve_ci_provider(ProviderOptions {
            context_file: Some(invalid),
            from_ref: None,
        });
        assert!(err.is_err());
    }
}
