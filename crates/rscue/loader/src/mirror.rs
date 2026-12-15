//! Copy CUE module artifacts between OCI registries without repackaging.

use std::collections::HashSet;
use std::path::Path;

use rscue_core::decode_source;

use crate::mod_registry::{registry_error, validate_module_manifest, wrap_module_error};
use crate::modload::{TidyError, dep_versions};
use crate::modload_error::registry_message;
use crate::module::Version;
use crate::registry::{
    DIGEST_MISMATCH, IMAGE_MANIFEST_MEDIA_TYPE, INVALID_REFERENCE, check_module_location,
    decode_manifest, is_valid_digest, sha256_digest, verify_digest,
};
use crate::{
    CueModFileParser, ManifestFetchError, ModFileParser, OciDescriptor, OciMirrorDestination,
    OciMirrorSource, OciModuleManifest, RawManifest, RegistryLocation,
};

/// Controls a module mirror operation.
#[derive(Clone, Copy, Debug)]
pub struct MirrorOptions {
    /// The follow dependencies.
    pub follow_dependencies: bool,
    /// The dry run.
    pub dry_run: bool,
}

/// Copies one module version and its referrers without parsing its module file.
///
/// # Errors
///
/// Returns an error if mirror version fails.
pub fn mirror_version(
    source: &impl OciMirrorSource,
    destination: &impl OciMirrorDestination,
    version: &Version,
) -> Result<(), TidyError> {
    let module = fetch_module(source, version)?;
    Mirror {
        source,
        destination,
        dry_run: false,
        report: |_: &str| Ok(()),
    }
    .copy_module(&module)
}

/// Arguments for [`mirror`].
pub struct MirrorArgs<
    'a0,
    'a1,
    'a2,
    Impl0: OciMirrorSource,
    Impl1: OciMirrorDestination,
    Impl2: FnMut(&str) -> Result<(), TidyError>,
> {
    /// The `source` argument.
    pub source: &'a0 Impl0,
    /// The `destination` argument.
    pub destination: &'a1 Impl1,
    /// The `versions` argument.
    pub versions: &'a2 [Version],
    /// The `options` argument.
    pub options: MirrorOptions,
    /// The `report` argument.
    pub report: Impl2,
}

/// Mirrors the requested module versions, reporting each copy and any simulated writes.
///
/// # Errors
///
/// Returns an error if mirror fails.
pub fn mirror(
    MirrorArgs {
        source,
        destination,
        versions,
        options,
        report,
    }: MirrorArgs<
        '_,
        '_,
        '_,
        impl OciMirrorSource,
        impl OciMirrorDestination,
        impl FnMut(&str) -> Result<(), TidyError>,
    >,
) -> Result<(), TidyError> {
    let mut mirror = Mirror {
        source,
        destination,
        dry_run: options.dry_run,
        report,
    };
    let mut visited = HashSet::new();
    for version in versions {
        mirror.fetch_and_copy(
            version,
            if options.follow_dependencies {
                FollowDependencies::Yes
            } else {
                FollowDependencies::No
            },
            &mut visited,
        )?;
    }
    Ok(())
}

struct FetchedModule<'a> {
    version: &'a Version,
    manifest: OciModuleManifest,
    raw: RawManifest,
}

struct CopyTarget<'a> {
    version: &'a Version,
    location: RegistryLocation,
}

struct Mirror<'a, R, P, F> {
    source: &'a R,
    destination: &'a P,
    dry_run: bool,
    report: F,
}

struct MirrorWriteManifestArgs<'a0, 'a1, 'a2, 'a3> {
    location: &'a0 RegistryLocation,
    tag: Option<&'a1 str>,
    digest: &'a2 str,
    raw: &'a3 RawManifest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FollowDependencies {
    Yes,
    No,
}

impl<R: OciMirrorSource, P: OciMirrorDestination, F: FnMut(&str) -> Result<(), TidyError>>
    Mirror<'_, R, P, F>
{
    fn fetch_and_copy(
        &mut self,
        version: &Version,
        follow_dependencies: FollowDependencies,
        visited: &mut HashSet<Version>,
    ) -> Result<(), TidyError> {
        let follow_dependencies = matches!(follow_dependencies, FollowDependencies::Yes);
        visited.insert(version.clone());
        let fetch_error = |error| wrap_module_error("cannot fetch", version, error);
        let module = fetch_module(self.source, version).map_err(fetch_error)?;
        // Go's CLI parses the module file even when dependency traversal is disabled.
        let module_file = self
            .source
            .download_blob(
                version.base_path(),
                version.version(),
                &module.manifest.layers[1].digest,
            )
            .map_err(|error| fetch_error(registry_message(&error).into()))?;
        let source = decode_source(&module_file);
        let path = format!("{version}/cue.mod/module.cue");
        let file = CueModFileParser.parse_strict(Path::new(&path), &source)?;
        if follow_dependencies {
            for dep in dep_versions(&file)? {
                if !visited.contains(&dep) {
                    self.fetch_and_copy(
                        &dep,
                        if follow_dependencies {
                            FollowDependencies::Yes
                        } else {
                            FollowDependencies::No
                        },
                        visited,
                    )?;
                }
            }
        }
        (self.report)(&format!("mirroring {version}\n"))?;
        self.copy_module(&module)
            .map_err(|error| format!("cannot mirror {version}: {error}").into())
    }

    fn copy_module(&mut self, module: &FetchedModule<'_>) -> Result<(), TidyError> {
        let version = module.version;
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
        let target = CopyTarget { version, location };
        first_error(
            manifest_blobs(&module.manifest)
                .chain(&module.manifest.subject)
                .map(|descriptor| self.copy_blob(&target, descriptor)),
        )?;
        let digest = sha256_digest(&module.raw.bytes);
        if !self
            .destination
            .tag_matches(&target.location, &digest)
            .unwrap_or(false)
        {
            self.write_manifest(MirrorWriteManifestArgs {
                location: &target.location,
                tag: Some(&target.location.tag),
                digest: &digest,
                raw: &module.raw,
            })
            .map_err(|error| format!("cannot tag {version}: {error}"))?;
        }

        let referrers = self
            .source
            .list_referrers(version, &digest)
            .map_err(|error| format!("failed to get referrers: {}", registry_message(&error)))?;
        first_error(
            referrers
                .iter()
                .map(|descriptor| self.copy_referrer(&target, &descriptor.digest)),
        )?;
        if !self.dry_run && !referrers.is_empty() {
            // Repair a missing index even when all referenced manifests already exist.
            self.destination
                .index_referrers(&target.location, &digest, &referrers)
                .map_err(|error| {
                    format!("failed to index referrers: {}", registry_message(&error))
                })?;
        }
        Ok(())
    }

    fn copy_referrer(&mut self, target: &CopyTarget<'_>, digest: &str) -> Result<(), TidyError> {
        // A descriptor cannot name a mutable tag in the destination repository.
        if !is_valid_digest(digest) {
            return Err(
                format!("failed to get referrer manifest {digest}: {INVALID_REFERENCE}").into(),
            );
        }
        if self
            .destination
            .manifest_exists(&target.location, digest)
            .unwrap_or(false)
        {
            return Ok(());
        }
        let raw = self
            .source
            .fetch_manifest_bytes(target.version, Some(digest))
            .map_err(|error| match error {
                ManifestFetchError::Request(error) => format!(
                    "failed to get referrer manifest {digest}: {}",
                    registry_message(&error)
                ),
                ManifestFetchError::Read(message) => {
                    format!("failed to read referrer manifest {digest}: {message}")
                }
            })?;
        let manifest = decode_manifest(&raw)
            .map_err(|error| format!("failed to parse referrer manifest {digest}: {error}"))?;
        first_error(manifest_blobs(&manifest).map(|blob| self.copy_blob(target, blob)))
            .map_err(|error| format!("failed to mirror blobs for referrer {digest}: {error}"))?;
        self.write_manifest(MirrorWriteManifestArgs {
            location: &target.location,
            tag: None,
            digest,
            raw: &raw,
        })
        .map_err(|error| format!("failed to push referrer manifest {digest}: {error}").into())
    }

    fn copy_blob(
        &mut self,
        target: &CopyTarget<'_>,
        descriptor: &OciDescriptor,
    ) -> Result<(), TidyError> {
        let CopyTarget { version, location } = target;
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
            .fetch_blob(version, digest)
            .map_err(|error| registry_message(&error))?;
        verify_digest(digest, &data, &location.host).map_err(|error| {
            if self.dry_run {
                // Go's dry run reads the verified source stream before printing.
                format!("cannot read blob data: {DIGEST_MISMATCH}")
            } else {
                registry_message(&error)
            }
        })?;
        self.write_or_report(
            || {
                format!(
                    "push {}@{digest} [{} bytes]\n",
                    location.reference(None),
                    descriptor.size,
                )
            },
            |destination| destination.push_blob(location, descriptor, &data),
        )
    }

    fn write_manifest(
        &mut self,
        MirrorWriteManifestArgs {
            location,
            tag,
            digest,
            raw,
        }: MirrorWriteManifestArgs<'_, '_, '_, '_>,
    ) -> Result<(), TidyError> {
        self.write_or_report(
            || format!("tag {}@{digest}\n", location.reference(tag)),
            |destination| {
                let mut location = location.clone();
                tag.unwrap_or(digest).clone_into(&mut location.tag);
                destination.push_manifest_with_media_type(&location, &raw.bytes, &raw.media_type)
            },
        )
    }

    fn write_or_report(
        &mut self,
        description: impl FnOnce() -> String,
        write: impl FnOnce(&P) -> Result<(), crate::LoaderError>,
    ) -> Result<(), TidyError> {
        if self.dry_run {
            (self.report)(&description())
        } else {
            write(self.destination).map_err(|error| registry_message(&error).into())
        }
    }
}

fn fetch_module<'a>(
    source: &impl OciMirrorSource,
    version: &'a Version,
) -> Result<FetchedModule<'a>, TidyError> {
    let mut raw = source
        .fetch_manifest_bytes(version, None)
        .map_err(|error| match error {
            ManifestFetchError::Request(error) => registry_error(&version.to_string(), error),
            ManifestFetchError::Read(message) => message.into(),
        })?;
    let manifest = decode_manifest(&raw).map_err(|error| format!("module {version}: {error}"))?;
    validate_module_manifest(version, &manifest, &raw.media_type)
        .map_err(|error| registry_message(&error))?;
    // Go tags the top-level module with the OCI image manifest media type.
    IMAGE_MANIFEST_MEDIA_TYPE.clone_into(&mut raw.media_type);
    Ok(FetchedModule {
        version,
        manifest,
        raw,
    })
}

/// Runs every copy and returns the first error, as Go's `errgroup.Group` does.
fn first_error(results: impl Iterator<Item = Result<(), TidyError>>) -> Result<(), TidyError> {
    results.fold(Ok(()), Result::and)
}

fn manifest_blobs(manifest: &OciModuleManifest) -> impl Iterator<Item = &OciDescriptor> {
    std::iter::once(&manifest.config).chain(&manifest.layers)
}
