//! The registry and module cache used by Go's `modload.Registry`.

use std::path::{Path, PathBuf};

use crate::cache::CueCacheLayout;
use crate::error::LoaderError;
use crate::modfile::{ModuleFile, parse_strict};
use crate::module::{Version, check_path_without_version, go_quote, split_package_version};
use crate::registry::{CUE_MODULE_ARTIFACT_TYPE, CUE_MODULE_FILE_MEDIA_TYPE, OciRegistryClient};
use crate::semver;

use super::TidyError;

/// Ports Go's `modload.Registry`, for loading module source and requirements.
pub trait Registry {
    /// Ports Go's `Registry.Fetch`, returning a directory with the module's files.
    fn fetch(&self, m: &Version) -> Result<PathBuf, TidyError>;

    /// Ports Go's `Registry.ModFile`, reading the module file independently of its source.
    fn mod_file(&self, m: &Version) -> Result<ModuleFile, TidyError>;

    /// Ports Go's `Registry.ModuleVersions`, filtering by a major suffix if present.
    fn module_versions(&self, path: &str) -> Result<Vec<String>, TidyError>;
}

/// Ports Go's `modcache.Cache` over the OCI registry client and on-disk module cache.
pub struct CacheRegistry<R> {
    client: R,
    cache: CueCacheLayout,
}

impl<R: OciRegistryClient> CacheRegistry<R> {
    /// Creates a registry backed by an OCI client and a Go-compatible module cache.
    pub fn new(client: R, cache: CueCacheLayout) -> Self {
        Self { client, cache }
    }

    /// Ports Go's `GetModule` manifest checks and fetches the requested blob.
    fn download_layer(&self, m: &Version, index: usize) -> Result<Vec<u8>, LoaderError> {
        let manifest = self
            .client
            .fetch_module_manifest(m.base_path(), m.version())?;
        let invalid = |message| LoaderError::RegistryError {
            host: String::new(),
            status: None,
            message,
        };
        if manifest.config.media_type != CUE_MODULE_ARTIFACT_TYPE {
            let media_type = manifest
                .media_type
                .as_deref()
                .unwrap_or("application/vnd.oci.image.manifest.v1+json");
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
        self.client
            .download_blob(m.base_path(), m.version(), &manifest.layers[index].digest)
            .map_err(|error| match error {
                // Go's Module.GetZip and Module.ModuleFile return the blob
                // error directly. It acquires module context at the caller.
                LoaderError::RegistryError { message, .. } => invalid(message),
                error => error,
            })
    }
}

impl<R: OciRegistryClient> Registry for CacheRegistry<R> {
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
        let source = std::str::from_utf8(&bytes).map_err(|error| {
            TidyError::RegistryModule(format!("module {m}: invalid module file syntax: {error}"))
        })?;
        parse_strict(Path::new("cue.mod/module.cue"), source).map_err(|error| {
            let text = format!("module {m}: {}", error.concise());
            match error {
                TidyError::NoLanguageVersion(_) => TidyError::NoLanguageVersion(text),
                _ => TidyError::RegistryModule(text),
            }
        })
    }

    fn module_versions(&self, path: &str) -> Result<Vec<String>, TidyError> {
        let (base, major, has_major) = split_package_version(path);
        let mut versions = match self.client.list_module_versions(base) {
            Ok(versions) => versions,
            Err(LoaderError::ModuleNotFound { .. }) => return Ok(Vec::new()),
            Err(LoaderError::RegistryError { status: Some(403), .. }) => return Ok(Vec::new()),
            Err(error) => return Err(registry_error(path, error)),
        };
        versions.retain(|v| semver::is_valid(v) && (!has_major || semver::major(v) == major));
        semver::sort(&mut versions);
        Ok(versions)
    }
}

/// Ports the version checks made by Go's `modcache.downloadDir` and `cachePath`.
fn check_cache_version(m: &Version, invalid: &str) -> Result<(), TidyError> {
    if !m.is_canonical() {
        return Err(TidyError::Other(format!(
            "non-semver module version {}",
            go_quote(invalid, '"')
        )));
    }
    check_path_without_version(m.base_path()).map_err(|error| TidyError::Other(error.to_string()))
}

/// Ports Go's `modregistry.ModuleError` formatting.
fn registry_error(module: &str, error: LoaderError) -> TidyError {
    match error {
        LoaderError::ModuleNotFound { .. } | LoaderError::RegistryError { status: Some(403), .. } => {
            TidyError::RegistryModule(format!("module {module} not found"))
        }
        LoaderError::RegistryError { host, message, .. } if !host.is_empty() => {
            TidyError::RegistryModule(format!(
                "module {module} in registry {}: {message}",
                go_quote(&host, '"')
            ))
        }
        LoaderError::RegistryError { message, .. } | LoaderError::AuthError { message } => {
            TidyError::Other(message)
        }
        error => TidyError::Other(error.to_string()),
    }
}

/// Ports Go's `modregistry.WrapModuleError`, retaining existing module context.
pub(super) fn wrap_module_error(action: &str, module: &Version, error: TidyError) -> TidyError {
    match error {
        TidyError::RegistryModule(_) => error,
        TidyError::NoLanguageVersion(_) => {
            TidyError::NoLanguageVersion(format!("{action} {module}: {error}"))
        }
        error => TidyError::Other(format!("{action} {module}: {error}")),
    }
}
