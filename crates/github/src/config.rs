//! GitHub configuration types and extension traits.
//!
//! This module provides GitHub-specific configuration types and extension traits
//! for working with GitHub Actions CI configuration.

use cuenv_core::ci::{CI, RunnerMapping, StringOrVec};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// GitHub Actions provider configuration.
///
/// This struct is owned by the GitHub crate - it should not be defined in core.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct GitHubConfig {
    /// Display name of the workflow (top-level `name`); defaults to `<project>-<pipeline>`
    pub name: Option<String>,
    /// File stem under `.github/workflows` (without `.yml`); defaults to the sanitized
    /// `<project>-<pipeline>`
    pub file: Option<String>,
    /// Pass `GITHUB_TOKEN` to cuenv steps (default); `false` leaves it out of step environments
    pub token: Option<bool>,
    /// Whether jobs may grant scopes under an explicit empty `permissions: {}`
    pub job_permissions: Option<JobPermissionsPolicy>,
    /// Dynamic display name for workflow runs (emitted as top-level `run-name`)
    pub run_name: Option<String>,
    /// Runner label(s) - single string or array of labels
    pub runner: Option<StringOrVec>,
    /// Runner mapping for matrix dimensions
    pub runners: Option<RunnerMapping>,
    /// Default job timeout in minutes (task-level timeoutMinutes wins)
    pub timeout_minutes: Option<u32>,
    /// Job-level `if` of a thin pipeline's job, which skips the whole pipeline
    #[serde(rename = "if")]
    pub if_condition: Option<String>,
    /// Configurable checkout step (provider, pipeline, task merged in that order)
    pub checkout: Option<cuenv_core::ci::GitHubCheckoutConfig>,
    /// Action pin overrides keyed by `<owner>/<repo>`
    pub pins: Option<std::collections::BTreeMap<String, cuenv_core::ci::GitHubActionPin>>,
    /// Fail sync if any emitted `uses:` step is not pinned to a full 40-char SHA
    pub require_pinned_actions: Option<bool>,
    /// Cachix configuration for Nix caching
    pub cachix: Option<CachixConfig>,
    /// Hestia configuration for GitHub Actions-backed Nix caching
    pub hestia: Option<HestiaConfig>,
    /// Namespace nscloud-cache configuration for Nix store caching
    pub namespace_cache: Option<NamespaceCacheConfig>,
    /// Artifact upload configuration
    pub artifacts: Option<ArtifactsConfig>,
    /// Trusted publishing configuration (OIDC-based, no secrets needed)
    pub trusted_publishing: Option<TrustedPublishingConfig>,
    /// Ceilings for explicitly named token scopes; never grants access.
    /// An explicit empty map emits top-level `permissions: {}` and forbids widening.
    pub permissions: Option<HashMap<String, String>>,
}

/// How jobs may widen an explicit empty workflow-level `permissions: {}`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum JobPermissionsPolicy {
    /// An explicit empty block is a ceiling: a task that needs a scope fails sync (default).
    #[default]
    Ceiling,
    /// The workflow block stays empty and each job gets the scopes its tasks need.
    Inferred,
}

/// Trusted publishing configuration for OIDC-based package publishing.
///
/// Enables publishing to package registries without storing long-lived tokens.
/// Uses short-lived tokens obtained via OIDC from the CI platform.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct TrustedPublishingConfig {
    /// Enable trusted publishing for crates.io
    ///
    /// When enabled, uses `rust-lang/crates-io-auth-action` to obtain
    /// a short-lived token via OIDC for publishing to crates.io.
    pub crates_io: Option<bool>,
    /// Enable trusted publishing for the CUE Registry
    ///
    /// When enabled, uses `cue-labs/registry-login-action` to obtain
    /// a short-lived registry login via GitHub OIDC.
    pub cue_registry: Option<bool>,
}

/// Cachix caching configuration.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CachixConfig {
    /// Cachix cache name
    pub name: String,
    /// Secret name for auth token (defaults to CACHIX_AUTH_TOKEN)
    pub auth_token: Option<String>,
    /// Push filter pattern
    pub push_filter: Option<String>,
}

/// Hestia GitHub Actions cache configuration.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct HestiaConfig {}

/// Namespace nscloud-cache configuration.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct NamespaceCacheConfig {}

/// Artifact upload configuration.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactsConfig {
    /// Paths to upload as artifacts
    pub paths: Option<Vec<String>>,
    /// Behavior when no files found: "warn", "error", or "ignore"
    pub if_no_files_found: Option<String>,
}

/// Extension trait for GitHub-specific configuration operations on [`CI`].
///
/// This trait moves GitHub-specific config merging logic from `cuenv-core`
/// to the GitHub crate where it belongs.
pub trait GitHubConfigExt {
    /// Get merged GitHub config for a specific pipeline.
    ///
    /// Pipeline-specific config overrides CI-level defaults. Fields are merged
    /// with pipeline config taking precedence over global config.
    ///
    /// # Errors
    ///
    /// Returns a configuration error naming the layer (`ci.provider.github` or
    /// the pipeline's `provider.github`) and the field when a layer cannot be
    /// decoded, so one invalid setting never discards the valid ones around it.
    fn github_config_for_pipeline(&self, pipeline_name: &str) -> cuenv_core::Result<GitHubConfig>;
}

/// Decode one `github` provider layer, naming the layer and field on failure.
fn decode_layer(layer: &str, value: &serde_json::Value) -> cuenv_core::Result<GitHubConfig> {
    serde_path_to_error::deserialize::<_, GitHubConfig>(value).map_err(|error| {
        cuenv_core::Error::configuration(format!(
            "invalid GitHub configuration in {layer} at `{}`: {}",
            error.path(),
            error.inner()
        ))
    })
}

impl GitHubConfigExt for CI {
    fn github_config_for_pipeline(&self, pipeline_name: &str) -> cuenv_core::Result<GitHubConfig> {
        let global = match self.provider.as_ref().and_then(|p| p.get("github")) {
            Some(value) => decode_layer("`ci.provider.github`", value)?,
            None => GitHubConfig::default(),
        };

        let pipeline_config = match self
            .pipelines
            .get(pipeline_name)
            .and_then(|p| p.provider.as_ref())
            .and_then(|p| p.get("github"))
        {
            Some(value) => Some(decode_layer(
                &format!("`ci.pipelines.{pipeline_name}.provider.github`"),
                value,
            )?),
            None => None,
        };

        Ok(match pipeline_config {
            Some(pipeline) => {
                let checkout = match (&global.checkout, &pipeline.checkout) {
                    (Some(g), Some(p)) => Some(g.merge(p)),
                    (None, Some(p)) => Some(p.clone()),
                    (Some(g), None) => Some(g.clone()),
                    (None, None) => None,
                };
                let pins = match (&global.pins, &pipeline.pins) {
                    (Some(g), Some(p)) => {
                        let mut merged = g.clone();
                        merged.extend(p.clone());
                        Some(merged)
                    }
                    (None, Some(p)) => Some(p.clone()),
                    (Some(g), None) => Some(g.clone()),
                    (None, None) => None,
                };
                GitHubConfig {
                    name: pipeline.name.clone().or(global.name),
                    file: pipeline.file.clone().or(global.file),
                    token: pipeline.token.or(global.token),
                    job_permissions: pipeline.job_permissions.or(global.job_permissions),
                    run_name: pipeline.run_name.clone().or(global.run_name),
                    runner: pipeline.runner.clone().or(global.runner),
                    runners: pipeline.runners.clone().or(global.runners),
                    if_condition: pipeline.if_condition.clone().or(global.if_condition),
                    timeout_minutes: pipeline.timeout_minutes.or(global.timeout_minutes),
                    checkout,
                    pins,
                    require_pinned_actions: pipeline
                        .require_pinned_actions
                        .or(global.require_pinned_actions),
                    cachix: pipeline.cachix.clone().or(global.cachix),
                    hestia: pipeline.hestia.clone().or(global.hestia),
                    namespace_cache: pipeline.namespace_cache.clone().or(global.namespace_cache),
                    artifacts: pipeline.artifacts.clone().or(global.artifacts),
                    trusted_publishing: pipeline
                        .trusted_publishing
                        .clone()
                        .or(global.trusted_publishing),
                    permissions: pipeline.permissions.clone().or(global.permissions),
                }
            }
            None => global,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cuenv_core::ci::{Pipeline, PipelineTask, TaskRef};
    use serde_json::json;
    use std::collections::BTreeMap;

    #[test]
    fn test_github_config_merge() {
        let ci = CI {
            provider: Some(
                serde_json::from_value(json!({
                    "github": {
                        "runner": "ubuntu-latest",
                        "cachix": {
                            "name": "my-cache"
                        },
                        "hestia": {}
                    }
                }))
                .unwrap(),
            ),
            pipelines: BTreeMap::from([
                (
                    "ci".to_string(),
                    Pipeline {
                        tasks: vec![PipelineTask::Simple(TaskRef::from_name("test"))],
                        provider: Some(
                            serde_json::from_value(json!({
                                "github": {
                                    "runner": "self-hosted"
                                }
                            }))
                            .unwrap(),
                        ),
                        ..Default::default()
                    },
                ),
                (
                    "release".to_string(),
                    Pipeline {
                        tasks: vec![PipelineTask::Simple(TaskRef::from_name("deploy"))],
                        ..Default::default()
                    },
                ),
            ]),
            ..Default::default()
        };

        // Pipeline with override
        let ci_config = ci.github_config_for_pipeline("ci").unwrap();
        assert_eq!(
            ci_config.runner,
            Some(StringOrVec::String("self-hosted".to_string()))
        );
        assert!(ci_config.cachix.is_some()); // Inherited from global
        assert!(ci_config.hestia.is_some()); // Inherited from global

        // Pipeline without override
        let release_config = ci.github_config_for_pipeline("release").unwrap();
        assert_eq!(
            release_config.runner,
            Some(StringOrVec::String("ubuntu-latest".to_string()))
        );
    }

    #[test]
    fn test_github_config_default() {
        let config = GitHubConfig::default();
        assert!(config.runner.is_none());
        assert!(config.runners.is_none());
        assert!(config.cachix.is_none());
        assert!(config.hestia.is_none());
        assert!(config.namespace_cache.is_none());
        assert!(config.artifacts.is_none());
        assert!(config.trusted_publishing.is_none());
        assert!(config.permissions.is_none());
    }

    #[test]
    fn test_trusted_publishing_config_default() {
        let config = TrustedPublishingConfig::default();
        assert!(config.crates_io.is_none());
        assert!(config.cue_registry.is_none());
    }

    #[test]
    fn test_artifacts_config_default() {
        let config = ArtifactsConfig::default();
        assert!(config.paths.is_none());
        assert!(config.if_no_files_found.is_none());
    }

    #[test]
    fn test_namespace_cache_config_serde() {
        let config = NamespaceCacheConfig {};
        let json = serde_json::to_string(&config).unwrap();
        assert_eq!(json, "{}");

        let parsed: NamespaceCacheConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, NamespaceCacheConfig {});
    }

    #[test]
    fn test_hestia_config_serde() -> serde_json::Result<()> {
        let config = HestiaConfig {};
        let json = serde_json::to_string(&config)?;
        assert_eq!(json, "{}");

        let parsed: HestiaConfig = serde_json::from_str(&json)?;
        assert_eq!(parsed, HestiaConfig {});
        Ok(())
    }

    #[test]
    fn test_cachix_config_serde() {
        let config = CachixConfig {
            name: "my-cache".to_string(),
            auth_token: Some("CACHIX_TOKEN".to_string()),
            push_filter: Some(".*".to_string()),
        };
        let json = serde_json::to_string(&config).unwrap();
        assert!(json.contains("my-cache"));
        assert!(json.contains("CACHIX_TOKEN"));

        let parsed: CachixConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.name, "my-cache");
    }

    #[test]
    fn test_github_config_serde() {
        let json = json!({
            "runner": "ubuntu-latest",
            "cachix": {
                "name": "test-cache"
            },
            "hestia": {}
        });
        let config: GitHubConfig = serde_json::from_value(json).unwrap();
        assert_eq!(
            config.runner,
            Some(StringOrVec::String("ubuntu-latest".to_string()))
        );
        assert!(config.cachix.is_some());
        assert!(config.hestia.is_some());
    }

    #[test]
    fn test_github_config_for_nonexistent_pipeline() {
        let ci = CI {
            provider: Some(
                serde_json::from_value(json!({
                    "github": {
                        "runner": "ubuntu-latest"
                    }
                }))
                .unwrap(),
            ),
            ..Default::default()
        };

        // Returns global config when pipeline doesn't exist
        let config = ci.github_config_for_pipeline("nonexistent").unwrap();
        assert_eq!(
            config.runner,
            Some(StringOrVec::String("ubuntu-latest".to_string()))
        );
    }

    #[test]
    fn test_github_config_no_global_config() {
        let ci = CI::default();

        let config = ci.github_config_for_pipeline("any").unwrap();
        // Returns default config when no global config
        assert!(config.runner.is_none());
    }

    #[test]
    fn test_github_config_with_permissions() {
        let mut permissions = HashMap::new();
        permissions.insert("contents".to_string(), "read".to_string());
        permissions.insert("packages".to_string(), "write".to_string());

        let config = GitHubConfig {
            permissions: Some(permissions),
            ..Default::default()
        };

        let perms = config.permissions.unwrap();
        assert_eq!(perms.get("contents"), Some(&"read".to_string()));
        assert_eq!(perms.get("packages"), Some(&"write".to_string()));
    }

    #[test]
    fn test_github_config_equality() {
        let config1 = GitHubConfig {
            runner: Some(StringOrVec::String("ubuntu-latest".to_string())),
            ..Default::default()
        };
        let config2 = GitHubConfig {
            runner: Some(StringOrVec::String("ubuntu-latest".to_string())),
            ..Default::default()
        };
        assert_eq!(config1, config2);
    }

    #[test]
    fn test_trusted_publishing_with_crates_io() {
        let config = TrustedPublishingConfig {
            crates_io: Some(true),
            cue_registry: None,
        };
        assert_eq!(config.crates_io, Some(true));

        let json = serde_json::to_string(&config).unwrap();
        let parsed: TrustedPublishingConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.crates_io, Some(true));
    }

    #[test]
    fn test_trusted_publishing_with_cue_registry() {
        let config = TrustedPublishingConfig {
            crates_io: None,
            cue_registry: Some(true),
        };
        let value = serde_json::to_value(&config).unwrap();
        assert_eq!(
            value.get("cueRegistry").and_then(|value| value.as_bool()),
            Some(true)
        );
        assert!(matches!(
            value.get("cratesIo"),
            Some(serde_json::Value::Null)
        ));

        let parsed: TrustedPublishingConfig = serde_json::from_value(value).unwrap();
        assert_eq!(parsed.cue_registry, Some(true));
    }
    fn ci_with_layers(
        global: Option<serde_json::Value>,
        pipeline: Option<serde_json::Value>,
    ) -> CI {
        CI {
            provider: global
                .map(|github| serde_json::from_value(json!({ "github": github })).unwrap()),
            pipelines: BTreeMap::from([(
                "ci".to_string(),
                Pipeline {
                    tasks: vec![PipelineTask::Simple(TaskRef::from_name("test"))],
                    provider: pipeline
                        .map(|github| serde_json::from_value(json!({ "github": github })).unwrap()),
                    ..Default::default()
                },
            )]),
            ..Default::default()
        }
    }

    #[test]
    fn an_invalid_global_setting_is_an_error_naming_the_layer_and_field() {
        let ci = ci_with_layers(
            Some(json!({ "runner": "self-hosted", "timeoutMinutes": 4_294_967_296_u64 })),
            None,
        );
        let message = ci.github_config_for_pipeline("ci").unwrap_err().to_string();
        assert!(message.contains("`ci.provider.github`"), "{message}");
        assert!(message.contains("timeoutMinutes"), "{message}");
    }

    #[test]
    fn an_invalid_pipeline_setting_is_an_error_naming_the_pipeline() {
        let ci = ci_with_layers(
            Some(json!({ "runner": "self-hosted" })),
            Some(json!({ "timeoutMinutes": 4_294_967_296_u64 })),
        );
        let message = ci.github_config_for_pipeline("ci").unwrap_err().to_string();
        assert!(
            message.contains("`ci.pipelines.ci.provider.github`"),
            "{message}"
        );
        assert!(message.contains("timeoutMinutes"), "{message}");
    }

    #[test]
    fn a_setting_of_the_wrong_type_is_an_error_rather_than_dropping_the_layer() {
        let ci = ci_with_layers(
            Some(json!({ "runner": "self-hosted", "timeoutMinutes": "soon" })),
            None,
        );
        assert!(ci.github_config_for_pipeline("ci").is_err());
    }

    #[test]
    fn valid_layers_still_merge() {
        let ci = ci_with_layers(
            Some(json!({ "runner": "self-hosted", "timeoutMinutes": 25 })),
            Some(json!({ "token": false })),
        );
        let config = ci.github_config_for_pipeline("ci").unwrap();
        assert_eq!(config.timeout_minutes, Some(25));
        assert_eq!(config.token, Some(false));
        assert_eq!(
            config.runner,
            Some(StringOrVec::String("self-hosted".to_string()))
        );
    }
}
