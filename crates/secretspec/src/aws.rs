//! AWS Secrets Manager, read through SecretSpec's `awssm` provider.

use crate::backend::{Backend, ProviderRequest};
use crate::withheld::conflicts;
use async_trait::async_trait;
use cuenv_secrets::{ResolveSecret, SecretError, SecretResolver, SecretSpec};
use secretspec::NativeAddress;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Provider URI: the AWS SDK's own profile and region resolution.
const PROVIDER_URI: &str = "awssm://";

/// Configuration for resolving a single AWS Secrets Manager secret.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AwsSecretConfig {
    /// Secret ARN or friendly name.
    pub secret_id: String,

    /// Optional version ID to retrieve. SecretSpec cannot pin a version, so a
    /// secret that sets this is read by the native resolver.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_id: Option<String>,

    /// Optional version stage to retrieve. Read by the native resolver, like
    /// `version_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_stage: Option<String>,

    /// Optional key to extract from a JSON `SecretString`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub json_key: Option<String>,
}

impl AwsSecretConfig {
    /// Create a new AWS Secrets Manager secret config.
    #[must_use]
    pub fn new(secret_id: impl Into<String>) -> Self {
        Self {
            secret_id: secret_id.into(),
            version_id: None,
            version_stage: None,
            json_key: None,
        }
    }

    /// Whether SecretSpec cannot read this secret as configured.
    fn needs_native(&self) -> bool {
        self.version_id.is_some() || self.version_stage.is_some()
    }

    fn request(&self) -> Result<ProviderRequest, String> {
        if self.secret_id.trim().is_empty() {
            return Err("AWS secretId cannot be empty".to_string());
        }
        // Guard: reading the current version when a pinned one was asked for
        // would return a different secret. The resolver routes those reads to
        // the native resolver before it gets here.
        if self.needs_native() {
            return Err("AWS versionId and versionStage need the native resolver".to_string());
        }
        Ok(ProviderRequest {
            uri: PROVIDER_URI.to_string(),
            address: NativeAddress {
                item: self.secret_id.clone(),
                field: self.json_key.clone(),
                ..NativeAddress::default()
            },
        })
    }
}

/// Resolves secrets from AWS Secrets Manager.
///
/// Uses the AWS SDK's standard credential and region chain (`AWS_*`
/// environment variables, shared config files, profiles, and instance or task
/// roles). The AWS CLI is not required, except for a secret that pins
/// `versionId` or `versionStage` or when the caller withholds an `AWS_*`
/// variable the host sets: those reads go through the native resolver, which
/// runs `aws secretsmanager get-secret-value`.
#[derive(Default)]
pub struct AwsSecretsManagerResolver {
    backend: Backend,
    native: cuenv_aws::AwsSecretsManagerResolver,
}

impl std::fmt::Debug for AwsSecretsManagerResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AwsSecretsManagerResolver")
            .finish_non_exhaustive()
    }
}

impl AwsSecretsManagerResolver {
    /// Create a new AWS Secrets Manager resolver.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn parse_config(name: &str, spec: &SecretSpec) -> Result<AwsSecretConfig, SecretError> {
        serde_json::from_str(&spec.source).map_err(|e| {
            SecretError::resolution_failed(
                name,
                format!("AWS resolver requires structured config: {e}"),
            )
        })
    }
}

#[async_trait]
impl SecretResolver for AwsSecretsManagerResolver {
    fn provider_name(&self) -> &'static str {
        "aws"
    }

    async fn resolve(&self, name: &str, spec: &SecretSpec) -> Result<String, SecretError> {
        self.resolve_with_options(ResolveSecret {
            name,
            spec,
            withheld_env: &BTreeSet::new(),
        })
        .await
    }

    async fn resolve_with_options(
        &self,
        request: ResolveSecret<'_>,
    ) -> Result<String, SecretError> {
        let config = Self::parse_config(request.name, request.spec)?;
        if config.needs_native() || conflicts(request, &["AWS_"]) {
            return self.native.resolve_with_options(request).await;
        }
        let provider_request = config
            .request()
            .map_err(|message| SecretError::resolution_failed(request.name, message))?;
        self.backend.read(request.name, provider_request).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_id_and_json_key_become_item_and_field() {
        let mut config = AwsSecretConfig::new("prod/db");
        config.json_key = Some("password".to_string());
        let request = config.request().unwrap();
        assert_eq!(request.uri, "awssm://");
        assert_eq!(request.address.item, "prod/db");
        assert_eq!(request.address.field.as_deref(), Some("password"));
    }

    #[test]
    fn an_arn_is_passed_through_unchanged() {
        let arn = "arn:aws:secretsmanager:eu-west-1:123456789012:secret:prod/db-AbCdEf";
        assert_eq!(
            AwsSecretConfig::new(arn).request().unwrap().address.item,
            arn
        );
    }

    #[test]
    fn empty_secret_id_is_rejected() {
        assert!(AwsSecretConfig::new("  ").request().is_err());
    }

    #[test]
    fn pinned_versions_need_the_native_resolver() {
        let mut config = AwsSecretConfig::new("prod/db");
        config.version_id = Some("abc".to_string());
        assert!(config.needs_native());
        assert!(config.request().unwrap_err().contains("versionId"));

        let mut config = AwsSecretConfig::new("prod/db");
        config.version_stage = Some("AWSPREVIOUS".to_string());
        assert!(config.needs_native());
        assert!(config.request().is_err());
        assert!(!AwsSecretConfig::new("prod/db").needs_native());
    }

    #[test]
    fn config_reads_camel_case_json() {
        let config: AwsSecretConfig =
            serde_json::from_str(r#"{"secretId":"prod/db","jsonKey":"password"}"#).unwrap();
        assert_eq!(config.json_key.as_deref(), Some("password"));
    }
}
