//! Google Cloud Secret Manager, read through SecretSpec's `gcsm` provider.

use crate::backend::{Backend, ProviderRequest};
use crate::withheld::conflicts;
use async_trait::async_trait;
use cuenv_secrets::{ResolveSecret, SecretError, SecretResolver, SecretSpec, is_withheld_env};
use secretspec::NativeAddress;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Configuration for resolving a single Google Cloud Secret Manager secret.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GcpSecretConfig {
    /// Google Cloud project ID. SecretSpec takes the project ID, not the number.
    pub project: String,

    /// Secret Manager secret ID.
    pub secret: String,

    /// Secret version to access.
    #[serde(default = "default_version")]
    pub version: String,

    /// Secret Manager API base URL. SecretSpec cannot change the endpoint, so a
    /// secret that sets this is read by the native resolver.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_url: Option<String>,
}

impl GcpSecretConfig {
    /// Create a new Google Cloud Secret Manager config.
    #[must_use]
    pub fn new(project: impl Into<String>, secret: impl Into<String>) -> Self {
        Self {
            project: project.into(),
            secret: secret.into(),
            version: default_version(),
            api_url: None,
        }
    }

    /// Whether SecretSpec cannot read this secret as configured: a custom
    /// endpoint, or a project number where SecretSpec wants the project ID.
    fn needs_native(&self) -> bool {
        self.api_url.is_some() || !is_project_id(self.project.trim())
    }

    fn request(&self) -> Result<ProviderRequest, String> {
        let project = self.project.trim();
        if project.is_empty() {
            return Err("GCP project cannot be empty".to_string());
        }
        if !is_project_id(project) {
            return Err(format!(
                "GCP project '{project}' is not a project ID; the native resolver reads it"
            ));
        }
        if self.secret.trim().is_empty() {
            return Err("GCP secret cannot be empty".to_string());
        }
        if self.version.trim().is_empty() {
            return Err("GCP secret version cannot be empty".to_string());
        }
        if self.api_url.is_some() {
            return Err("GCP apiUrl needs the native resolver".to_string());
        }
        let version = self.version.trim();
        Ok(ProviderRequest {
            uri: format!("gcsm://{project}"),
            address: NativeAddress {
                item: self.secret.trim().to_string(),
                version: (version != "latest").then(|| version.to_string()),
                ..NativeAddress::default()
            },
        })
    }
}

/// Resolves secrets from Google Cloud Secret Manager.
///
/// Authenticates with Application Default Credentials: a service account file
/// in `GOOGLE_APPLICATION_CREDENTIALS`, the metadata server, or
/// `gcloud auth application-default login`. `GOOGLE_OAUTH_ACCESS_TOKEN` is not
/// read, and the `gcloud` CLI is not required.
///
/// A secret with an `apiUrl` or a project number, a host that sets
/// `GOOGLE_OAUTH_ACCESS_TOKEN`, and a caller that withholds a `GOOGLE_*` or
/// `CLOUDSDK_*` variable the host sets are read by the native resolver, which
/// supports all of those.
pub struct GcpSecretManagerResolver {
    backend: Backend,
    native: cuenv_gcp::GcpSecretManagerResolver,
}

impl std::fmt::Debug for GcpSecretManagerResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GcpSecretManagerResolver")
            .finish_non_exhaustive()
    }
}

impl GcpSecretManagerResolver {
    /// Create a new Google Cloud Secret Manager resolver.
    ///
    /// # Errors
    ///
    /// Returns an error if the native resolver's HTTP client cannot be built.
    pub fn try_new() -> Result<Self, SecretError> {
        Ok(Self {
            backend: Backend::default(),
            native: cuenv_gcp::GcpSecretManagerResolver::try_new()?,
        })
    }

    fn parse_config(name: &str, spec: &SecretSpec) -> Result<GcpSecretConfig, SecretError> {
        serde_json::from_str(&spec.source).map_err(|e| {
            SecretError::resolution_failed(
                name,
                format!("GCP resolver requires structured config: {e}"),
            )
        })
    }
}

#[async_trait]
impl SecretResolver for GcpSecretManagerResolver {
    fn provider_name(&self) -> &'static str {
        "gcp"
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
        // A direct access token in the host environment is what the native
        // resolver uses first; SecretSpec's provider would ignore it.
        let direct_token = !is_withheld_env(request.withheld_env, "GOOGLE_OAUTH_ACCESS_TOKEN")
            && std::env::var_os("GOOGLE_OAUTH_ACCESS_TOKEN").is_some_and(|v| !v.is_empty());
        if config.needs_native() || direct_token || conflicts(request, &["GOOGLE_", "CLOUDSDK_"]) {
            return self.native.resolve_with_options(request).await;
        }
        let provider_request = config
            .request()
            .map_err(|message| SecretError::resolution_failed(request.name, message))?;
        self.backend.read(request.name, provider_request).await
    }
}

/// Whether `project` looks like a project ID (lowercase letters, digits and
/// hyphens, starting with a letter) rather than a project number.
fn is_project_id(project: &str) -> bool {
    project
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_lowercase())
        && project
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn default_version() -> String {
    "latest".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_becomes_the_provider_uri_and_secret_the_item() {
        let request = GcpSecretConfig::new("my-project", "db-password")
            .request()
            .unwrap();
        assert_eq!(request.uri, "gcsm://my-project");
        assert_eq!(request.address.item, "db-password");
        assert_eq!(request.address.version, None);
    }

    #[test]
    fn a_pinned_version_is_passed_and_latest_is_not() {
        let mut config = GcpSecretConfig::new("my-project", "db-password");
        config.version = "7".to_string();
        assert_eq!(
            config.request().unwrap().address.version.as_deref(),
            Some("7")
        );
    }

    #[test]
    fn a_project_number_or_odd_project_is_rejected() {
        assert!(GcpSecretConfig::new("123456789012", "s").request().is_err());
        assert!(GcpSecretConfig::new("My Project", "s").request().is_err());
        assert!(GcpSecretConfig::new("a/b", "s").request().is_err());
        assert!(GcpSecretConfig::new("", "s").request().is_err());
    }

    #[test]
    fn api_url_is_rejected_not_ignored() {
        let mut config = GcpSecretConfig::new("my-project", "db-password");
        config.api_url = Some("http://localhost:8080".to_string());
        assert!(config.request().unwrap_err().contains("apiUrl"));
    }

    #[test]
    fn config_defaults_the_version_to_latest() {
        let config: GcpSecretConfig =
            serde_json::from_str(r#"{"project":"p-12345","secret":"s"}"#).unwrap();
        assert_eq!(config.version, "latest");
    }
}
