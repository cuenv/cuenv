//! Copy CUE module artifacts between OCI registries without repackaging.

use std::collections::HashSet;
use std::path::Path;

use crate::mod_registry::{registry_error, validate_module_manifest, wrap_module_error};
use crate::modload::{TidyError, dep_versions};
use crate::modload_error::registry_message;
use crate::module::{Version, go_quote};
use crate::registry::{IMAGE_MANIFEST_MEDIA_TYPE, check_module_location, sha256_digest};
use crate::{
    CueModFileParser, ModFileParser, OciDescriptor, OciModuleManifest, OciPushClient,
    OciRegistryClient, RegistryLocation,
};

/// Controls a module mirror operation.
#[derive(Clone, Copy, Debug)]
pub struct MirrorOptions {
    pub follow_dependencies: bool,
    pub dry_run: bool,
}

impl Default for MirrorOptions {
    fn default() -> Self {
        Self {
            follow_dependencies: true,
            dry_run: false,
        }
    }
}

/// Mirrors the requested module versions, reporting each copy and any simulated writes.
pub fn mirror(
    source: &impl OciRegistryClient,
    destination: &impl OciPushClient,
    versions: &[Version],
    options: MirrorOptions,
    report: impl FnMut(&str) -> Result<(), TidyError>,
) -> Result<(), TidyError> {
    let mut mirror = Mirror {
        source,
        destination,
        options,
        report,
        visited: HashSet::new(),
    };
    for version in versions {
        mirror.visit(version)?;
    }
    Ok(())
}

struct Mirror<'a, R, P, F> {
    source: &'a R,
    destination: &'a P,
    options: MirrorOptions,
    report: F,
    visited: HashSet<Version>,
}

impl<R: OciRegistryClient, P: OciPushClient, F: FnMut(&str) -> Result<(), TidyError>>
    Mirror<'_, R, P, F>
{
    fn visit(&mut self, version: &Version) -> Result<(), TidyError> {
        self.visited.insert(version.clone());
        let (bytes, media_type) =
            self.source
                .fetch_manifest_bytes(version, None)
                .map_err(|error| {
                    wrap_module_error(
                        "cannot fetch",
                        version,
                        registry_error(&version.to_string(), error),
                    )
                })?;
        let manifest = parse_manifest(&bytes, &media_type)
            .map_err(|error| format!("cannot fetch {version}: module {version}: {error}"))?;
        validate_module_manifest(version, &manifest, &media_type)
            .map_err(|error| format!("cannot fetch {version}: {}", registry_message(&error)))?;
        // Go reads and parses the module file even when dependency traversal is disabled.
        let fetch_error = |error: crate::LoaderError| {
            wrap_module_error("cannot fetch", version, registry_message(&error).into())
        };
        let module_file = self
            .source
            .download_blob(
                version.base_path(),
                version.version(),
                &manifest.layers[1].digest,
            )
            .map_err(fetch_error)?;
        let module_file =
            std::str::from_utf8(&module_file).map_err(|source| TidyError::RegistryEncoding {
                module: version.clone(),
                source,
            })?;
        let path = format!("{version}/cue.mod/module.cue");
        let file = CueModFileParser.parse_strict(Path::new(&path), module_file)?;
        if self.options.follow_dependencies {
            for dep in dep_versions(&file)? {
                if !self.visited.contains(&dep) {
                    self.visit(&dep)?;
                }
            }
        }
        (self.report)(&format!("mirroring {version}\n"))?;
        self.copy_module(version, &manifest, &bytes)
            .map_err(|error| format!("cannot mirror {version}: {error}").into())
    }

    fn copy_module(
        &mut self,
        version: &Version,
        manifest: &OciModuleManifest,
        bytes: &[u8],
    ) -> Result<(), TidyError> {
        let location = self
            .destination
            .resolve_publish_location(version.base_path(), version.version())
            .map_err(|error| {
                format!(
                    "cannot resolve module in destination: {}",
                    registry_message(&error)
                )
            })?;
        check_module_location(&location, version)
            .map_err(|error| format!("cannot resolve module in destination: {error}"))?;
        for descriptor in manifest_blobs(manifest).chain(&manifest.subject) {
            self.copy_blob(version, &location, descriptor)?;
        }
        let digest = sha256_digest(bytes);
        if !self
            .destination
            .manifest_exists(&location, &digest)
            .unwrap_or(false)
        {
            self.write_manifest(
                &location,
                &location.tag,
                &digest,
                bytes,
                IMAGE_MANIFEST_MEDIA_TYPE,
            )
            .map_err(|error| format!("cannot tag {version}: {error}"))?;
        }

        let referrers = self
            .source
            .list_referrers(version, &digest)
            .map_err(|error| format!("failed to get referrers: {}", registry_message(&error)))?;
        for descriptor in referrers {
            self.copy_referrer(version, &location, &descriptor.digest)?;
        }
        Ok(())
    }

    fn copy_referrer(
        &mut self,
        version: &Version,
        location: &RegistryLocation,
        digest: &str,
    ) -> Result<(), TidyError> {
        if self
            .destination
            .manifest_exists(location, digest)
            .unwrap_or(false)
        {
            return Ok(());
        }
        let (bytes, media_type) = self
            .source
            .fetch_manifest_bytes(version, Some(digest))
            .map_err(|error| {
                format!(
                    "failed to get referrer manifest {digest}: {}",
                    registry_message(&error)
                )
            })?;
        let manifest = parse_manifest(&bytes, &media_type)
            .map_err(|error| format!("failed to parse referrer manifest {digest}: {error}"))?;
        for blob in manifest_blobs(&manifest) {
            self.copy_blob(version, location, blob).map_err(|error| {
                format!("failed to mirror blobs for referrer {digest}: {error}")
            })?;
        }
        self.write_manifest(location, "", &sha256_digest(&bytes), &bytes, &media_type)
            .map_err(|error| format!("failed to push referrer manifest {digest}: {error}").into())
    }

    fn copy_blob(
        &mut self,
        version: &Version,
        location: &RegistryLocation,
        descriptor: &OciDescriptor,
    ) -> Result<(), TidyError> {
        let digest = &descriptor.digest;
        if let Ok(Some(size)) = self.destination.blob_size(location, digest) {
            if size != descriptor.size {
                return Err(format!(
                    "destination size ({size}) does not agree with source size ({}) in blob {digest}",
                    descriptor.size,
                )
                .into());
            }
            return Ok(());
        }
        let data = self
            .source
            .download_blob(version.base_path(), version.version(), digest)
            .map_err(|error| registry_message(&error))?;
        if self.options.dry_run {
            (self.report)(&format!(
                "push {}/{}@{digest} [{} bytes]\n",
                location.host, location.repository, descriptor.size
            ))
        } else {
            self.destination
                .push_blob(location, descriptor, &data)
                .map_err(|error| registry_message(&error).into())
        }
    }

    fn write_manifest(
        &mut self,
        location: &RegistryLocation,
        tag: &str,
        digest: &str,
        bytes: &[u8],
        media_type: &str,
    ) -> Result<(), TidyError> {
        if self.options.dry_run {
            let tag = if tag.is_empty() {
                String::new()
            } else {
                format!(":{tag}")
            };
            (self.report)(&format!(
                "tag {}/{}{tag}@{digest}\n",
                location.host, location.repository
            ))
        } else {
            let mut location = location.clone();
            location.tag = if tag.is_empty() { digest } else { tag }.to_owned();
            self.destination
                .push_manifest_with_media_type(&location, bytes, media_type)
                .map_err(|error| registry_message(&error).into())
        }
    }
}

fn manifest_blobs(manifest: &OciModuleManifest) -> impl Iterator<Item = &OciDescriptor> {
    std::iter::once(&manifest.config).chain(&manifest.layers)
}

fn parse_manifest(bytes: &[u8], media_type: &str) -> Result<OciModuleManifest, String> {
    if !media_type.ends_with("+json") && !media_type.ends_with("/json") {
        return Err(format!(
            "expected JSON media type but {} does not look like JSON",
            go_quote(media_type, '"')
        ));
    }
    serde_json::from_slice(bytes)
        .map_err(|error| format!("cannot decode {media_type} content as manifest: {error}"))
}
