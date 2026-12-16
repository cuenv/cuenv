//! The registry and module cache used by Go's `modload.Registry`.

use std::path::{Path, PathBuf};

use rscue_core::decode_source;

use crate::cache::CueCacheLayout;
use crate::error::LoaderError;
use crate::modfile::{MODULE_FILE, ModFileParser, ModuleFile};
use crate::modload_error::TidyError;
use crate::module::{Version, check_path_without_version, go_quote, split_package_version};
use crate::registry::{
    CUE_MODULE_ARTIFACT_TYPE, CUE_MODULE_FILE_MEDIA_TYPE, DIGEST_MISMATCH,
    IMAGE_MANIFEST_MEDIA_TYPE, OciRegistryClient,
};
use crate::semver;

/// Ports Go's `modload.Registry`, for loading module source and requirements.
pub trait Registry {
    /// Ports Go's `Registry.Fetch`, returning a directory with the module's files.
    ///
    /// # Errors
    ///
    /// Returns an error if fetch fails.
    fn fetch(&self, m: &Version) -> Result<PathBuf, TidyError>;

    /// Ports Go's `Registry.ModFile`, reading the module file independently of its source.
    ///
    /// # Errors
    ///
    /// Returns an error if mod file fails.
    fn mod_file(&self, m: &Version) -> Result<ModuleFile, TidyError>;

    /// Ports Go's `Registry.ModuleVersions`, filtering by a major suffix if present.
    ///
    /// # Errors
    ///
    /// Returns an error if module versions fails.
    fn module_versions(&self, path: &str) -> Result<Vec<String>, TidyError>;
}

/// Ports Go's `modcache.Cache` over the OCI registry client and on-disk module cache.
pub struct CacheRegistry<R, P> {
    client: R,
    parser: P,
    cache: CueCacheLayout,
}

impl<R: OciRegistryClient, P: ModFileParser> CacheRegistry<R, P> {
    /// Creates a registry backed by an OCI client and a Go-compatible module cache.
    pub fn new(client: R, cache: CueCacheLayout, parser: P) -> Self {
        Self {
            client,
            parser,
            cache,
        }
    }

    /// Ports Go's `GetModule` manifest checks and fetches the requested blob.
    fn download_layer(&self, m: &Version, index: usize) -> Result<Vec<u8>, LoaderError> {
        let manifest = self
            .client
            .fetch_module_manifest(m.base_path(), m.version())?;
        let media_type = manifest
            .media_type
            .as_deref()
            .unwrap_or(IMAGE_MANIFEST_MEDIA_TYPE);
        validate_module_manifest(m, &manifest, media_type)?;
        self.client
            .download_blob(m.base_path(), m.version(), &manifest.layers[index].digest)
            .map_err(|error| match error {
                // Go's Module.GetZip and Module.ModuleFile return the blob
                // error directly. It acquires module context at the caller,
                // and modcache wraps errors reading the zip stream.
                LoaderError::RegistryError { message, .. }
                    if index == 0 && message == DIGEST_MISMATCH =>
                {
                    LoaderError::registry_error(format!(
                        "failed to get module zip contents: {message}"
                    ))
                }
                LoaderError::RegistryError { message, .. } => LoaderError::registry_error(message),
                error => error,
            })
    }
}

impl<R: OciRegistryClient, P: ModFileParser> Registry for CacheRegistry<R, P> {
    fn fetch(&self, m: &Version) -> Result<PathBuf, TidyError> {
        check_cache_version(m, m.version())?;
        self.cache
            .ensure_extracted_zip(m.base_path(), m.version(), || self.download_layer(m, 0))
            .map_err(|error| registry_error(&m.to_string(), error))
    }

    fn mod_file(&self, m: &Version) -> Result<ModuleFile, TidyError> {
        check_cache_version(m, &m.to_string())?;
        let bytes = self
            .cache
            .ensure_mod_file(m.base_path(), m.version(), || self.download_layer(m, 1))
            .map_err(|error| registry_error(&m.to_string(), error))?;
        let source = decode_source(&bytes);
        self.parser
            .parse_strict(Path::new(MODULE_FILE), &source)
            .map_err(|source| TidyError::RegistryFile {
                module: m.clone(),
                source: Box::new(source),
            })
    }

    fn module_versions(&self, path: &str) -> Result<Vec<String>, TidyError> {
        module_versions(&self.client, path)
    }
}

/// Lists module versions in semver order, filtering by a major suffix if present.
///
/// # Errors
///
/// Returns an error if module versions fails.
#[expect(
    clippy::match_same_arms,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
pub fn module_versions(
    client: &(impl OciRegistryClient + ?Sized),
    path: &str,
) -> Result<Vec<String>, TidyError> {
    let (base, major, has_major) = split_package_version(path);
    let mut versions = match client.list_module_versions(base) {
        Ok(versions) => versions,
        Err(LoaderError::ModuleNotFound { .. }) => return Ok(Vec::new()),
        Err(LoaderError::RegistryError {
            status: Some(403), ..
        }) => return Ok(Vec::new()),
        Err(error) => return Err(registry_error(path, error)),
    };
    versions.retain(|v| semver::is_canonical(v) && (!has_major || semver::major(v) == major));
    semver::sort(&mut versions);
    Ok(versions)
}

/// Ports the version checks made by Go's `modcache.downloadDir` and `cachePath`.
fn check_cache_version(m: &Version, invalid: &str) -> Result<(), TidyError> {
    if !m.is_canonical() {
        return Err(TidyError::Other(format!(
            "non-semver module version {}",
            go_quote(invalid, '"')
        )));
    }
    check_path_without_version(m.base_path()).map_err(Into::into)
}

/// Ports Go's `modregistry.ModuleError` formatting.
pub fn registry_error(module: &str, source: LoaderError) -> TidyError {
    TidyError::RegistryFailure {
        module: module.to_owned(),
        source,
    }
}

/// Ports Go's `modregistry.WrapModuleError`, retaining existing module context.
pub fn wrap_module_error(action: &str, module: &Version, error: TidyError) -> TidyError {
    if error.has_registry_context() {
        error
    } else {
        error.module_context(format!("{action} {module}: "))
    }
}

/// Validates the OCI manifest conventions shared by fetch and mirror.
pub fn validate_module_manifest(
    m: &Version,
    manifest: &crate::OciModuleManifest,
    media_type: &str,
) -> Result<(), LoaderError> {
    let invalid = LoaderError::registry_error;
    if manifest.config.media_type != CUE_MODULE_ARTIFACT_TYPE {
        return Err(invalid(format!(
            "{m} does not resolve to a manifest (media type is {})",
            go_quote(media_type, '"')
        )));
    }
    let [_, mod_file] = manifest.layers.as_slice() else {
        return Err(invalid(format!(
            "module manifest should refer to exactly two blobs, but got {}",
            manifest.layers.len()
        )));
    };
    if mod_file.media_type != CUE_MODULE_FILE_MEDIA_TYPE
        && mod_file.artifact_type.as_deref() != Some(CUE_MODULE_FILE_MEDIA_TYPE)
    {
        return Err(invalid(format!(
            "unexpected media type {} for module file blob",
            go_quote(&mod_file.media_type, '"')
        )));
    }
    Ok(())
}
