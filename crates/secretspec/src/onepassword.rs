//! 1Password, read through SecretSpec's `onepassword` provider (the `op` CLI),
//! or through cuenv's native SDK resolver where there is no `op`.

use crate::backend::{Backend, ProviderRequest};
use crate::onepassword_cli::CliResolver;
use crate::withheld::conflicts;
use async_trait::async_trait;
use cuenv_secrets::{ResolveSecret, SecretError, SecretResolver, SecretSpec, SecureSecret};
use secretspec::NativeAddress;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, OnceLock};

/// Provider URI. The vault comes from each reference, so none is named here.
const PROVIDER_URI: &str = "onepassword://";

/// Configuration for 1Password secret resolution.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OnePasswordConfig {
    /// Secret reference: `op://vault/item/field` or `op://vault/item/section/field`.
    #[serde(rename = "ref")]
    pub reference: String,
}

impl OnePasswordConfig {
    /// Create a new 1Password secret config.
    #[must_use]
    pub fn new(reference: impl Into<String>) -> Self {
        Self {
            reference: reference.into(),
        }
    }

    fn request(&self) -> Result<ProviderRequest, String> {
        Ok(ProviderRequest {
            uri: PROVIDER_URI.to_string(),
            address: parse_reference(&self.reference)?,
        })
    }
}

/// Split an `op://` reference into SecretSpec's coordinates.
fn parse_reference(reference: &str) -> Result<NativeAddress, String> {
    let path = reference
        .strip_prefix("op://")
        .ok_or_else(|| "a 1Password reference must start with op://".to_string())?;
    if path.contains('?') {
        return Err(
            "1Password reference attributes (for example ?attribute=otp) are not supported; \
             reference a field of the item instead"
                .to_string(),
        );
    }
    let parts: Vec<&str> = path.split('/').collect();
    if parts.iter().any(|part| part.trim().is_empty()) {
        return Err(
            "a 1Password reference must be op://vault/item/field or op://vault/item/section/field"
                .to_string(),
        );
    }
    let (vault, item, section, field) = match parts.as_slice() {
        [vault, item, field] => (vault, item, None, field),
        [vault, item, section, field] => (vault, item, Some(section), field),
        _ => {
            return Err("a 1Password reference must be op://vault/item/field or \
                 op://vault/item/section/field"
                .to_string());
        }
    };
    Ok(NativeAddress {
        item: (*item).to_string(),
        field: Some((*field).to_string()),
        vault: Some((*vault).to_string()),
        section: section.map(|section| (*section).to_string()),
        version: None,
    })
}

/// Resolves secrets from 1Password with the `op` CLI.
///
/// Authentication is the CLI's: `OP_SERVICE_ACCOUNT_TOKEN`, a Connect server,
/// or the desktop app integration. The `source` of a [`SecretSpec`] is a
/// JSON-encoded [`OnePasswordConfig`] or a plain reference.
#[derive(Default)]
pub struct OnePasswordResolver {
    backend: Backend,
    /// Direct `op read`, for what the SecretSpec provider cannot express.
    cli: CliResolver,
    /// cuenv's native resolver, built on first use: it reads through the
    /// 1Password WASM SDK when a service account token is set and the SDK is
    /// installed (`cuenv secrets setup onepassword`).
    sdk: OnceLock<Result<Arc<cuenv_1password::secrets::OnePasswordResolver>, String>>,
}

impl std::fmt::Debug for OnePasswordResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OnePasswordResolver")
            .finish_non_exhaustive()
    }
}

impl OnePasswordResolver {
    fn native_sdk(
        &self,
        name: &str,
    ) -> Result<Arc<cuenv_1password::secrets::OnePasswordResolver>, SecretError> {
        self.sdk
            .get_or_init(|| {
                cuenv_1password::secrets::OnePasswordResolver::try_new()
                    .map(Arc::new)
                    .map_err(|e| e.to_string())
            })
            .clone()
            .map_err(|message| SecretError::resolution_failed(name, message))
    }

    async fn resolve_with_cli(
        &self,
        request: ResolveSecret<'_>,
        reference: &str,
    ) -> Result<String, SecretError> {
        if let Some(secret) = self.cli.ensure_authenticated(request, reference).await? {
            return Ok(secret);
        }
        self.cli.resolve(request, reference).await
    }

    /// Create a new 1Password resolver.
    ///
    /// # Errors
    ///
    /// Never fails today; the signature matches the other resolvers, whose
    /// construction can.
    pub fn try_new() -> Result<Self, SecretError> {
        Ok(Self::default())
    }
}

/// Whether `OP_SERVICE_ACCOUNT_TOKEN` is set and no `op` executable is on `PATH`.
///
/// That is the setup the 1Password SDK mode serves: a CI runner with a service
/// account and no CLI.
fn service_account_without_op() -> bool {
    std::env::var_os("OP_SERVICE_ACCOUNT_TOKEN").is_some_and(|token| !token.is_empty())
        && !op_on_path()
}

fn op_on_path() -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|directory| {
        let candidate = directory.join("op");
        candidate.is_file() || candidate.with_extension("exe").is_file()
    })
}

/// The `op://` reference of a spec: a JSON [`OnePasswordConfig`] or the bare reference.
fn config_reference(spec: &SecretSpec) -> String {
    serde_json::from_str::<OnePasswordConfig>(&spec.source)
        .map_or_else(|_| spec.source.clone(), |config| config.reference)
}

#[async_trait]
impl SecretResolver for OnePasswordResolver {
    fn provider_name(&self) -> &'static str {
        "onepassword"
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
        // A service account without `op` on the runner: the native resolver
        // reads through the 1Password SDK, as it always has.
        if service_account_without_op() {
            return self
                .native_sdk(request.name)?
                .resolve_with_options(request)
                .await;
        }
        let reference = config_reference(request.spec);
        // SecretSpec reads `OP_*` from this process and rejects `?attribute=`
        // references; `op read` handles both, with reserved names removed.
        if conflicts(request, &["OP_"]) || reference.contains('?') {
            return self.resolve_with_cli(request, &reference).await;
        }
        let config = OnePasswordConfig::new(reference);
        let provider_request = config
            .request()
            .map_err(|message| SecretError::resolution_failed(request.name, message))?;
        self.backend.read(request.name, provider_request).await
    }

    /// The SDK resolves a whole batch in one call; the CLI path reads each
    /// secret on its own.
    async fn resolve_batch(
        &self,
        secrets: &HashMap<String, SecretSpec>,
    ) -> Result<HashMap<String, SecureSecret>, SecretError> {
        if service_account_without_op() {
            return self.native_sdk("onepassword")?.resolve_batch(secrets).await;
        }
        let reads = secrets.iter().map(|(name, spec)| async move {
            let value = self.resolve_secure(name, spec).await?;
            Ok::<_, SecretError>((name.clone(), value))
        });
        Ok(futures::future::try_join_all(reads)
            .await?
            .into_iter()
            .collect())
    }

    fn supports_native_batch(&self) -> bool {
        service_account_without_op()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(reference: &str) -> NativeAddress {
        parse_reference(reference).unwrap()
    }

    #[test]
    fn three_part_reference_names_vault_item_and_field() {
        let address = address("op://Production/Database/password");
        assert_eq!(address.vault.as_deref(), Some("Production"));
        assert_eq!(address.item, "Database");
        assert_eq!(address.field.as_deref(), Some("password"));
        assert_eq!(address.section, None);
    }

    #[test]
    fn four_part_reference_adds_the_section() {
        let address = address("op://Production/Database/Credentials/password");
        assert_eq!(address.section.as_deref(), Some("Credentials"));
        assert_eq!(address.field.as_deref(), Some("password"));
    }

    #[test]
    fn names_keep_their_case_and_spaces() {
        let address = address("op://Rawkode Academy/My Item/api key");
        assert_eq!(address.vault.as_deref(), Some("Rawkode Academy"));
        assert_eq!(address.item, "My Item");
        assert_eq!(address.field.as_deref(), Some("api key"));
    }

    #[test]
    fn malformed_references_are_rejected() {
        for reference in [
            "Production/Database/password",
            "op://Production/Database",
            "op://a/b/c/d/e",
            "op://Production//password",
            "op://",
            "op://Production/Database/password?attribute=otp",
        ] {
            assert!(parse_reference(reference).is_err(), "{reference}");
        }
    }

    #[test]
    fn config_reads_a_json_ref() {
        let config: OnePasswordConfig =
            serde_json::from_str(r#"{"ref":"op://Production/Database/password"}"#).unwrap();
        assert_eq!(config.reference, "op://Production/Database/password");
    }

    #[test]
    fn request_uses_the_hostless_provider_uri() {
        let request = OnePasswordConfig::new("op://v/i/f").request().unwrap();
        assert_eq!(request.uri, "onepassword://");
    }
}
