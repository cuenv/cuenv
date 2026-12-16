//! OCI registry resolution (`CUE_REGISTRY`) and native OCI Distribution v2 client.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::io::ErrorKind;
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256, Sha384, Sha512};
use ureq::http::{HeaderMap, Method, Request, Response, StatusCode, Uri};
use ureq::{Agent, AsSendBody, ResponseExt};

use crate::auth::scope::Scope;
use crate::auth::transport::{RegistryAuth, RegistryAuthSendArgs, transport_error};
use crate::auth::{Environment, gzip_response, http_agent, read_http_body};
use crate::error::LoaderError;
use crate::modload_error::registry_message;
use crate::module::{Version, go_quote};
pub use crate::registry_config::{
    CueRegistryConfig, DEFAULT_CUE_REGISTRY, RegistryHost, RegistryLocation,
};
use crate::registry_config::{is_valid_repository, is_valid_tag};
use crate::semver;

mod referrers;

pub(crate) const CUE_MODULE_ARTIFACT_TYPE: &str = "application/vnd.cue.module.v1+json";
pub(crate) const CUE_MODULE_FILE_MEDIA_TYPE: &str = "application/vnd.cue.modulefile.v1";
pub(crate) const ZIP_MEDIA_TYPE: &str = "application/zip";
pub(crate) const IMAGE_MANIFEST_MEDIA_TYPE: &str = "application/vnd.oci.image.manifest.v1+json";
const MAX_MODULE_BLOB_BYTES: u64 = 500 * 1024 * 1024;
const TAG_PAGE_SIZE: usize = 1000;

const MANIFEST_ACCEPT: &[&str] = &[
    IMAGE_MANIFEST_MEDIA_TYPE,
    "application/vnd.oci.image.index.v1+json",
    "application/vnd.oci.artifact.manifest.v1+json",
    "application/vnd.docker.distribution.manifest.v1+json",
    "application/vnd.docker.distribution.manifest.v2+json",
    "application/vnd.docker.distribution.manifest.list.v2+json",
    "*/*",
];

#[derive(Clone, Copy)]
enum OciGet {
    Manifest,
    Blob,
    Tags,
}

/// OCI descriptor inside an image/artifact manifest.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OciDescriptor {
    #[serde(default)]
    /// The media type.
    pub media_type: String,
    #[serde(default)]
    /// The digest.
    pub digest: String,
    #[serde(default)]
    /// The size.
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// The artifact type.
    pub artifact_type: Option<String>,
}

/// Parsed OCI manifest for a CUE module version.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OciModuleManifest {
    #[serde(default)]
    /// The schema version.
    pub schema_version: u32,
    #[serde(default)]
    /// The media type.
    pub media_type: Option<String>,
    /// Absent from image indexes; Go decodes it as a zero descriptor.
    #[serde(default)]
    pub config: OciDescriptor,
    #[serde(default)]
    /// The layers.
    pub layers: Vec<OciDescriptor>,
    #[serde(default)]
    /// The subject.
    pub subject: Option<OciDescriptor>,
    #[serde(default)]
    /// The annotations.
    pub annotations: Option<HashMap<String, String>>,
}

impl OciModuleManifest {
    /// Returns the module zip blob descriptor (`layers[0]`, `application/zip`).
    ///
    /// # Errors
    ///
    /// Returns an error if zip layer fails.
    pub fn zip_layer(&self) -> Result<&OciDescriptor, LoaderError> {
        self.layers
            .iter()
            .find(|l| l.media_type == ZIP_MEDIA_TYPE)
            .or_else(|| self.layers.first())
            .ok_or_else(|| LoaderError::registry_error("OCI module manifest contains no layers"))
    }

    /// Returns the `cue.mod/module.cue` blob descriptor (`application/vnd.cue.modulefile.v1`).
    #[must_use]
    pub fn modfile_layer(&self) -> Option<&OciDescriptor> {
        self.layers.iter().find(|l| {
            l.media_type == CUE_MODULE_FILE_MEDIA_TYPE
                || l.artifact_type.as_deref() == Some(CUE_MODULE_FILE_MEDIA_TYPE)
        })
    }

    /// Validates that the manifest matches CUE module artifact conventions.
    ///
    /// # Errors
    ///
    /// Returns an error if validate cue module fails.
    pub fn validate_cue_module(&self) -> Result<(), LoaderError> {
        if self.config.media_type != CUE_MODULE_ARTIFACT_TYPE {
            return Err(LoaderError::registry_error(format!(
                "manifest config mediaType '{}' is not '{CUE_MODULE_ARTIFACT_TYPE}'",
                self.config.media_type
            )));
        }
        if self.layers.len() != 2 {
            return Err(LoaderError::registry_error(format!(
                "CUE module manifest must have 2 layers, got {}",
                self.layers.len()
            )));
        }
        if self.modfile_layer().is_none() {
            return Err(LoaderError::registry_error(
                "CUE module manifest missing modulefile layer",
            ));
        }
        Ok(())
    }
}

/// Downloaded CUE module archive (both `cue.mod/module.cue` bytes and `.zip` bytes).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadedModuleArchive {
    /// The module file bytes.
    pub module_file_bytes: Vec<u8>,
    /// The zip bytes.
    pub zip_bytes: Vec<u8>,
}

/// Trait for fetching CUE modules from an OCI registry.
pub trait OciRegistryClient: Send + Sync {
    /// Checks registry routing configuration before a module lookup, including cache hits.
    ///
    /// # Errors
    ///
    /// Returns an error if check config fails.
    fn check_config(&self) -> Result<(), LoaderError> {
        Ok(())
    }

    /// Fetches and parses the OCI manifest for `base_module@version`.
    ///
    /// # Errors
    ///
    /// Returns an error if fetch module manifest fails.
    fn fetch_module_manifest(
        &self,
        base_module: &str,
        version: &str,
    ) -> Result<OciModuleManifest, LoaderError>;

    /// Downloads a content-addressed blob and verifies its digest if supported.
    ///
    /// # Errors
    ///
    /// Returns an error if download blob fails.
    fn download_blob(
        &self,
        base_module: &str,
        version: &str,
        digest: &str,
    ) -> Result<Vec<u8>, LoaderError>;

    /// Lists available SemVer tags for `base_module`.
    ///
    /// # Errors
    ///
    /// Returns an error if list module versions fails.
    fn list_module_versions(&self, base_module: &str) -> Result<Vec<String>, LoaderError>;

    /// Fetches the manifest and downloads both `module.cue` and the module zip archive.
    ///
    /// # Errors
    ///
    /// Returns an error if fetch module archive fails.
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

/// Trait for publishing CUE modules, including checks for already-published content.
pub trait OciPushClient: OciRegistryClient {
    /// Resolves the repository and tag to which the module will be published.
    ///
    /// # Errors
    ///
    /// Returns an error if resolve publish location fails.
    fn resolve_publish_location(
        &self,
        base_module: &str,
        version: &str,
    ) -> Result<RegistryLocation, LoaderError>;

    /// Checks whether the blob is already available in the destination repository.
    ///
    /// # Errors
    ///
    /// Returns an error if blob exists fails.
    fn blob_exists(&self, loc: &RegistryLocation, digest: &str) -> Result<bool, LoaderError>;

    /// Uploads the supplied blob to the destination repository.
    ///
    /// # Errors
    ///
    /// Returns an error if push blob fails.
    fn push_blob(
        &self,
        loc: &RegistryLocation,
        desc: &OciDescriptor,
        bytes: &[u8],
    ) -> Result<(), LoaderError>;

    /// Uploads a module's ZIP layer.
    ///
    /// # Errors
    ///
    /// Returns an error if push module zip fails.
    fn push_module_zip(
        &self,
        loc: &RegistryLocation,
        desc: &OciDescriptor,
        bytes: &[u8],
    ) -> Result<(), LoaderError> {
        self.push_blob(loc, desc, bytes)
    }

    /// Publishes a CUE module manifest at the destination tag.
    ///
    /// # Errors
    ///
    /// Returns an error if push manifest fails.
    fn push_manifest(&self, loc: &RegistryLocation, bytes: &[u8]) -> Result<(), LoaderError>;
}

/// An OCI manifest as served by the registry.
#[derive(Debug)]
pub struct RawManifest {
    /// The bytes.
    pub bytes: Vec<u8>,
    /// The media type.
    pub media_type: String,
}

/// Distinguishes a failed manifest request from a failed read of its response body.
#[derive(Debug, thiserror::Error)]
pub enum ManifestFetchError {
    #[error(transparent)]
    /// The request variant.
    Request(#[from] LoaderError),
    #[error("{0}")]
    /// The read variant.
    Read(String),
}

impl ManifestFetchError {
    fn into_loader_error(self) -> LoaderError {
        match self {
            Self::Request(error) => error,
            // Go returns errors reading the manifest body unchanged.
            Self::Read(message) => LoaderError::registry_error(message),
        }
    }
}

/// Source operations for copying OCI artifacts without re-encoding them.
pub trait OciMirrorSource: OciRegistryClient {
    /// Fetches the original manifest bytes and response media type, using the module tag
    /// unless an explicit OCI reference is supplied.
    ///
    /// # Errors
    ///
    /// Returns an error if fetch manifest bytes fails.
    fn fetch_manifest_bytes(
        &self,
        module: &Version,
        reference: Option<&str>,
    ) -> Result<RawManifest, ManifestFetchError>;

    /// Lists OCI manifests referring to the specified manifest digest in the module repository.
    ///
    /// # Errors
    ///
    /// Returns an error if list referrers fails.
    fn list_referrers(
        &self,
        module: &Version,
        digest: &str,
    ) -> Result<Vec<OciDescriptor>, LoaderError>;

    /// Downloads a blob from the module repository without checking its digest,
    /// so the caller can report a mismatch in its own words.
    ///
    /// # Errors
    ///
    /// Returns an error if fetch blob fails.
    fn fetch_blob(&self, module: &Version, digest: &str) -> Result<Vec<u8>, LoaderError>;
}

/// Destination operations for skipping existing artifacts and copying referrers by digest.
pub trait OciMirrorDestination: OciPushClient {
    /// Resolves the size of a blob already present in the destination repository.
    ///
    /// # Errors
    ///
    /// Returns an error if blob size fails.
    fn blob_size(&self, loc: &RegistryLocation, digest: &str) -> Result<Option<u64>, LoaderError>;

    /// Resolves a manifest in the destination repository by digest.
    ///
    /// # Errors
    ///
    /// Returns an error if manifest exists fails.
    fn manifest_exists(&self, loc: &RegistryLocation, digest: &str) -> Result<bool, LoaderError>;

    /// Skip a tag write only when the requested version already points to this digest.
    ///
    /// # Errors
    ///
    /// Returns an error if tag matches fails.
    fn tag_matches(&self, _loc: &RegistryLocation, _digest: &str) -> Result<bool, LoaderError> {
        Ok(false)
    }

    /// Maintain the fallback index for destinations without native referrer discovery.
    ///
    /// # Errors
    ///
    /// Returns an error if index referrers fails.
    fn index_referrers(
        &self,
        _loc: &RegistryLocation,
        _subject: &str,
        _referrers: &[OciDescriptor],
    ) -> Result<(), LoaderError> {
        Ok(())
    }

    /// Publishes an OCI manifest at the destination tag or digest with its original media type.
    ///
    /// # Errors
    ///
    /// Returns an error if push manifest with media type fails.
    fn push_manifest_with_media_type(
        &self,
        loc: &RegistryLocation,
        bytes: &[u8],
        media_type: &str,
    ) -> Result<(), LoaderError>;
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

struct UreqOciRegistryClientGetWithOciAuthArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    loc: &'a0 RegistryLocation,
    url: &'a1 str,
    required: &'a2 Scope,
    resource: OciGet,
    lookup: Option<(&'a3 str, &'a4 str)>,
}

struct UreqOciRegistryClientGetOciResponseArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    loc: &'a0 RegistryLocation,
    url: &'a1 str,
    required: &'a2 Scope,
    resource: OciGet,
    lookup: Option<(&'a3 str, &'a4 str)>,
}

struct UreqOciRegistryClientSendOciGetArgs<'a0, 'a1, 'a2> {
    loc: &'a0 RegistryLocation,
    url: &'a1 str,
    required: &'a2 Scope,
    resource: OciGet,
}

struct UreqOciRegistryClientSendOciRequestArgs<'a0, 'a1, 'a2> {
    loc: &'a0 RegistryLocation,
    required: &'a1 Scope,
    request: Request<Option<&'a2 [u8]>>,
    replayable: bool,
}

struct UreqOciRegistryClientExecuteOciRequestArgs<'a0, 'a1, 'a2, 'a3> {
    loc: &'a0 RegistryLocation,
    required: &'a1 Scope,
    request: Request<Option<&'a2 [u8]>>,
    replayable: bool,
    expected: &'a3 [StatusCode],
}

struct UreqOciRegistryClientUploadBlobArgs<'a0, 'a1, 'a2> {
    loc: &'a0 RegistryLocation,
    desc: &'a1 OciDescriptor,
    bytes: &'a2 [u8],
    replayable: bool,
}

impl UreqOciRegistryClient {
    /// Creates an OCI client using the supplied [`CueRegistryConfig`], with credentials from
    /// this process's environment (`cue login` tokens, then Docker config).
    #[must_use]
    pub fn new(config: CueRegistryConfig) -> Self {
        Self::with_environment(config, Environment::process())
    }

    /// Creates an OCI client whose credentials come from `env`: `logins.json` in
    /// `$CUE_CONFIG_DIR` (or the OS config directory), then the Docker config it names.
    #[must_use]
    pub fn with_environment(config: CueRegistryConfig, env: Environment) -> Self {
        Self::with_config(OnceLock::from(Ok(config)), env)
    }

    fn with_config(
        config: OnceLock<Result<CueRegistryConfig, LoaderError>>,
        env: Environment,
    ) -> Self {
        let agent = http_agent();
        Self {
            auth: RegistryAuth::new(env, agent.clone()),
            config,
            agent,
        }
    }

    /// Reads and validates `CUE_REGISTRY` immediately, returning configuration errors to the caller.
    ///
    /// # Errors
    ///
    /// Returns an error if from env fails.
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
        UreqOciRegistryClientGetWithOciAuthArgs {
            loc,
            url,
            required,
            resource,
            lookup,
        }: UreqOciRegistryClientGetWithOciAuthArgs<'_, '_, '_, '_, '_>,
    ) -> Result<(Vec<u8>, HeaderMap, Uri), LoaderError> {
        let mut resp = self.get_oci_response(UreqOciRegistryClientGetOciResponseArgs {
            loc,
            url,
            required,
            resource,
            lookup,
        })?;
        let bytes = read_http_body(&mut resp, MAX_MODULE_BLOB_BYTES).map_err(|e| {
            LoaderError::RegistryError {
                host: loc.host.clone(),
                status: Some(resp.status().as_u16()),
                message: format!("failed reading response body: {e}"),
            }
        })?;
        let response_url = resp.get_uri().clone();
        let gzip = gzip_response(&resp);
        let mut headers = std::mem::take(resp.headers_mut());
        if gzip {
            headers.remove("content-encoding");
            headers.remove("content-length");
        }
        Ok((bytes, headers, response_url))
    }

    fn get_oci_response(
        &self,
        UreqOciRegistryClientGetOciResponseArgs {
            loc,
            url,
            required,
            resource,
            lookup,
        }: UreqOciRegistryClientGetOciResponseArgs<'_, '_, '_, '_, '_>,
    ) -> Result<Response<ureq::Body>, LoaderError> {
        let response = self.send_oci_get(UreqOciRegistryClientSendOciGetArgs {
            loc,
            url,
            required,
            resource,
        })?;
        check_oci_get(CheckOciGetArgs {
            loc,
            response,
            resource,
            lookup,
        })
    }

    fn send_oci_get(
        &self,
        UreqOciRegistryClientSendOciGetArgs {
            loc,
            url,
            required,
            resource,
        }: UreqOciRegistryClientSendOciGetArgs<'_, '_, '_>,
    ) -> Result<Response<ureq::Body>, LoaderError> {
        let mut request = Request::get(url);
        if matches!(resource, OciGet::Manifest | OciGet::Blob) {
            request = request.header("Accept-Encoding", "identity");
        }
        if matches!(resource, OciGet::Manifest) {
            for accept in MANIFEST_ACCEPT {
                request = request.header("Accept", *accept);
            }
        }
        let request = request
            .body(None)
            .map_err(|error| registry_request_error(loc, error))?;
        self.send_oci_request(UreqOciRegistryClientSendOciRequestArgs {
            loc,
            required,
            request,
            replayable: true,
        })
    }

    fn send_oci_request(
        &self,
        UreqOciRegistryClientSendOciRequestArgs {
            loc,
            required,
            mut request,
            replayable,
        }: UreqOciRegistryClientSendOciRequestArgs<'_, '_, '_>,
    ) -> Result<Response<ureq::Body>, LoaderError> {
        let method = request.method().clone();
        let operation = match method {
            Method::GET => "Get",
            Method::HEAD => "Head",
            Method::POST => "Post",
            Method::PUT => "Put",
            _ => method.as_str(),
        };
        let http_error = |url: &str, detail: &str| {
            tags_error(
                loc,
                format!(
                    "cannot do HTTP request: {operation} {}: {detail}",
                    go_quote(url, '"')
                ),
            )
        };
        let mut requests = 0;
        loop {
            let uri = request.uri();
            let scheme = uri
                .scheme_str()
                .ok_or_else(|| tags_error(loc, "missing HTTP scheme".to_owned()))?;
            let authority = uri
                .authority()
                .ok_or_else(|| tags_error(loc, "missing HTTP host".to_owned()))?
                .as_str();
            let host = authority.rsplit('@').next().unwrap_or(authority);
            let request_error = |detail: &str| http_error(&uri.to_string(), detail);
            if !matches!(scheme, "http" | "https") {
                return Err(request_error(&format!(
                    "unsupported protocol scheme {}",
                    go_quote(scheme, '"')
                )));
            }
            // Like CUE's transport, acquire credentials per authority. Redirects never
            // copy an Authorization header injected for the previous request.
            let response = self
                .auth
                .send(RegistryAuthSendArgs {
                    scheme,
                    host,
                    required,
                    send: |authorization| {
                        let (parts, mut body) = request.clone().into_parts();
                        let mut empty = ();
                        let body = match &mut body {
                            Some(bytes) => bytes.as_body(),
                            None => empty.as_body(),
                        };
                        let mut request = Request::from_parts(parts, body);
                        if let Some(authorization) = authorization {
                            let value = authorization
                                .parse()
                                .map_err(|error| registry_request_error(loc, error))?;
                            request.headers_mut().insert("authorization", value);
                        }
                        let request = self
                            .agent
                            .configure_request(request)
                            .max_redirects(0)
                            .build();
                        self.agent
                            .run(request)
                            .map_err(|error| tags_error(loc, transport_error(uri, &error)))
                    },
                })
                .map_err(|error| match error {
                    LoaderError::RegistryError {
                        status: None,
                        message,
                        ..
                    } => request_error(&message),
                    _ => error,
                })?;
            requests += 1;

            let drop_body = match response.status().as_u16() {
                301..=303 => true,
                307 | 308 if replayable => false,
                _ => return Ok(response),
            };
            let Some(location) = response
                .headers()
                .get("location")
                .filter(|value| !value.is_empty())
            else {
                return Ok(response);
            };
            let location = String::from_utf8_lossy(location.as_bytes());
            let next_uri = redirect_uri(uri, &location).map_err(|error| request_error(&error))?;
            if requests == 10 {
                return Err(http_error(&location, "stopped after 10 redirects"));
            }
            let referer = (scheme != "https" || next_uri.scheme_str() != Some("http")).then(|| {
                format!(
                    "{scheme}://{host}{}",
                    uri.path_and_query().map_or("/", |path| path.as_str())
                )
            });

            *request.uri_mut() = next_uri;
            let headers = request.headers_mut();
            headers.remove("referer");
            if let Some(referer) = referer {
                let referer = referer
                    .parse()
                    .map_err(|error| registry_request_error(loc, error))?;
                headers.insert("referer", referer);
            }
            if drop_body {
                for header in [
                    "content-encoding",
                    "content-language",
                    "content-location",
                    "content-type",
                    "content-length",
                ] {
                    headers.remove(header);
                }
                *request.body_mut() = None;
                if !matches!(*request.method(), Method::GET | Method::HEAD) {
                    *request.method_mut() = Method::GET;
                }
            }
        }
    }

    fn execute_oci_request(
        &self,
        UreqOciRegistryClientExecuteOciRequestArgs {
            loc,
            required,
            request,
            replayable,
            expected,
        }: UreqOciRegistryClientExecuteOciRequestArgs<'_, '_, '_, '_>,
    ) -> Result<Response<ureq::Body>, LoaderError> {
        let identity = request
            .headers()
            .get("accept-encoding")
            .is_some_and(|value| value == "identity");
        let mut response = self.send_oci_request(UreqOciRegistryClientSendOciRequestArgs {
            loc,
            required,
            request,
            replayable,
        })?;
        let status = response.status();
        if expected.contains(&status) {
            if identity {
                check_identity_encoding(loc, &response)?;
            }
            return Ok(response);
        }
        let message = if status.is_success() {
            format!("unexpected HTTP response code {}", status.as_u16())
        } else {
            let body = read_http_body(&mut response, 64 * 1024).unwrap_or_default();
            http_error_message(status, &body, response.headers())
        };
        Err(LoaderError::RegistryError {
            host: loc.host.clone(),
            status: Some(status.as_u16()),
            message,
        })
    }

    fn get_raw_manifest(
        &self,
        loc: &RegistryLocation,
        reference: &str,
        lookup: Option<(&str, &str)>,
    ) -> Result<RawManifest, ManifestFetchError> {
        check_repository(loc)?;
        check_reference(loc, reference)?;
        let url = format!("{}/manifests/{reference}", repository_url(loc));
        let required = Scope::repository_pull(&loc.repository);
        let response = self.get_oci_response(UreqOciRegistryClientGetOciResponseArgs {
            loc,
            url: &url,
            required: &required,
            resource: OciGet::Manifest,
            lookup,
        })?;
        read_raw_manifest(loc, response, reference)
    }

    fn manifest_matches(
        &self,
        loc: &RegistryLocation,
        reference: &str,
        digest: &str,
    ) -> Result<bool, LoaderError> {
        check_repository(loc)?;
        check_reference(loc, reference)?;
        let url = format!("{}/manifests/{reference}", repository_url(loc));
        let scope = Scope::repository_pull(&loc.repository);
        let mut request = Request::head(url).header("Accept-Encoding", "identity");
        for accept in MANIFEST_ACCEPT {
            request = request.header("Accept", *accept);
        }
        let request = request
            .body(None)
            .map_err(|error| registry_request_error(loc, error))?;
        match self.execute_oci_request(UreqOciRegistryClientExecuteOciRequestArgs {
            loc,
            required: &scope,
            request,
            replayable: true,
            expected: &[StatusCode::OK],
        }) {
            Ok(response) => {
                // A tag alone says nothing about its current content. If HEAD omits
                // the digest, read the manifest before deciding to skip the write.
                if reference != digest
                    && response
                        .headers()
                        .get("docker-content-digest")
                        .is_none_or(|d| d.is_empty())
                {
                    let raw = self
                        .get_raw_manifest(loc, reference, None)
                        .map_err(|error| error.into_loader_error())?;
                    return Ok(digest_matches(digest, &raw.bytes));
                }
                let actual = response_digest(loc, &response, digest)?;
                if content_length(&response).is_none() && !is_empty_digest(actual) {
                    self.get_raw_manifest(loc, actual, None)
                        .map_err(|error| error.into_loader_error())?;
                }
                Ok(actual == digest)
            }
            Err(LoaderError::RegistryError {
                status: Some(404), ..
            }) => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn start_blob_upload(
        &self,
        loc: &RegistryLocation,
        scope: &Scope,
    ) -> Result<Response<ureq::Body>, LoaderError> {
        check_repository(loc)?;
        let url = format!("{}/blobs/uploads/", repository_url(loc));
        let request = Request::post(url)
            .header("Content-Length", "0")
            .body(None)
            .map_err(|error| registry_request_error(loc, error))?;
        self.execute_oci_request(UreqOciRegistryClientExecuteOciRequestArgs {
            loc,
            required: scope,
            request,
            replayable: true,
            expected: &[StatusCode::ACCEPTED],
        })
    }

    fn upload_blob(
        &self,
        UreqOciRegistryClientUploadBlobArgs {
            loc,
            desc,
            bytes,
            replayable,
        }: UreqOciRegistryClientUploadBlobArgs<'_, '_, '_>,
    ) -> Result<(), LoaderError> {
        let scope = Scope::repository_push(&loc.repository);
        let response = self.start_blob_upload(loc, &scope)?;
        let location = upload_location(loc, &response)?;
        let request = Request::put(url_with_digest(&location, &desc.digest))
            .header("Content-Type", "application/octet-stream")
            .header("Content-Range", upload_range(0, desc.size))
            .header("Expect", "100-continue")
            .body(Some(bytes))
            .map_err(|error| registry_request_error(loc, error))?;
        self.execute_oci_request(UreqOciRegistryClientExecuteOciRequestArgs {
            loc,
            required: &scope,
            request,
            replayable,
            expected: &[StatusCode::CREATED],
        })?;
        Ok(())
    }
}

impl OciPushClient for UreqOciRegistryClient {
    fn resolve_publish_location(
        &self,
        base_module: &str,
        version: &str,
    ) -> Result<RegistryLocation, LoaderError> {
        let location = self
            .config()?
            .resolve(base_module, version)
            .ok_or_else(|| LoaderError::registry_error(format!(
                "cannot resolve {base_module} (version {}) to registry: no registry configured for module",
                go_quote(version, '"')
            )))?;
        self.auth.validate_config()?;
        Ok(location)
    }

    fn blob_exists(&self, loc: &RegistryLocation, digest: &str) -> Result<bool, LoaderError> {
        self.blob_size(loc, digest).map(|size| size.is_some())
    }

    fn push_blob(
        &self,
        loc: &RegistryLocation,
        desc: &OciDescriptor,
        bytes: &[u8],
    ) -> Result<(), LoaderError> {
        self.upload_blob(UreqOciRegistryClientUploadBlobArgs {
            loc,
            desc,
            bytes,
            replayable: true,
        })
    }

    fn push_module_zip(
        &self,
        loc: &RegistryLocation,
        desc: &OciDescriptor,
        bytes: &[u8],
    ) -> Result<(), LoaderError> {
        // CUE uploads the module ZIP through a section reader without GetBody.
        self.upload_blob(UreqOciRegistryClientUploadBlobArgs {
            loc,
            desc,
            bytes,
            replayable: bytes.is_empty(),
        })
    }

    fn push_manifest(&self, loc: &RegistryLocation, bytes: &[u8]) -> Result<(), LoaderError> {
        self.push_manifest_with_media_type(loc, bytes, IMAGE_MANIFEST_MEDIA_TYPE)
    }
}

impl OciMirrorDestination for UreqOciRegistryClient {
    fn blob_size(&self, loc: &RegistryLocation, digest: &str) -> Result<Option<u64>, LoaderError> {
        if !is_valid_digest(digest) {
            return Err(tags_error(loc, BADLY_FORMED_DIGEST.to_owned()));
        }
        check_repository(loc)?;
        let repository = repository_url(loc);
        let url = format!("{repository}/blobs/{digest}");
        let scope = Scope::repository_pull(&loc.repository);
        let request = Request::head(&url)
            .header("Accept-Encoding", "identity")
            .body(None)
            .map_err(|error| registry_request_error(loc, error))?;
        let response = match self.execute_oci_request(UreqOciRegistryClientExecuteOciRequestArgs {
            loc,
            required: &scope,
            request,
            replayable: true,
            expected: &[StatusCode::OK],
        }) {
            Ok(response) => response,
            Err(LoaderError::RegistryError {
                status: Some(404), ..
            }) => return Ok(None),
            Err(error) => return Err(error),
        };
        let digest = response_digest(loc, &response, digest)?;
        if let Some(size) = content_length(&response) {
            return Ok(Some(size));
        }
        if is_empty_digest(digest) {
            return Ok(Some(0));
        }
        // A HEAD without Content-Length is valid. Go asks for the first byte to
        // find the total size in Content-Range without downloading the entire blob.
        let digest = digest.to_owned();
        drop(response);
        let url = format!("{repository}/blobs/{digest}");
        let request = Request::get(url)
            .header("Accept-Encoding", "identity")
            .header("Range", "bytes=0-0")
            .body(None)
            .map_err(|error| registry_request_error(loc, error))?;
        let response = self.execute_oci_request(UreqOciRegistryClientExecuteOciRequestArgs {
            loc,
            required: &scope,
            request,
            replayable: true,
            expected: &[StatusCode::OK, StatusCode::PARTIAL_CONTENT],
        })?;
        let size = ranged_blob_size(loc, &response)?;
        response_digest(loc, &response, &digest)?;
        Ok(Some(size))
    }

    fn manifest_exists(&self, loc: &RegistryLocation, digest: &str) -> Result<bool, LoaderError> {
        self.manifest_matches(loc, digest, digest)
    }

    fn tag_matches(&self, loc: &RegistryLocation, digest: &str) -> Result<bool, LoaderError> {
        self.manifest_matches(loc, &loc.tag, digest)
    }

    fn index_referrers(
        &self,
        loc: &RegistryLocation,
        subject: &str,
        referrers: &[OciDescriptor],
    ) -> Result<(), LoaderError> {
        self.update_referrers_tag(loc, subject, referrers)
    }

    fn push_manifest_with_media_type(
        &self,
        loc: &RegistryLocation,
        bytes: &[u8],
        media_type: &str,
    ) -> Result<(), LoaderError> {
        check_repository(loc)?;
        check_reference(loc, &loc.tag)?;
        let url = format!("{}/manifests/{}", repository_url(loc), loc.tag);
        let scope = Scope::repository_push(&loc.repository);
        let request = Request::put(url)
            .header("Content-Type", media_type)
            .header("Expect", "100-continue")
            .body(Some(bytes))
            .map_err(|error| registry_request_error(loc, error))?;
        self.execute_oci_request(UreqOciRegistryClientExecuteOciRequestArgs {
            loc,
            required: &scope,
            request,
            replayable: true,
            expected: &[StatusCode::CREATED],
        })?;
        Ok(())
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
        let raw = self
            .get_raw_manifest(&loc, &loc.tag, Some((base_module, version)))
            .map_err(|error| error.into_loader_error())?;
        let mut manifest = decode_manifest(&raw).map_err(|error| {
            LoaderError::registry_error(format!("module {base_module}@{version}: {error}"))
        })?;
        // Go reports the response's media type, not the manifest's own field.
        manifest.media_type = Some(raw.media_type);
        Ok(manifest)
    }

    fn download_blob(
        &self,
        base_module: &str,
        version: &str,
        digest: &str,
    ) -> Result<Vec<u8>, LoaderError> {
        let loc = self.resolve_loc(base_module, version)?;
        let bytes = self.get_blob(&loc, digest)?;
        verify_digest(digest, &bytes, &loc.host)?;
        Ok(bytes)
    }

    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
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
            let (bytes, headers, response_url) =
                match self.get_with_oci_auth(UreqOciRegistryClientGetWithOciAuthArgs {
                    loc: &loc,
                    url: &next,
                    required,
                    resource: OciGet::Tags,
                    lookup: Some((base_module, "")),
                }) {
                    Ok(response) => response,
                    Err(LoaderError::ModuleNotFound { .. }) => break,
                    Err(error) => return Err(error),
                };
            let parsed: TagsListResponse = serde_json::from_slice(&bytes).map_err(|error| {
                tags_error(
                    &loc,
                    format!("cannot unmarshal tags list response: {error}"),
                )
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

impl OciMirrorSource for UreqOciRegistryClient {
    fn fetch_manifest_bytes(
        &self,
        module: &Version,
        reference: Option<&str>,
    ) -> Result<RawManifest, ManifestFetchError> {
        let base = module.base_path();
        let version = module.version();
        let loc = self.resolve_loc(base, version)?;
        check_module_location(&loc, module).map_err(LoaderError::registry_error)?;
        let lookup = reference.is_none().then_some((base, version));
        self.get_raw_manifest(&loc, reference.unwrap_or(&loc.tag), lookup)
    }

    fn list_referrers(
        &self,
        module: &Version,
        digest: &str,
    ) -> Result<Vec<OciDescriptor>, LoaderError> {
        let loc = self.resolve_loc(module.base_path(), module.version())?;
        self.referrers_at(&loc, digest)
    }

    fn fetch_blob(&self, module: &Version, digest: &str) -> Result<Vec<u8>, LoaderError> {
        let loc = self.resolve_loc(module.base_path(), module.version())?;
        self.get_blob(&loc, digest)
    }
}

impl UreqOciRegistryClient {
    /// Downloads a blob without checking its digest, validating the request like ociclient.
    fn get_blob(&self, loc: &RegistryLocation, digest: &str) -> Result<Vec<u8>, LoaderError> {
        if !is_valid_digest(digest) {
            return Err(tags_error(loc, BADLY_FORMED_DIGEST.to_owned()));
        }
        check_repository(loc)?;
        let url = format!("{}/blobs/{digest}", repository_url(loc));
        let required = Scope::repository_pull(&loc.repository);
        let (bytes, _, _) = self.get_with_oci_auth(UreqOciRegistryClientGetWithOciAuthArgs {
            loc,
            url: &url,
            required: &required,
            resource: OciGet::Blob,
            lookup: None,
        })?;
        Ok(bytes)
    }
}

pub(crate) fn check_module_location(
    loc: &RegistryLocation,
    module: &Version,
) -> Result<(), String> {
    if loc.repository.is_empty() {
        return Err(format!(
            "module {module} unexpectedly resolved to empty location"
        ));
    }
    if loc.tag.is_empty() {
        return Err(format!(
            "module {module} unexpectedly resolved to empty tag"
        ));
    }
    Ok(())
}

fn repository_url(loc: &RegistryLocation) -> String {
    format!("{}://{}/v2/{}", loc.scheme, loc.host, loc.repository)
}

fn check_repository(loc: &RegistryLocation) -> Result<(), LoaderError> {
    if is_valid_repository(&loc.repository) {
        Ok(())
    } else {
        Err(tags_error(
            loc,
            "invalid OCI request: name invalid: invalid repository name".to_owned(),
        ))
    }
}

pub(crate) fn sha256_digest(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

fn digest_parts(digest: &str) -> Option<(&str, &str)> {
    let (algorithm, value) = digest.split_once(':')?;
    let length = match algorithm {
        "sha256" => 64,
        "sha384" => 96,
        "sha512" => 128,
        _ => return None,
    };
    (value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()))
    .then_some((algorithm, value))
}

pub(crate) fn is_valid_digest(digest: &str) -> bool {
    digest_parts(digest).is_some()
}

fn is_empty_digest(digest: &str) -> bool {
    is_valid_digest(digest) && digest_matches(digest, &[])
}

/// Reports whether `bytes` hash to `digest`; digests of unknown algorithms are not checked.
fn digest_matches(digest: &str, bytes: &[u8]) -> bool {
    match digest_parts(digest) {
        Some(("sha256", value)) => value == hex::encode(Sha256::digest(bytes)),
        Some(("sha384", value)) => value == hex::encode(Sha384::digest(bytes)),
        Some(("sha512", value)) => value == hex::encode(Sha512::digest(bytes)),
        _ => true,
    }
}

fn response_digest<'a>(
    loc: &RegistryLocation,
    response: &'a Response<ureq::Body>,
    known: &'a str,
) -> Result<&'a str, LoaderError> {
    let digest = response
        .headers()
        .get("docker-content-digest")
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .unwrap_or(known);
    if is_valid_digest(digest) {
        Ok(digest)
    } else {
        Err(tags_error(
            loc,
            format!(
                "invalid descriptor in response: bad digest {} found in response",
                go_quote(digest, '"')
            ),
        ))
    }
}

fn ranged_blob_size(
    loc: &RegistryLocation,
    response: &Response<ureq::Body>,
) -> Result<u64, LoaderError> {
    let invalid = |detail| tags_error(loc, format!("invalid descriptor in response: {detail}"));
    if response.status() == StatusCode::PARTIAL_CONTENT {
        let range = response
            .headers()
            .get("content-range")
            .and_then(|value| value.to_str().ok())
            .filter(|value| !value.is_empty())
            .ok_or_else(|| invalid("no Content-Range in partial content response".to_owned()))?;
        range
            .rsplit_once('/')
            .and_then(|(_, size)| size.parse().ok())
            .ok_or_else(|| invalid(format!("malformed Content-Range {}", go_quote(range, '"'))))
    } else {
        content_length(response).ok_or_else(|| invalid("unknown content length".to_owned()))
    }
}

fn registry_request_error(loc: &RegistryLocation, error: impl std::fmt::Display) -> LoaderError {
    tags_error(loc, format!("invalid OCI request: {error}"))
}

fn content_length(response: &Response<ureq::Body>) -> Option<u64> {
    if gzip_response(response) {
        return None;
    }
    response
        .headers()
        .get("content-length")?
        .to_str()
        .ok()?
        .parse()
        .ok()
}

fn check_identity_encoding(
    loc: &RegistryLocation,
    response: &Response<ureq::Body>,
) -> Result<(), LoaderError> {
    if let Some(encoding) = response.headers().get("content-encoding")
        && !encoding.is_empty()
        && encoding != "identity"
        && !gzip_response(response)
    {
        let encoding = String::from_utf8_lossy(encoding.as_bytes());
        return Err(tags_error(
            loc,
            format!("unexpected Content-Encoding {}", go_quote(&encoding, '"')),
        ));
    }
    Ok(())
}

fn upload_location(
    loc: &RegistryLocation,
    response: &Response<ureq::Body>,
) -> Result<String, LoaderError> {
    let header = response
        .headers()
        .get("location")
        .filter(|header| !header.is_empty())
        .ok_or_else(|| tags_error(loc, "no Location found in response".to_owned()))?;
    let invalid = || tags_error(loc, "invalid Location URL found in response".to_owned());
    let header = header.to_str().map_err(|_| invalid())?;
    if invalid_url_escape(header).is_some() {
        return Err(invalid());
    }
    resolve_http_url(response.get_uri(), header).ok_or_else(invalid)
}

fn redirect_uri(current: &Uri, location: &str) -> Result<Uri, String> {
    let invalid = |detail: &str| {
        let quoted = go_quote(location, '"');
        format!("failed to parse Location header {quoted}: parse {quoted}: {detail}")
    };
    if let Some(escape) = invalid_url_escape(location) {
        let escape = go_quote(&String::from_utf8_lossy(escape), '"');
        return Err(invalid(&format!("invalid URL escape {escape}")));
    }
    resolve_http_url(current, location)
        .and_then(|url| url.parse().ok())
        .ok_or_else(|| invalid("invalid URL"))
}

fn invalid_url_escape(link: &str) -> Option<&[u8]> {
    let (url, fragment) = link.split_once('#').unwrap_or((link, ""));
    let path = url.split_once('?').map_or(url, |(path, _)| path);
    for component in [path.as_bytes(), fragment.as_bytes()] {
        for (index, &byte) in component.iter().enumerate() {
            if byte == b'%' {
                let escape = &component[index..(index + 3).min(component.len())];
                if escape.len() != 3 || !escape[1..].iter().all(u8::is_ascii_hexdigit) {
                    return Some(escape);
                }
            }
        }
    }
    None
}

fn url_with_digest(location: &str, digest: &str) -> String {
    let (location, separator) = match location.split_once('?') {
        Some((url, "")) => (url, '?'),
        Some(_) => (location, '&'),
        None => (location, '?'),
    };
    format!("{location}{separator}digest={}", escape_query(digest))
}

fn upload_range(start: u64, end: u64) -> String {
    format!("{start}-{}", end.saturating_sub(1))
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
    resolve_http_url(current, link)
        .ok_or_else(|| format!("invalid URL in Link={}", go_quote(header, '"')))
}

fn resolve_http_url(current: &Uri, link: &str) -> Option<String> {
    let link = link.split_once('#').map_or(link, |(url, _)| url);
    let escaped;
    let path = link.split_once('?').map_or(link, |(path, _)| path);
    let link = if path.contains(' ') {
        escaped = format!("{}{}", path.replace(' ', "%20"), &link[path.len()..]);
        &escaped
    } else {
        link
    };
    let scheme = current.scheme_str()?;
    let host = current.authority()?;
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
        let (parent, _) = current.path().rsplit_once('/')?;
        format!("{origin}{parent}/{link}")
    };
    let uri: Uri = next.parse().ok()?;
    let path = uri.path();
    if !path.split('/').any(|segment| matches!(segment, "." | "..")) {
        return Some(next);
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
    parts.path_and_query = Some(normalized.parse().ok()?);
    Uri::from_parts(parts).ok().map(|uri| uri.to_string())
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

/// Reads a manifest, verifying it against `Docker-Content-Digest` or a requested digest
/// as ociclient does.
fn read_raw_manifest(
    loc: &RegistryLocation,
    mut response: Response<ureq::Body>,
    reference: &str,
) -> Result<RawManifest, ManifestFetchError> {
    let has_header = response
        .headers()
        .get("docker-content-digest")
        .is_some_and(|value| !value.is_empty());
    let header_digest = has_header
        .then(|| response_digest(loc, &response, "").map(str::to_owned))
        .transpose()?;
    let known_length = response.headers().contains_key("content-length");
    let bytes = read_http_body(&mut response, MAX_MODULE_BLOB_BYTES).map_err(|error| {
        let message = match error {
            ureq::Error::Io(error) if error.kind() == ErrorKind::UnexpectedEof => {
                "unexpected EOF".to_owned()
            }
            error => error.to_string(),
        };
        ManifestFetchError::Read(message)
    })?;
    let media_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .map_or_else(
            || "application/octet-stream".to_owned(),
            normalize_media_type,
        );
    // A registry may return a digest computed using a different algorithm.
    // Verify both independently, hashing only once if the values coincide.
    if !digest_matches(reference, &bytes)
        || header_digest
            .as_deref()
            .is_some_and(|header| header != reference && !digest_matches(header, &bytes))
    {
        // Without a length, ociclient buffers the body and checks it before returning.
        return Err(if known_length {
            ManifestFetchError::Read(DIGEST_MISMATCH.to_owned())
        } else {
            tags_error(loc, "body digest mismatch".to_owned()).into()
        });
    }
    Ok(RawManifest { bytes, media_type })
}

/// Decodes an OCI manifest as modregistry's `unmarshalManifest` does.
pub(crate) fn decode_manifest(raw: &RawManifest) -> Result<OciModuleManifest, String> {
    let RawManifest { bytes, media_type } = raw;
    if !media_type.ends_with("+json") && !media_type.ends_with("/json") {
        return Err(format!(
            "expected JSON media type but {} does not look like JSON",
            go_quote(media_type, '"')
        ));
    }
    serde_json::from_slice(bytes)
        .map_err(|error| format!("cannot decode {media_type} content as manifest: {error}"))
}

pub(crate) const INVALID_REFERENCE: &str = "invalid OCI request: 404 Not Found: page not found";

/// ociclient's error for a manifest reference that is neither a tag nor a digest.
fn check_reference(loc: &RegistryLocation, reference: &str) -> Result<(), LoaderError> {
    if is_valid_tag(reference) || is_valid_digest(reference) {
        Ok(())
    } else {
        Err(tags_error(loc, INVALID_REFERENCE.to_owned()))
    }
}

/// ociclient's error for a digest that is not `algorithm:encoded`.
const BADLY_FORMED_DIGEST: &str = "invalid OCI request: digest invalid: badly formed digest";

/// ociclient's error when content does not match its digest.
pub(crate) const DIGEST_MISMATCH: &str = "digest mismatch when reading blob";

struct CheckOciGetArgs<'a0, 'a1, 'a2> {
    loc: &'a0 RegistryLocation,
    response: Response<ureq::Body>,
    resource: OciGet,
    lookup: Option<(&'a1 str, &'a2 str)>,
}

/// Checks the response to an OCI GET, mapping a missing module version to
/// `ModuleNotFound` when `lookup` names it.
fn check_oci_get(
    CheckOciGetArgs {
        loc,
        mut response,
        resource,
        lookup,
    }: CheckOciGetArgs<'_, '_, '_>,
) -> Result<Response<ureq::Body>, LoaderError> {
    let status = response.status();
    if !status.is_success() {
        let body = read_http_body(&mut response, 64 * 1024).unwrap_or_default();
        return Err(oci_get_error(OciGetErrorArgs {
            loc,
            status,
            body: &body,
            headers: response.headers(),
            lookup,
        }));
    }
    if status != StatusCode::OK {
        return Err(LoaderError::RegistryError {
            host: loc.host.clone(),
            status: Some(status.as_u16()),
            message: format!("unexpected HTTP response code {}", status.as_u16()),
        });
    }
    if matches!(resource, OciGet::Manifest | OciGet::Blob) {
        check_identity_encoding(loc, &response)?;
    }
    Ok(response)
}

struct OciGetErrorArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    loc: &'a0 RegistryLocation,
    status: StatusCode,
    body: &'a1 [u8],
    headers: &'a2 HeaderMap,
    lookup: Option<(&'a3 str, &'a4 str)>,
}

fn oci_get_error(
    OciGetErrorArgs {
        loc,
        status,
        body,
        headers,
        lookup,
    }: OciGetErrorArgs<'_, '_, '_, '_, '_>,
) -> LoaderError {
    let oci = first_wire_error(body, headers);
    if let Some((module, version)) = lookup
        && (matches!(status, StatusCode::NOT_FOUND | StatusCode::FORBIDDEN)
            || oci
                .as_ref()
                .is_some_and(|err| matches!(err.code.as_str(), "NAME_UNKNOWN" | "NAME_INVALID")))
    {
        return LoaderError::ModuleNotFound {
            module: module.to_owned(),
            version: version.to_owned(),
            reason: format!("registry '{}' returned HTTP {}", loc.host, status.as_u16()),
        };
    }
    LoaderError::RegistryError {
        host: loc.host.clone(),
        status: Some(status.as_u16()),
        message: http_error_message_with_oci(HttpErrorMessageWithOciArgs {
            status,
            body,
            oci: oci.as_ref(),
            headers,
        }),
    }
}

/// Reports whether any OCI error in the body has `code`, as Go's `errors.Is` does
/// for a `WireErrors` response.
fn has_wire_error(body: &[u8], headers: &HeaderMap, code: &str) -> bool {
    wire_errors(body, headers).is_some_and(|errors| errors.iter().any(|error| error.code == code))
}

pub(crate) fn http_error_message(status: StatusCode, body: &[u8], headers: &HeaderMap) -> String {
    let oci = first_wire_error(body, headers);
    http_error_message_with_oci(HttpErrorMessageWithOciArgs {
        status,
        body,
        oci: oci.as_ref(),
        headers,
    })
}

/// Formats an HTTP error from its raw body, without OCI error parsing, as Go's
/// `ociregistry.NewHTTPError(nil, ...)` does for token endpoint responses.
pub(crate) fn http_error_raw_message(
    status: StatusCode,
    body: &[u8],
    headers: &HeaderMap,
) -> String {
    http_error_message_with_oci(HttpErrorMessageWithOciArgs {
        status,
        body,
        oci: None,
        headers,
    })
}

fn first_wire_error(body: &[u8], headers: &HeaderMap) -> Option<WireError> {
    wire_errors(body, headers).and_then(|errors| errors.into_iter().next())
}

/// Parses OCI error codes from a JSON error response; other bodies are reported verbatim.
fn wire_errors(body: &[u8], headers: &HeaderMap) -> Option<Vec<WireError>> {
    let content_type = headers
        .get("content-type")
        .and_then(|value| value.to_str().ok());
    if !content_type.is_some_and(is_json_media_type) {
        return None;
    }
    serde_json::from_slice::<WireErrors>(body)
        .ok()
        .map(|response| response.errors)
}

fn normalize_media_type(content_type: &str) -> String {
    content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

/// Ports ociclient's `isJSONMediaType`: `application/json` or an `application/*+json` suffix.
fn is_json_media_type(content_type: &str) -> bool {
    normalize_media_type(content_type)
        .strip_prefix("application/")
        .is_some_and(|subtype| subtype.split('+').any(|part| part == "json"))
}

struct HttpErrorMessageWithOciArgs<'a0, 'a1, 'a2> {
    status: StatusCode,
    body: &'a0 [u8],
    oci: Option<&'a1 WireError>,
    headers: &'a2 HeaderMap,
}

/// Ports Go's `modregistry.registryHTTPError.Error`.
fn http_error_message_with_oci(
    HttpErrorMessageWithOciArgs {
        status,
        body,
        oci,
        headers,
    }: HttpErrorMessageWithOciArgs<'_, '_, '_>,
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
    if let Some(value) = headers
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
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

pub(crate) fn verify_digest(digest: &str, bytes: &[u8], host: &str) -> Result<(), LoaderError> {
    if digest_matches(digest, bytes) {
        Ok(())
    } else {
        Err(LoaderError::RegistryError {
            host: host.to_owned(),
            status: None,
            message: DIGEST_MISMATCH.to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn pagination_links_resolve_against_previous_page() {
        let current = "https://example.com/v2/module/tags/list?n=1000"
            .parse()
            .unwrap();
        assert_eq!(
            tags_next_url(&current, r#"<?last=v0.1.0&n=1000>; rel="next""#).unwrap(),
            "https://example.com/v2/module/tags/list?last=v0.1.0&n=1000"
        );
        assert_eq!(
            tags_next_url(
                &current,
                r#"</v2/module/tags/list?last=v0.1.0>; rel="next""#
            )
            .unwrap(),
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
            http_error_message_with_oci(HttpErrorMessageWithOciArgs {
                status: StatusCode::TOO_MANY_REQUESTS,
                body: b"",
                oci: Some(&oci),
                headers: &headers
            }),
            "429 Too Many Requests (retry after 1m5s)"
        );
        assert_eq!(
            http_error_message(
                StatusCode::BAD_GATEWAY,
                b"\n  origin unavailable\nplease retry",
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
        let zip_digest = sha256_digest(&zip_bytes);
        let mod_digest = sha256_digest(mod_bytes);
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
