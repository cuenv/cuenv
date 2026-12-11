//! OCI registry resolution (`CUE_REGISTRY`) and native OCI Distribution v2 client.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::{Engine, engine::general_purpose::STANDARD};
use rustc_hash::FxHashMap;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use ureq::Agent;
use ureq::config::RedirectAuthHeaders;

use crate::error::LoaderError;
use crate::import_path::{compare_semver, is_valid_semver};

/// Default CUE OCI registry host.
pub const DEFAULT_CUE_REGISTRY: &str = "registry.cue.works";

const CUE_MODULE_ARTIFACT_TYPE: &str = "application/vnd.cue.module.v1+json";
const CUE_MODULE_FILE_MEDIA_TYPE: &str = "application/vnd.cue.modulefile.v1";
const ZIP_MEDIA_TYPE: &str = "application/zip";
const MAX_MODULE_BLOB_BYTES: u64 = 500 * 1024 * 1024;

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

/// Resolved OCI registry location for a CUE module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegistryLocation {
    pub scheme: &'static str,
    pub host: String,
    pub repository: String,
    pub tag: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RegistryTarget {
    none: bool,
    host: String,
    repo_prefix: String,
    insecure: bool,
}

/// Parsed `CUE_REGISTRY` routing configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CueRegistryConfig {
    prefix_routes: Vec<(String, RegistryTarget)>,
    default_route: RegistryTarget,
}

impl Default for CueRegistryConfig {
    fn default() -> Self {
        Self::parse(DEFAULT_CUE_REGISTRY).expect("default registry valid")
    }
}

impl CueRegistryConfig {
    /// Discovers configuration from `$CUE_REGISTRY`, falling back to `registry.cue.works`.
    pub fn from_env() -> Result<Self, LoaderError> {
        match std::env::var("CUE_REGISTRY") {
            Ok(val) if !val.trim().is_empty() => Self::parse(&val),
            _ => Ok(Self::default()),
        }
    }

    /// Parses a `CUE_REGISTRY` specification string (`prefix=reg,catchall`, `+secure`, `+insecure`, `none`).
    pub fn parse(spec: &str) -> Result<Self, LoaderError> {
        let trimmed = spec.trim();
        let effective = if trimmed.is_empty() {
            DEFAULT_CUE_REGISTRY
        } else if let Some(rest) = trimmed.strip_prefix("simple:") {
            rest
        } else {
            trimmed
        };

        let mut prefix_routes = Vec::new();
        let mut default_route: Option<RegistryTarget> = None;

        for part in effective.split(',') {
            let part = part.trim();
            if part.is_empty() {
                return Err(LoaderError::RegistryError {
                    host: String::new(),
                    status: None,
                    message: format!("empty entry in CUE_REGISTRY '{spec}'"),
                });
            }
            if let Some((prefix, reg_str)) = part.split_once('=') {
                let prefix = prefix.trim().trim_end_matches('/');
                if prefix.is_empty() || reg_str.trim().is_empty() {
                    return Err(LoaderError::RegistryError {
                        host: String::new(),
                        status: None,
                        message: format!("invalid prefix route '{part}' in CUE_REGISTRY"),
                    });
                }
                let target = parse_registry_target(reg_str.trim())?;
                prefix_routes.push((prefix.to_owned(), target));
            } else {
                if default_route.is_some() {
                    return Err(LoaderError::RegistryError {
                        host: String::new(),
                        status: None,
                        message: "duplicate catch-all registry in CUE_REGISTRY".to_owned(),
                    });
                }
                default_route = Some(parse_registry_target(part)?);
            }
        }

        // Longest prefixes first for deterministic matching.
        prefix_routes.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));

        let default_route = match default_route {
            Some(r) => r,
            None => parse_registry_target(DEFAULT_CUE_REGISTRY)?,
        };

        Ok(Self {
            prefix_routes,
            default_route,
        })
    }

    /// Resolves `(base_module, version)` to an OCI registry location, returning `None` if `none` matched.
    pub fn resolve(&self, base_module: &str, version: &str) -> Option<RegistryLocation> {
        let mut matched_target = &self.default_route;
        for (prefix, target) in &self.prefix_routes {
            if base_module == prefix
                || (base_module.starts_with(prefix)
                    && base_module.as_bytes().get(prefix.len()) == Some(&b'/'))
            {
                matched_target = target;
                break;
            }
        }
        if matched_target.none {
            return None;
        }
        let repository = if matched_target.repo_prefix.is_empty() {
            base_module.to_owned()
        } else {
            format!("{}/{}", matched_target.repo_prefix, base_module)
        };
        Some(RegistryLocation {
            scheme: if matched_target.insecure {
                "http"
            } else {
                "https"
            },
            host: matched_target.host.clone(),
            repository,
            tag: version.to_owned(),
        })
    }
}

fn parse_registry_target(raw: &str) -> Result<RegistryTarget, LoaderError> {
    if raw == "none" {
        return Ok(RegistryTarget {
            none: true,
            host: String::new(),
            repo_prefix: String::new(),
            insecure: false,
        });
    }
    let (addr, explicit_insecure) = if let Some(stripped) = raw.strip_suffix("+insecure") {
        (stripped, Some(true))
    } else if let Some(stripped) = raw.strip_suffix("+secure") {
        (stripped, Some(false))
    } else {
        (raw, None)
    };

    let (host, repo_prefix) = match addr.split_once('/') {
        Some((h, r)) => (h.to_owned(), r.trim_matches('/').to_owned()),
        None => (addr.to_owned(), String::new()),
    };
    if host.is_empty() {
        return Err(LoaderError::RegistryError {
            host: String::new(),
            status: None,
            message: format!("empty registry host in '{raw}'"),
        });
    }
    let insecure = explicit_insecure.unwrap_or_else(|| is_default_insecure_host(&host));
    Ok(RegistryTarget {
        none: false,
        host,
        repo_prefix,
        insecure,
    })
}

fn is_default_insecure_host(host_port: &str) -> bool {
    let host = if let Some(rest) = host_port.strip_prefix('[') {
        rest.split(']').next().unwrap_or(host_port)
    } else {
        host_port.split(':').next().unwrap_or(host_port)
    };
    matches!(host, "localhost" | "127.0.0.1" | "::1")
}

#[derive(Clone, Debug)]
struct CachedBearerToken {
    token: String,
    expires_at: Instant,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct CueLoginsFile {
    #[serde(default)]
    registries: HashMap<String, CueLoginEntry>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct CueLoginEntry {
    #[serde(default)]
    access_token: String,
    #[serde(default)]
    refresh_token: String,
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
}

#[derive(Debug, Deserialize)]
struct TokenEndpointResponse {
    #[serde(default)]
    token: String,
    #[serde(default)]
    access_token: String,
    #[serde(default)]
    expires_in: u64,
}

#[derive(Debug, Deserialize)]
struct TagsListResponse {
    #[serde(default)]
    tags: Option<Vec<String>>,
}

/// Native OCI Distribution v2 client backed by `ureq`.
#[derive(Debug)]
pub struct UreqOciRegistryClient {
    config: CueRegistryConfig,
    agent: OnceLock<Agent>,
    tokens: Mutex<FxHashMap<(String, String), CachedBearerToken>>,
    logins: OnceLock<CueLoginsFile>,
}

impl Default for UreqOciRegistryClient {
    fn default() -> Self {
        Self::new(CueRegistryConfig::from_env().unwrap_or_default())
    }
}

impl UreqOciRegistryClient {
    /// Creates an OCI client using the supplied [`CueRegistryConfig`].
    pub fn new(config: CueRegistryConfig) -> Self {
        Self {
            config,
            agent: OnceLock::new(),
            tokens: Mutex::new(FxHashMap::default()),
            logins: OnceLock::new(),
        }
    }

    fn agent(&self) -> &Agent {
        self.agent.get_or_init(|| {
            let cfg = Agent::config_builder()
                .http_status_as_error(false)
                .timeout_global(Some(Duration::from_secs(30)))
                .user_agent("rscue-loader/0.1")
                .redirect_auth_headers(RedirectAuthHeaders::Never)
                .build();
            Agent::new_with_config(cfg)
        })
    }

    fn logins(&self) -> &CueLoginsFile {
        self.logins.get_or_init(load_cue_logins)
    }

    /// Creates an OCI client configured from `$CUE_REGISTRY`.
    pub fn from_env() -> Result<Self, LoaderError> {
        Ok(Self::new(CueRegistryConfig::from_env()?))
    }

    fn resolve_loc(
        &self,
        base_module: &str,
        version: &str,
    ) -> Result<RegistryLocation, LoaderError> {
        self.config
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
        accept: Option<&str>,
        base_module: &str,
        version: &str,
    ) -> Result<Vec<u8>, LoaderError> {
        let scope_key = format!("repository:{}:pull", loc.repository);
        let mut bearer = self.cached_token(&loc.host, &scope_key);

        if bearer.is_none()
            && let Some(login) = self.logins().registries.get(&loc.host)
            && !login.access_token.is_empty()
        {
            bearer = Some(login.access_token.clone());
        }

        for attempt in 0..2 {
            let mut req = self.agent().get(url);
            if let Some(acc) = accept {
                req = req.header("Accept", acc);
            }
            if let Some(tok) = &bearer {
                req = req.header("Authorization", &format!("Bearer {tok}"));
            }

            let mut resp = req.call().map_err(|e| LoaderError::RegistryError {
                host: loc.host.clone(),
                status: None,
                message: e.to_string(),
            })?;

            let status = resp.status().as_u16();
            if status == 401 && attempt == 0 {
                let www_auth = resp
                    .headers()
                    .get("www-authenticate")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                // Drain body before retrying.
                let _ = resp.body_mut().read_to_vec();
                if let Some(header_val) = www_auth
                    && let Some(new_token) = self.exchange_challenge(&loc.host, &header_val)?
                {
                    bearer = Some(new_token);
                    continue;
                }
                return Err(LoaderError::RegistryError {
                    host: loc.host.clone(),
                    status: Some(401),
                    message: format!("unauthorized accessing {url}"),
                });
            }

            if status == 404 || status == 403 {
                return Err(LoaderError::ModuleNotFound {
                    module: base_module.to_owned(),
                    version: version.to_owned(),
                    reason: format!("registry '{}' returned HTTP {status}", loc.host),
                });
            }

            if !(200..300).contains(&status) {
                let body = resp
                    .body_mut()
                    .with_config()
                    .limit(64 * 1024)
                    .read_to_string()
                    .unwrap_or_default();
                return Err(LoaderError::RegistryError {
                    host: loc.host.clone(),
                    status: Some(status),
                    message: format!("HTTP {status} from {url}: {body}"),
                });
            }

            return resp
                .body_mut()
                .with_config()
                .limit(MAX_MODULE_BLOB_BYTES)
                .read_to_vec()
                .map_err(|e| LoaderError::RegistryError {
                    host: loc.host.clone(),
                    status: Some(status),
                    message: format!("failed reading response body: {e}"),
                });
        }

        Err(LoaderError::RegistryError {
            host: loc.host.clone(),
            status: Some(401),
            message: "OCI authentication failed after token refresh".to_owned(),
        })
    }

    fn cached_token(&self, host: &str, scope: &str) -> Option<String> {
        let mut guard = self.tokens.lock().expect("token cache lock poisoned");
        let key = (host.to_owned(), scope.to_owned());
        if let Some(entry) = guard.get(&key) {
            if Instant::now() + Duration::from_secs(2) < entry.expires_at {
                return Some(entry.token.clone());
            }
            guard.remove(&key);
        }
        None
    }

    fn exchange_challenge(
        &self,
        host: &str,
        www_authenticate: &str,
    ) -> Result<Option<String>, LoaderError> {
        let params = parse_bearer_challenge(www_authenticate);
        let Some(realm) = params.get("realm") else {
            return Ok(None);
        };
        let service = params.get("service").map(String::as_str).unwrap_or("");
        let scope = params.get("scope").map(String::as_str).unwrap_or("");

        // Prefer OAuth2 refresh_token exchange if logged in; otherwise anonymous/Basic token GET.
        let login = self.logins().registries.get(host);
        let mut req = self.agent().get(realm);
        if !service.is_empty() {
            req = req.query("service", service);
        }
        if !scope.is_empty() {
            req = req.query("scope", scope);
        }

        if let Some(entry) = login
            && !entry.username.is_empty()
            && !entry.password.is_empty()
        {
            use std::fmt::Write as _;
            let mut creds = String::new();
            let _ = write!(creds, "{}:{}", entry.username, entry.password);
            let encoded = STANDARD.encode(creds.as_bytes());
            req = req.header("Authorization", &format!("Basic {encoded}"));
        }

        let mut resp = req.call().map_err(|e| LoaderError::RegistryError {
            host: host.to_owned(),
            status: None,
            message: format!("token endpoint error: {e}"),
        })?;
        let status = resp.status().as_u16();
        let body = resp
            .body_mut()
            .with_config()
            .limit(1024 * 1024)
            .read_to_vec()
            .map_err(|e| LoaderError::RegistryError {
                host: host.to_owned(),
                status: Some(status),
                message: format!("token response read failed: {e}"),
            })?;

        if !(200..300).contains(&status) {
            // If refresh token exists, try POST grant_type=refresh_token as Go ociauth does.
            if let Some(entry) = login
                && !entry.refresh_token.is_empty()
            {
                let mut post_resp = self
                    .agent()
                    .post(realm)
                    .send_form([
                        ("scope", scope),
                        ("service", service),
                        ("client_id", "rscue-loader"),
                        ("grant_type", "refresh_token"),
                        ("refresh_token", entry.refresh_token.as_str()),
                    ])
                    .map_err(|e| LoaderError::RegistryError {
                        host: host.to_owned(),
                        status: None,
                        message: format!("refresh token request failed: {e}"),
                    })?;
                if (200..300).contains(&post_resp.status().as_u16()) {
                    let post_body = post_resp
                        .body_mut()
                        .with_config()
                        .limit(1024 * 1024)
                        .read_to_vec()
                        .map_err(|e| LoaderError::RegistryError {
                            host: host.to_owned(),
                            status: None,
                            message: e.to_string(),
                        })?;
                    return self.store_parsed_token(host, scope, &post_body);
                }
            }
            return Err(LoaderError::RegistryError {
                host: host.to_owned(),
                status: Some(status),
                message: format!("token server returned HTTP {status}"),
            });
        }

        self.store_parsed_token(host, scope, &body)
    }

    fn store_parsed_token(
        &self,
        host: &str,
        scope: &str,
        body: &[u8],
    ) -> Result<Option<String>, LoaderError> {
        let parsed: TokenEndpointResponse =
            serde_json::from_slice(body).map_err(|e| LoaderError::RegistryError {
                host: host.to_owned(),
                status: None,
                message: format!("invalid token JSON: {e}"),
            })?;
        let token = if !parsed.token.is_empty() {
            parsed.token
        } else {
            parsed.access_token
        };
        if token.is_empty() {
            return Ok(None);
        }
        let ttl = parsed.expires_in.max(60);
        let mut guard = self.tokens.lock().expect("token cache lock poisoned");
        guard.insert(
            (host.to_owned(), scope.to_owned()),
            CachedBearerToken {
                token: token.clone(),
                expires_at: Instant::now() + Duration::from_secs(ttl),
            },
        );
        Ok(Some(token))
    }
}

impl OciRegistryClient for UreqOciRegistryClient {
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
        let bytes = self.get_with_oci_auth(&loc, &url, Some(accept), base_module, version)?;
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
        let bytes = self.get_with_oci_auth(&loc, &url, None, base_module, version)?;
        verify_digest(digest, &bytes, &loc.host)?;
        Ok(bytes)
    }

    fn list_module_versions(&self, base_module: &str) -> Result<Vec<String>, LoaderError> {
        let loc = self.resolve_loc(base_module, "")?;
        let url = format!(
            "{}://{}/v2/{}/tags/list",
            loc.scheme, loc.host, loc.repository
        );
        let bytes = match self.get_with_oci_auth(&loc, &url, Some("application/json"), base_module, "") {
            Ok(b) => b,
            Err(LoaderError::ModuleNotFound { .. }) => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let parsed: TagsListResponse =
            serde_json::from_slice(&bytes).map_err(|e| LoaderError::RegistryError {
                host: loc.host,
                status: None,
                message: format!("invalid tags/list JSON: {e}"),
            })?;
        let mut versions: Vec<String> = parsed
            .tags
            .unwrap_or_default()
            .into_iter()
            .filter(|t| is_valid_semver(t))
            .collect();
        versions.sort_by(|a, b| compare_semver(a, b));
        Ok(versions)
    }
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

fn parse_bearer_challenge(header: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let trimmed = header.trim();
    let Some(rest) = trimmed
        .strip_prefix("Bearer ")
        .or_else(|| trimmed.strip_prefix("bearer "))
    else {
        return out;
    };
    let mut s = rest.trim();
    while !s.is_empty() {
        let Some((k, after_eq)) = s.split_once('=') else {
            break;
        };
        let key = k.trim().to_ascii_lowercase();
        let after_eq = after_eq.trim_start();
        if let Some(quoted) = after_eq.strip_prefix('"') {
            if let Some(end) = quoted.find('"') {
                out.insert(key, quoted[..end].to_owned());
                s = quoted[end + 1..].trim_start_matches([',', ' ']);
            } else {
                break;
            }
        } else if let Some(comma) = after_eq.find(',') {
            out.insert(key, after_eq[..comma].trim().to_owned());
            s = after_eq[comma + 1..].trim_start();
        } else {
            out.insert(key, after_eq.trim().to_owned());
            break;
        }
    }
    out
}

fn load_cue_logins() -> CueLoginsFile {
    let candidates = [
        std::env::var("CUE_CONFIG_DIR")
            .ok()
            .filter(|s| !s.is_empty())
            .map(|d| PathBuf::from(d).join("logins.json")),
        std::env::var("XDG_CONFIG_HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(|d| PathBuf::from(d).join("cue/logins.json")),
        std::env::var("HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(|d| PathBuf::from(d).join(".config/cue/logins.json")),
    ];
    for path in candidates.into_iter().flatten() {
        if let Ok(bytes) = std::fs::read(&path)
            && let Ok(parsed) = serde_json::from_slice::<CueLoginsFile>(&bytes)
        {
            return parsed;
        }
    }
    CueLoginsFile::default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::thread;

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
    fn token_exchange_encodes_query_and_refresh_form() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let mut requests = Vec::new();
            for (status, response) in [
                ("401 Unauthorized", ""),
                ("200 OK", r#"{"access_token":"new-token"}"#),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut headers = String::new();
                let mut content_len = 0;
                loop {
                    let mut line = String::new();
                    assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        content_len = value.trim().parse().unwrap();
                    }
                    headers.push_str(&line);
                }
                let mut body = vec![0; content_len];
                reader.read_exact(&mut body).unwrap();
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                    response.len()
                )
                .unwrap();
                requests.push((headers, body));
            }
            requests
        });

        let mut client = UreqOciRegistryClient::new(CueRegistryConfig::default());
        let _ = client.logins.set(CueLoginsFile::default());
        client
            .logins
            .get_mut()
            .expect("logins initialized")
            .registries
            .insert(
                addr.to_string(),
                CueLoginEntry {
                    username: "u".into(),
                    password: "p".into(),
                    refresh_token: "a+b &é".into(),
                    ..Default::default()
                },
            );
        let challenge = format!(
            r#"Bearer realm="http://{addr}/token?keep=already%20encoded",service="s &+",scope="repository:x/y:pull""#
        );
        assert_eq!(
            client
                .exchange_challenge(&addr.to_string(), &challenge)
                .unwrap()
                .as_deref(),
            Some("new-token")
        );
        let requests = server.join().unwrap();
        assert!(requests[0].0.starts_with(
            "GET /token?keep=already%20encoded&service=s%20%26%2B&scope=repository%3Ax%2Fy%3Apull HTTP/1.1\r\n"
        ));
        assert!(
            requests[0]
                .0
                .lines()
                .any(|line| line.eq_ignore_ascii_case("authorization: Basic dTpw"))
        );
        assert!(requests[0].1.is_empty());
        assert!(
            requests[1]
                .0
                .starts_with("POST /token?keep=already%20encoded HTTP/1.1\r\n")
        );
        assert!(requests[1].0.lines().any(|line| {
            line.eq_ignore_ascii_case("content-type: application/x-www-form-urlencoded")
        }));
        assert_eq!(
            requests[1].1,
            b"scope=repository%3Ax%2Fy%3Apull&service=s+%26%2B&client_id=rscue-loader&grant_type=refresh_token&refresh_token=a%2Bb+%26%C3%A9"
        );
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
        let client = UreqOciRegistryClient::new(cfg);
        let downloaded = client
            .fetch_module_archive("example.com/demo", "v0.1.0")
            .unwrap();
        assert_eq!(downloaded.module_file_bytes, mod_bytes);
        assert_eq!(downloaded.zip_bytes, zip_bytes);

        handle.join().unwrap();
    }
}
