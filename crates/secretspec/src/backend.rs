//! The bridge to SecretSpec's synchronous `Provider` trait.

use cuenv_secrets::SecretError;
use secretspec::{Address, NativeAddress, Provider};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// One secret to read: which provider (a SecretSpec provider URI) and the
/// provider's own coordinates for the secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderRequest {
    /// SecretSpec provider URI, for example `infisical://app.infisical.com/<project>?env=prod`.
    pub uri: String,
    /// Coordinates of the secret in that provider.
    pub address: NativeAddress,
}

/// Providers built so far, keyed by URI.
///
/// A provider holds the state worth sharing (an Infisical access token, an AWS
/// client, a one-time `op whoami` check), so every secret that names the same
/// URI reuses one instance. Construction is lazy and performs no I/O.
#[derive(Default)]
pub struct Backend {
    providers: Arc<ProviderCache>,
}

/// Providers keyed by URI.
type ProviderCache = Mutex<HashMap<String, Arc<dyn Provider>>>;

impl Backend {
    /// Read one secret.
    ///
    /// SecretSpec providers are synchronous and may block on the network or a
    /// child process, so the read runs on the blocking pool.
    pub async fn read(&self, name: &str, request: ProviderRequest) -> Result<String, SecretError> {
        let providers = Arc::clone(&self.providers);
        let owned_name = name.to_string();
        tokio::task::spawn_blocking(move || read_blocking(&providers, &owned_name, &request))
            .await
            .map_err(|e| {
                SecretError::resolution_failed(name, format!("the secret read task failed: {e}"))
            })?
    }
}

fn read_blocking(
    providers: &ProviderCache,
    name: &str,
    request: &ProviderRequest,
) -> Result<String, SecretError> {
    let provider = provider_for(providers, name, &request.uri)?;
    let value = provider
        .get(Address::Native(&request.address))
        .map_err(|e| SecretError::resolution_failed(name, e.to_string()))?;
    let Some(value) = value else {
        return Err(SecretError::NotFound {
            name: name.to_string(),
            secret_source: format!("{} {}", request.uri, request.address.render()),
        });
    };
    value
        .try_as_utf8_for(name)
        .map(str::to_owned)
        .map_err(|e| SecretError::resolution_failed(name, e.to_string()))
}

fn provider_for(
    providers: &ProviderCache,
    name: &str,
    uri: &str,
) -> Result<Arc<dyn Provider>, SecretError> {
    let mut guard = providers.lock().map_err(|_| {
        SecretError::resolution_failed(name, "the SecretSpec provider cache lock was poisoned")
    })?;
    if let Some(provider) = guard.get(uri) {
        return Ok(Arc::clone(provider));
    }
    let provider: Box<dyn Provider> = Box::<dyn Provider>::try_from(uri)
        .map_err(|e| SecretError::resolution_failed(name, e.to_string()))?;
    let provider: Arc<dyn Provider> = Arc::from(provider);
    guard.insert(uri.to_string(), Arc::clone(&provider));
    Ok(provider)
}
