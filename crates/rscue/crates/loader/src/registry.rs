//! OCI registry resolution (`CUE_REGISTRY`) and native OCI Distribution v2 client.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::sync::{Arc, OnceLock};

use serde::Deserialize;
use sha2::{Digest, Sha256};
use ureq::{Agent, ResponseExt};
use ureq::http::{HeaderMap, StatusCode, Uri};

use crate::auth::Environment;
use crate::auth::http_agent;
use crate::auth::scope::Scope;
use crate::auth::transport::{RegistryAuth, transport_error};
use crate::error::LoaderError;
use crate::modload_error::registry_message;
use crate::module::go_quote;
use crate::registry_config::is_valid_repository;
use crate::semver;
pub use crate::registry_config::{
    CueRegistryConfig, DEFAULT_CUE_REGISTRY, RegistryHost, RegistryLocation,
};

pub(crate) const CUE_MODULE_ARTIFACT_TYPE: &str = "application/vnd.cue.module.v1+json";
pub(crate) const CUE_MODULE_FILE_MEDIA_TYPE: &str = "application/vnd.cue.modulefile.v1";
pub(crate) const ZIP_MEDIA_TYPE: &str = "application/zip";
const MAX_MODULE_BLOB_BYTES: u64 = 500 * 1024 * 1024;
const TAG_PAGE_SIZE: usize = 1000;

/// OCI descriptor inside an image/artifact manifest.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OciDescriptor {
    pub media_type: String,
    pub digest: String,
    pub size: u64,
    #[serde(default)]
    pub artifact_type: Option<String>,
}

/// Parsed OCI manifest for a CUE module version.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OciModuleManifest {
    #[serde(default)]
    pub schema_version: u32,
    #[serde(default)]
    pub media_type: Option<String>,
    pub config: OciDescriptor,
    #[serde(default)]
    pub layers: Vec<OciDescriptor>,
    #[serde(default)]
    pub annotations: Option<HashMap<String, String>>,
}

impl OciModuleManifest {
    /// Returns the module zip blob descriptor (`layers[0]`, `application/zip`).
    pub fn zip_layer(&self) -> Result<&OciDescriptor, LoaderError> {
        self.layers
            .iter()
            .find(|l| l.media_type == ZIP_MEDIA_TYPE)
            .or_else(|| self.layers.first())
            .ok_or_else(|| LoaderError::RegistryError {
                host: String::new(),
                status: None,
                message: "OCI module manifest contains no layers".to_owned(),
            })
    }

    /// Returns the `cue.mod/module.cue` blob descriptor (`application/vnd.cue.modulefile.v1`).
    pub fn modfile_layer(&self) -> Option<&OciDescriptor> {
        self.layers.iter().find(|l| {
            l.media_type == CUE_MODULE_FILE_MEDIA_TYPE
                || l.artifact_type.as_deref() == Some(CUE_MODULE_FILE_MEDIA_TYPE)
        })
    }

    /// Validates that the manifest matches CUE module artifact conventions.
    pub fn validate_cue_module(&self) -> Result<(), LoaderError> {
        if self.config.media_type != CUE_MODULE_ARTIFACT_TYPE {
            return Err(LoaderError::RegistryError {
                host: String::new(),
                status: None,
                message: format!(
                    "manifest config mediaType '{}' is not '{CUE_MODULE_ARTIFACT_TYPE}'",
                    self.config.media_type
                ),
            });
        }
        if self.layers.len() != 2 {
            return Err(LoaderError::RegistryError {
                host: String::new(),
                status: None,
                message: format!(
                    "CUE module manifest must have 2 layers, got {}",
                    self.layers.len()
                ),
            });
        }
        if self.modfile_layer().is_none() {
            return Err(LoaderError::RegistryError {
                host: String::new(),
                status: None,
                message: "CUE module manifest missing modulefile layer".to_owned(),
            });
        }
        Ok(())
    }
}

/// Downloaded CUE module archive (both `cue.mod/module.cue` bytes and `.zip` bytes).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadedModuleArchive {
    pub module_file_bytes: Vec<u8>,
    pub zip_bytes: Vec<u8>,
}

/// Trait for fetching CUE modules from an OCI registry (or test mock).
pub trait OciRegistryClient: Send + Sync {
    /// Checks registry routing configuration before a module lookup, including cache hits.
    fn check_config(&self) -> Result<(), LoaderError> {
        Ok(())
    }

    /// Fetches and parses the OCI manifest for `base_module@version`.
    fn fetch_module_manifest(
        &self,
        base_module: &str,
        version: &str,
    ) -> Result<OciModuleManifest, LoaderError>;

    /// Downloads a content-addressed blob and verifies its digest if supported.
    fn download_blob(
        &self,
        base_module: &str,
        version: &str,
        digest: &str,
    ) -> Result<Vec<u8>, LoaderError>;

    /// Lists available SemVer tags for `base_module`.
    fn list_module_versions(&self, base_module: &str) -> Result<Vec<String>, LoaderError>;

    /// Fetches the manifest and downloads both `module.cue` and the module zip archive.
    fn fetch_module_archive(
        &self,
        base_module: &str,
        version: &str,
    ) -> Result<DownloadedModuleArchive, LoaderError> {
        let manifest = self.fetch_module_manifest(base_module, version)?;
        manifest.validate_cue_module()?;
        let zip_desc = manifest.zip_layer()?;
        let zip_bytes = self.download_blob(base_module, version, &zip_desc.digest)?;
        let mod_file_bytes = match manifest.modfile_layer() {
            Some(mod_desc) => self.download_blob(base_module, version, &mod_desc.digest)?,
            None => Vec::new(),
        };
        Ok(DownloadedModuleArchive {
            module_file_bytes: mod_file_bytes,
            zip_bytes,
        })
    }
}

impl<R: OciRegistryClient + ?Sized> OciRegistryClient for &R {
    fn check_config(&self) -> Result<(), LoaderError> {
        (**self).check_config()
    }

    fn fetch_module_manifest(
        &self,
        base_module: &str,
        version: &str,
    ) -> Result<OciModuleManifest, LoaderError> {
        (**self).fetch_module_manifest(base_module, version)
    }

    fn download_blob(
        &self,
        base_module: &str,
        version: &str,
        digest: &str,
    ) -> Result<Vec<u8>, LoaderError> {
        (**self).download_blob(base_module, version, digest)
    }

    fn list_module_versions(&self, base_module: &str) -> Result<Vec<String>, LoaderError> {
        (**self).list_module_versions(base_module)
    }

    fn fetch_module_archive(
        &self,
        base_module: &str,
        version: &str,
    ) -> Result<DownloadedModuleArchive, LoaderError> {
        (**self).fetch_module_archive(base_module, version)
    }
}

impl<R: OciRegistryClient + ?Sized> OciRegistryClient for Arc<R> {
    fn check_config(&self) -> Result<(), LoaderError> {
        (**self).check_config()
    }

    fn fetch_module_manifest(
        &self,
        base_module: &str,
        version: &str,
    ) -> Result<OciModuleManifest, LoaderError> {
        (**self).fetch_module_manifest(base_module, version)
    }

    fn download_blob(
        &self,
        base_module: &str,
        version: &str,
        digest: &str,
    ) -> Result<Vec<u8>, LoaderError> {
        (**self).download_blob(base_module, version, digest)
    }

    fn list_module_versions(&self, base_module: &str) -> Result<Vec<String>, LoaderError> {
        (**self).list_module_versions(base_module)
    }

    fn fetch_module_archive(
        &self,
        base_module: &str,
        version: &str,
    ) -> Result<DownloadedModuleArchive, LoaderError> {
        (**self).fetch_module_archive(base_module, version)
    }
}

/// Offline [`OciRegistryClient`] that refuses network lookups.
#[derive(Copy, Clone, Debug, Default)]
pub struct OfflineRegistryClient;

impl OciRegistryClient for OfflineRegistryClient {
    fn fetch_module_manifest(
        &self,
        base_module: &str,
        version: &str,
    ) -> Result<OciModuleManifest, LoaderError> {
        Err(LoaderError::ModuleNotFound {
            module: base_module.to_owned(),
            version: version.to_owned(),
            reason: "registry access is disabled (offline mode)".to_owned(),
        })
    }

    fn download_blob(
        &self,
        base_module: &str,
        version: &str,
        _digest: &str,
    ) -> Result<Vec<u8>, LoaderError> {
        Err(LoaderError::ModuleNotFound {
            module: base_module.to_owned(),
            version: version.to_owned(),
            reason: "registry access is disabled (offline mode)".to_owned(),
        })
    }

    fn list_module_versions(&self, _base_module: &str) -> Result<Vec<String>, LoaderError> {
        Ok(Vec::new())
    }
}

#[derive(Debug, Deserialize)]
struct TagsListResponse {
    #[serde(default)]
    tags: Option<Vec<String>>,
}

/// Native OCI Distribution v2 client backed by `ureq`.
///
/// The default client reads `CUE_REGISTRY` on first registry use so local loads
/// can proceed even with a malformed setting. Clients constructed with an
/// explicit configuration use that configuration immediately.
#[derive(Debug)]
pub struct UreqOciRegistryClient {
    config: OnceLock<Result<CueRegistryConfig, LoaderError>>,
    agent: Agent,
    auth: RegistryAuth,
}

impl Default for UreqOciRegistryClient {
    fn default() -> Self {
        Self::with_config(OnceLock::new(), Environment::process())
    }
}

impl UreqOciRegistryClient {
    /// Creates an OCI client using the supplied [`CueRegistryConfig`], with credentials from
    /// this process's environment (`cue login` tokens, then Docker config).
    pub fn new(config: CueRegistryConfig) -> Self {
        Self::with_environment(config, Environment::process())
    }

    /// Creates an OCI client whose credentials come from `env`: `logins.json` in
    /// `$CUE_CONFIG_DIR` (or the OS config directory), then the Docker config it names.
    pub fn with_environment(config: CueRegistryConfig, env: Environment) -> Self {
        Self::with_config(OnceLock::from(Ok(config)), env)
    }

    fn with_config(config: OnceLock<Result<CueRegistryConfig, LoaderError>>, env: Environment) -> Self {
        let agent = http_agent();
        Self {
            auth: RegistryAuth::new(env, agent.clone()),
            config,
            agent,
        }
    }

    /// Reads and validates `CUE_REGISTRY` immediately, returning configuration errors to the caller.
    pub fn from_env() -> Result<Self, LoaderError> {
        Ok(Self::new(CueRegistryConfig::from_env()?))
    }

    fn config(&self) -> Result<&CueRegistryConfig, LoaderError> {
        self.config
            .get_or_init(|| {
                CueRegistryConfig::from_env()
                    .map_err(|error| LoaderError::RegistryConfig(registry_message(&error)))
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    fn resolve_loc(
        &self,
        base_module: &str,
        version: &str,
    ) -> Result<RegistryLocation, LoaderError> {
        self.config()?
            .resolve(base_module, version)
            .ok_or_else(|| LoaderError::ModuleNotFound {
                module: base_module.to_owned(),
                version: version.to_owned(),
                reason: "module registry set to 'none'".to_owned(),
            })
    }

    fn get_with_oci_auth(
        &self,
        loc: &RegistryLocation,
        url: &str,
        required: &Scope,
        accept: Option<&str>,
        lookup: Option<(&str, &str)>,
    ) -> Result<(Vec<u8>, HeaderMap, Uri), LoaderError> {
        let uri = url
            .parse::<Uri>()
            .map_err(|error| tags_error(loc, error.to_string()))?;
        let scheme = uri
            .scheme_str()
            .ok_or_else(|| tags_error(loc, "missing HTTP scheme".to_owned()))?;
        let authority = uri
            .authority()
            .ok_or_else(|| tags_error(loc, "missing HTTP host".to_owned()))?
            .as_str();
        // A pagination link can refer to a different host. Resolve credentials using
        // the request's own host, just as Go's OCI transport does.
        let host = authority.rsplit('@').next().unwrap_or(authority);
        let response = self.auth.send(scheme, host, required, |authorization| {
            let mut req = self.agent.get(&uri);
            if let Some(acc) = accept {
                req = req.header("Accept", acc);
            }
            if let Some(authorization) = authorization {
                req = req.header("Authorization", authorization);
            }
            req.call().map_err(|e| LoaderError::RegistryError {
                host: loc.host.clone(),
                status: None,
                message: transport_error(&uri, &e),
            })
        });
        let mut resp = response.map_err(|error| match error {
            LoaderError::RegistryError { host, status: None, message } => LoaderError::RegistryError {
                host,
                status: None,
                message: format!("cannot do HTTP request: Get {}: {message}", go_quote(url, '"')),
            },
            _ => error,
        })?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp
                .body_mut()
                .with_config()
                .limit(64 * 1024)
                .read_to_vec()
                .unwrap_or_default();
            let oci = serde_json::from_slice::<WireErrors>(&body)
                .ok()
                .and_then(|response| response.errors.into_iter().next());
            if let Some((module, version)) = lookup
                && (matches!(status, StatusCode::NOT_FOUND | StatusCode::FORBIDDEN)
                    || oci.as_ref().is_some_and(|err| {
                        matches!(err.code.as_str(), "NAME_UNKNOWN" | "NAME_INVALID")
                    }))
            {
                return Err(LoaderError::ModuleNotFound {
                    module: module.to_owned(),
                    version: version.to_owned(),
                    reason: format!("registry '{}' returned HTTP {}", loc.host, status.as_u16()),
                });
            }
            return Err(LoaderError::RegistryError {
                host: loc.host.clone(),
                status: Some(status.as_u16()),
                message: http_error_message(status, &body, oci.as_ref(), resp.headers()),
            });
        }

        let bytes = resp
            .body_mut()
            .with_config()
            .limit(MAX_MODULE_BLOB_BYTES)
            .read_to_vec()
            .map_err(|e| LoaderError::RegistryError {
                host: loc.host.clone(),
                status: Some(status.as_u16()),
                message: format!("failed reading response body: {e}"),
            })?;
        let response_url = resp.get_uri().clone();
        Ok((bytes, std::mem::take(resp.headers_mut()), response_url))
    }
}

impl OciRegistryClient for UreqOciRegistryClient {
    fn check_config(&self) -> Result<(), LoaderError> {
        self.config().map(|_| ())
    }

    fn fetch_module_manifest(
        &self,
        base_module: &str,
        version: &str,
    ) -> Result<OciModuleManifest, LoaderError> {
        let loc = self.resolve_loc(base_module, version)?;
        let url = format!(
            "{}://{}/v2/{}/manifests/{}",
            loc.scheme, loc.host, loc.repository, loc.tag
        );
        let accept = "application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json, application/json";
        let required = Scope::repository_pull(&loc.repository);
        let (bytes, _, _) = self.get_with_oci_auth(
            &loc,
            &url,
            &required,
            Some(accept),
            Some((base_module, version)),
        )?;
        serde_json::from_slice::<OciModuleManifest>(&bytes).map_err(|e| {
            LoaderError::RegistryError {
                host: loc.host,
                status: None,
                message: format!("invalid OCI manifest JSON: {e}"),
            }
        })
    }

    fn download_blob(
        &self,
        base_module: &str,
        version: &str,
        digest: &str,
    ) -> Result<Vec<u8>, LoaderError> {
        let loc = self.resolve_loc(base_module, version)?;
        let url = format!(
            "{}://{}/v2/{}/blobs/{}",
            loc.scheme, loc.host, loc.repository, digest
        );
        let required = Scope::repository_pull(&loc.repository);
        let (bytes, _, _) = self.get_with_oci_auth(&loc, &url, &required, None, None)?;
        verify_digest(digest, &bytes, &loc.host)?;
        Ok(bytes)
    }

    fn list_module_versions(&self, base_module: &str) -> Result<Vec<String>, LoaderError> {
        let Some(loc) = self.config()?.resolve(base_module, "") else {
            return Ok(Vec::new());
        };
        // Go's modregistry.Client.ModuleVersions skips prefixes that cannot
        // be represented as OCI repositories, such as uppercase package paths.
        if !is_valid_repository(&loc.repository) {
            return Ok(Vec::new());
        }
        let endpoint = format!(
            "{}://{}/v2/{}/tags/list",
            loc.scheme, loc.host, loc.repository
        );
        let mut next = format!("{endpoint}?n={TAG_PAGE_SIZE}");
        let pull = Scope::repository_pull(&loc.repository);
        let unscoped = Scope::default();
        let mut required = &pull;
        let mut seen = HashSet::new();
        let mut versions = Vec::new();
        loop {
            if !seen.insert(next.clone()) {
                return Err(tags_error(&loc, "repeated pagination URL".to_owned()));
            }
            let (bytes, headers, response_url) = match self.get_with_oci_auth(
                &loc,
                &next,
                required,
                Some("application/json"),
                Some((base_module, "")),
            ) {
                Ok(response) => response,
                Err(LoaderError::ModuleNotFound { .. }) => break,
                Err(error) => return Err(error),
            };
            let parsed: TagsListResponse = serde_json::from_slice(&bytes).map_err(|error| {
                tags_error(&loc, format!("cannot unmarshal tags list response: {error}"))
            })?;
            let tags = parsed.tags.unwrap_or_default();
            // An empty version resolves to the tag prefix shared by all of this module's versions.
            versions.extend(
                tags.iter()
                    .filter_map(|tag| tag.strip_prefix(&loc.tag))
                    .filter(|v| semver::is_canonical(v))
                    .map(str::to_owned),
            );
            // Go CUE leaves the size at the OCI client's default, which is 1000.
            // Its pager only consults Link when exactly that many tags were returned.
            if tags.len() != TAG_PAGE_SIZE {
                break;
            }
            next = match headers.get("link").and_then(|value| value.to_str().ok()) {
                Some(link) if !link.is_empty() => {
                    required = &unscoped;
                    tags_next_url(&response_url, link).map_err(|error| {
                        tags_error(&loc, format!("invalid Link header in response: {error}"))
                    })?
                }
                _ => {
                    required = &pull;
                    let last = tags.last().expect("a full page contains at least one tag");
                    if last.is_empty() {
                        format!("{endpoint}?n={TAG_PAGE_SIZE}")
                    } else {
                        format!("{endpoint}?last={}&n={TAG_PAGE_SIZE}", escape_query(last))
                    }
                }
            };
        }
        semver::sort(&mut versions);
        Ok(versions)
    }
}

fn tags_error(loc: &RegistryLocation, message: String) -> LoaderError {
    LoaderError::RegistryError {
        host: loc.host.clone(),
        status: None,
        message,
    }
}

/// Resolves the OCI client's next-page link relative to the response URL.
fn tags_next_url(current: &Uri, header: &str) -> Result<String, String> {
    let link = header
        .strip_prefix('<')
        .ok_or_else(|| format!("no initial < character in Link={}", go_quote(header, '"')))?;
    let (link, _) = link
        .split_once('>')
        .ok_or_else(|| format!("no > character in Link={}", go_quote(header, '"')))?;
    let link = link.split_once('#').map_or(link, |(url, _)| url);
    let invalid = || format!("invalid URL in Link={}", go_quote(header, '"'));
    let scheme = current.scheme_str().ok_or_else(invalid)?;
    let host = current.authority().ok_or_else(invalid)?;
    let origin = format!("{scheme}://{host}");
    let next = if link.is_empty() {
        current.to_string()
    } else if link.parse::<Uri>().is_ok_and(|uri| uri.scheme().is_some()) {
        link.to_owned()
    } else if link.starts_with("//") {
        format!("{scheme}:{link}")
    } else if link.starts_with('/') {
        format!("{origin}{link}")
    } else if link.starts_with('?') {
        format!("{origin}{}{link}", current.path())
    } else {
        let (parent, _) = current.path().rsplit_once('/').ok_or_else(invalid)?;
        format!("{origin}{parent}/{link}")
    };
    let uri: Uri = next.parse().map_err(|_| invalid())?;
    let path = uri.path();
    if !path.split('/').any(|segment| matches!(segment, "." | "..")) {
        return Ok(next);
    }

    // Resolve literal path segments as Go's net/url does. Encoded dots are preserved.
    let mut normalized = String::from("/");
    let mut first = true;
    for segment in path.split('/') {
        match segment {
            "." => first = false,
            ".." => {
                normalized.truncate(normalized[1..].rfind('/').map_or(1, |index| index + 1));
                first = normalized.len() == 1;
            }
            _ => {
                if !first {
                    normalized.push('/');
                }
                normalized.push_str(segment);
                first = false;
            }
        }
    }
    if path.ends_with("/.") || path.ends_with("/..") {
        normalized.push('/');
    }
    if normalized.starts_with("//") {
        normalized.remove(0);
    }
    if let Some(query) = uri.query() {
        normalized.push('?');
        normalized.push_str(query);
    }
    let mut parts = uri.into_parts();
    parts.path_and_query = Some(normalized.parse().map_err(|_| invalid())?);
    Uri::from_parts(parts)
        .map(|uri| uri.to_string())
        .map_err(|_| invalid())
}

fn escape_query(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else if byte == b' ' {
            encoded.push('+');
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

#[derive(Deserialize)]
struct WireErrors {
    errors: Vec<WireError>,
}

#[derive(Deserialize)]
struct WireError {
    #[serde(default)]
    code: String,
    #[serde(default)]
    message: String,
}

/// Ports Go's `modregistry.registryHTTPError.Error`.
fn http_error_message(
    status: StatusCode,
    body: &[u8],
    oci: Option<&WireError>,
    headers: &HeaderMap,
) -> String {
    let reason = status.canonical_reason().unwrap_or_default();
    let mut message = format!("{} {reason}", status.as_u16());
    let normalize = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    };
    let restates_status = |detail: &str| {
        let normalized = normalize(detail);
        normalized == normalize(reason) || normalized == normalize(&message)
    };
    let detail = if let Some(oci) = oci {
        if !oci.message.is_empty() && !restates_status(&oci.message) {
            Some(oci.message.clone())
        } else {
            let code = oci.code.to_lowercase().replace('_', " ");
            (!restates_status(&code)).then_some(code)
        }
    } else {
        let text = std::str::from_utf8(body).unwrap_or_default().trim();
        if text.len() <= 256 && !text.starts_with('<') {
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            (!restates_status(&text) && !text.chars().any(char::is_control)).then_some(text)
        } else {
            None
        }
    };
    if let Some(detail) = detail.filter(|detail| !detail.is_empty()) {
        message.push_str(": ");
        message.push_str(&detail);
    }
    if let Some(value) = headers.get("retry-after").and_then(|value| value.to_str().ok())
        && let Some(after) = retry_after(value)
    {
        let _ = write!(message, " (retry after {after})");
    }
    message
}

/// Ports Go's `modregistry.retryAfter`, formatting either a duration or an HTTP date.
fn retry_after(value: &str) -> Option<String> {
    if let Ok(seconds) = value.parse::<i64>() {
        if seconds <= 0 {
            return None;
        }
        let (hours, minutes, seconds) = (seconds / 3600, (seconds / 60) % 60, seconds % 60);
        return Some(if hours > 0 {
            format!("{hours}h{minutes}m{seconds}s")
        } else if minutes > 0 {
            format!("{minutes}m{seconds}s")
        } else {
            format!("{seconds}s")
        });
    }
    let date = [
        "%a, %d %b %Y %H:%M:%S GMT",
        "%A, %d-%b-%y %H:%M:%S GMT",
        "%a %b %e %H:%M:%S %Y",
    ]
    .into_iter()
    .find_map(|format| chrono::NaiveDateTime::parse_from_str(value, format).ok())?;
    Some(date.format("%Y-%m-%dT%H:%M:%SZ").to_string())
}

fn verify_digest(digest: &str, bytes: &[u8], host: &str) -> Result<(), LoaderError> {
    if let Some(expected_hex) = digest.strip_prefix("sha256:") {
        let actual = hex::encode(Sha256::digest(bytes));
        if actual != expected_hex {
            return Err(LoaderError::RegistryError {
                host: host.to_owned(),
                status: None,
                message: format!(
                    "blob SHA-256 mismatch: expected {expected_hex}, got {actual}"
                ),
            });
        }
    }
    Ok(())
}



#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn pagination_links_resolve_against_previous_page() {
        let current = "https://example.com/v2/module/tags/list?n=1000".parse().unwrap();
        assert_eq!(
            tags_next_url(&current, r#"<?last=v0.1.0&n=1000>; rel="next""#).unwrap(),
            "https://example.com/v2/module/tags/list?last=v0.1.0&n=1000"
        );
        assert_eq!(
            tags_next_url(&current, r#"</v2/module/tags/list?last=v0.1.0>; rel="next""#).unwrap(),
            "https://example.com/v2/module/tags/list?last=v0.1.0"
        );
        assert_eq!(
            tags_next_url(&current, "<https://other.example/tags>; rel=next").unwrap(),
            "https://other.example/tags"
        );
    }

    #[test]
    fn registry_http_errors_use_status_and_oci_detail() {
        let mut headers = HeaderMap::new();
        headers.insert("retry-after", "65".parse().unwrap());
        let oci = WireError {
            code: "TOOMANYREQUESTS".to_owned(),
            message: "Too Many Requests".to_owned(),
        };
        assert_eq!(
            http_error_message(StatusCode::TOO_MANY_REQUESTS, b"", Some(&oci), &headers),
            "429 Too Many Requests (retry after 1m5s)"
        );
        assert_eq!(
            http_error_message(
                StatusCode::BAD_GATEWAY,
                b"\n  origin unavailable\nplease retry",
                None,
                &HeaderMap::new()
            ),
            "502 Bad Gateway: origin unavailable please retry"
        );
    }

    #[test]
    fn cue_registry_routing_and_prefixes() {
        let cfg = CueRegistryConfig::parse(
            "myorg.com=localhost:5000+insecure,myorg.com/sub=custom.example/prefix,registry.cue.works",
        )
        .unwrap();

        let loc_sub = cfg.resolve("myorg.com/sub/pkg", "v0.1.0").unwrap();
        assert_eq!(loc_sub.scheme, "https");
        assert_eq!(loc_sub.host, "custom.example");
        assert_eq!(loc_sub.repository, "prefix/myorg.com/sub/pkg");
        assert_eq!(loc_sub.tag, "v0.1.0");

        let loc_org = cfg.resolve("myorg.com/other", "v0.2.0").unwrap();
        assert_eq!(loc_org.scheme, "http");
        assert_eq!(loc_org.host, "localhost:5000");
        assert_eq!(loc_org.repository, "myorg.com/other");

        let loc_def = cfg.resolve("github.com/cuenv/cuenv", "v0.86.0").unwrap();
        assert_eq!(loc_def.scheme, "https");
        assert_eq!(loc_def.host, "registry.cue.works");
        assert_eq!(loc_def.repository, "github.com/cuenv/cuenv");

        let none_cfg = CueRegistryConfig::parse("none").unwrap();
        assert_eq!(none_cfg.resolve("github.com/cuenv/cuenv", "v0.86.0"), None);
    }

    #[test]
    fn ureq_oci_client_handles_bearer_auth_and_downloads_zip_layer() {
        // Build a valid CUE module zip in memory.
        let mod_bytes = b"module: \"example.com/demo@v0\"\nlanguage: version: \"v0.18.0\"\n";
        let mut zip_bytes = Vec::new();
        {
            let mut zw = zip::ZipWriter::new(std::io::Cursor::new(&mut zip_bytes));
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("cue.mod/module.cue", opts).unwrap();
            zw.write_all(mod_bytes).unwrap();
            zw.start_file("demo.cue", opts).unwrap();
            zw.write_all(b"package demo\nx: 42\n").unwrap();
            zw.finish().unwrap();
        }
        let zip_digest = format!("sha256:{}", hex::encode(Sha256::digest(&zip_bytes)));
        let mod_digest = format!("sha256:{}", hex::encode(Sha256::digest(mod_bytes)));
        let manifest_json = serde_json::json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "config": {
                "mediaType": CUE_MODULE_ARTIFACT_TYPE,
                "digest": "sha256:44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a",
                "size": 2
            },
            "layers": [
                {
                    "mediaType": ZIP_MEDIA_TYPE,
                    "digest": zip_digest,
                    "size": zip_bytes.len()
                },
                {
                    "mediaType": CUE_MODULE_FILE_MEDIA_TYPE,
                    "digest": mod_digest,
                    "size": mod_bytes.len()
                }
            ]
        })
        .to_string();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let srv_manifest = manifest_json.clone();
        let srv_zip = zip_bytes.clone();
        let srv_mod = mod_bytes.to_vec();
        let handle = thread::spawn(move || {
            // Expect 4 requests:
            // 1) manifest (returns 401 Bearer challenge)
            // 2) /token (returns {"token":"secret123","expires_in":120})
            // 3) manifest with Bearer (returns 200)
            // 4) blob zip with Bearer (returns 200)
            // 5) blob modfile with Bearer (returns 200)
            for _ in 0..5 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut req_buf = [0u8; 4096];
                let n = stream.read(&mut req_buf).unwrap();
                let req_str = String::from_utf8_lossy(&req_buf[..n]);
                let first_line = req_str.lines().next().unwrap_or("");
                let has_auth = req_str
                    .lines()
                    .any(|l| l.eq_ignore_ascii_case("authorization: bearer secret123"));

                if first_line.contains("/token") {
                    let body = br#"{"token":"secret123","expires_in":120}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    stream.write_all(resp.as_bytes()).unwrap();
                    stream.write_all(body).unwrap();
                } else if !has_auth {
                    let resp = format!(
                        "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Bearer realm=\"http://{addr}/token\",service=\"testreg\",scope=\"repository:example.com/demo:pull\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    stream.write_all(resp.as_bytes()).unwrap();
                } else if first_line.contains("/manifests/") {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.oci.image.manifest.v1+json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        srv_manifest.len()
                    );
                    stream.write_all(resp.as_bytes()).unwrap();
                    stream.write_all(srv_manifest.as_bytes()).unwrap();
                } else if first_line.contains(&zip_digest) {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/zip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        srv_zip.len()
                    );
                    stream.write_all(resp.as_bytes()).unwrap();
                    stream.write_all(&srv_zip).unwrap();
                } else if first_line.contains(&mod_digest) {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.cue.modulefile.v1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        srv_mod.len()
                    );
                    stream.write_all(resp.as_bytes()).unwrap();
                    stream.write_all(&srv_mod).unwrap();
                }
            }
        });

        let cfg = CueRegistryConfig::parse(&format!("{addr}+insecure")).unwrap();
        let client = UreqOciRegistryClient::with_environment(
            cfg,
            Environment::from_vars([("CUE_CONFIG_DIR", "/nonexistent/rscue-test-config")]),
        );
        let downloaded = client
            .fetch_module_archive("example.com/demo", "v0.1.0")
            .unwrap();
        assert_eq!(downloaded.module_file_bytes, mod_bytes);
        assert_eq!(downloaded.zip_bytes, zip_bytes);

        handle.join().unwrap();
    }

    #[test]
    fn default_client_propagates_invalid_registry_settings() {
        // Isolate the environment from tests using the default registry in parallel.
        const CHILD: &str = "RSCUE_REGISTRY_ERROR_TEST";
        if std::env::var_os(CHILD).is_some() {
            let client = UreqOciRegistryClient::default();
            let error = client
                .resolve_loc("example.com/team/lib", "v0.1.0")
                .unwrap_err();
            assert!(
                error.to_string().contains("missing-registry-config.cue"),
                "{error}"
            );
            return;
        }
        assert!(
            std::process::Command::new(std::env::current_exe().unwrap())
                .arg("default_client_propagates_invalid_registry_settings")
                .env(CHILD, "1")
                .env("CUE_REGISTRY", "file:missing-registry-config.cue")
                .status()
                .unwrap()
                .success()
        );
    }
}
