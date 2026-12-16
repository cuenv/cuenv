//! Publish a checked CUE module archive as an OCI image manifest.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fs;
use std::io::{self, Cursor, Read};
use std::path::Path;

use chrono::{DateTime, Datelike, FixedOffset, SecondsFormat};
use rscue_core::encoding::{JsonEscaping, write_json_escaped};
use rscue_core::{decode_source, rawarg};
use serde::Serialize;
use serde_json::ser::PrettyFormatter;
use sha2::{Digest, Sha256};
use zip::ZipArchive;
use zip::result::ZipError;

use crate::cache::{CollisionChecker, IsDir, open_zip};
use crate::modfile::{CueModFileParser, MODULE_FILE, ModFileParser, tidy_module_path};
use crate::modload::format_path_error;
use crate::modload_error::registry_message;
use crate::module::{Version, go_quote, split_package_version};
use crate::modzip::{MAX_ZIP_FILE, check_special_size, check_zip_path};
use crate::registry::{
    CUE_MODULE_ARTIFACT_TYPE, CUE_MODULE_FILE_MEDIA_TYPE, IMAGE_MANIFEST_MEDIA_TYPE, OciDescriptor,
    OciPushClient, OciRegistryClient, RegistryLocation, ZIP_MEDIA_TYPE, check_module_location,
    sha256_digest,
};
use crate::semver;

/// A zip central-directory entry's name and external attributes.
type ZipEntry<'a> = (&'a [u8], u32);

type ModuleZip<'a> = ZipArchive<Cursor<&'a [u8]>>;

/// The result of publishing a module to its resolved OCI location.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishedModule {
    /// The location.
    pub location: RegistryLocation,
    /// The manifest digest.
    pub manifest_digest: String,
}

impl PublishedModule {
    /// The OCI reference with both the tag and manifest digest.
    #[must_use]
    pub fn reference(&self) -> String {
        format!("{}@{}", self.short_reference(), self.manifest_digest)
    }

    /// The OCI reference without the manifest digest.
    #[must_use]
    pub fn short_reference(&self) -> String {
        self.location.reference(Some(&self.location.tag))
    }
}

/// Selects how a validated module archive will be published.
#[derive(Clone, Copy, Debug)]
pub enum PublishMode<'a> {
    /// Upload the module to the registry.
    Push,
    /// Prepare the manifest and reference without accessing the registry.
    DryRun,
    /// Include ZIP entries for JSON output and optionally write an OCI image layout.
    Json {
        /// The out dir.
        out_dir: Option<&'a Path>,
    },
    /// Write an OCI image layout without accessing the registry.
    Layout(&'a Path),
}

/// The result of publishing a module in the selected mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PublishOutcome {
    /// The published variant.
    Published(PublishedModule),
    /// The json variant.
    Json {
        /// The published.
        published: PublishedModule,
        /// Archive entries in ZIP order.
        files: Vec<String>,
    },
}

/// Optional VCS annotations for the OCI manifest.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Metadata {
    /// The vcs type.
    pub vcs_type: String,
    /// The vcs commit.
    pub vcs_commit: String,
    /// The vcs commit time.
    pub vcs_commit_time: Option<DateTime<FixedOffset>>,
}

impl Metadata {
    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn annotations(&self) -> Result<BTreeMap<&'static str, String>, String> {
        // API callers can supply Go's zero time explicitly as Some(year 1, January 1, midnight UTC).
        let time = self.vcs_commit_time.filter(|time| {
            time.to_utc().naive_utc()
                != chrono::NaiveDate::from_ymd_opt(1, 1, 1)
                    .expect("valid date")
                    .and_hms_opt(0, 0, 0)
                    .expect("valid time")
        });
        let Some(time) = time else {
            return Err("no commit time in metadata".to_owned());
        };
        if !(0..=9999).contains(&time.year()) {
            return Err("json: error calling MarshalJSON for type time.Time: Time.MarshalJSON: year outside of range [0,9999]".to_owned());
        }
        for (field, value) in [
            ("org.cuelang.vcs-commit", self.vcs_commit.as_str()),
            ("org.cuelang.vcs-type", self.vcs_type.as_str()),
        ] {
            if value.is_empty() {
                return Err(format!(
                    "empty metadata value for field {}",
                    go_quote(field, '"')
                ));
            }
        }
        // Go uses RFC3339Nano, which omits all trailing fractional zeros.
        let mut timestamp = time.to_rfc3339_opts(SecondsFormat::Nanos, true);
        let dot = timestamp
            .find('.')
            .expect("nanosecond format has a decimal point");
        let end = dot + 10;
        let kept = timestamp[dot + 1..end].trim_end_matches('0').len();
        let remove_from = if kept == 0 { dot } else { dot + 1 + kept };
        timestamp.replace_range(remove_from..end, "");
        Ok(BTreeMap::from([
            ("org.cuelang.vcs-commit", self.vcs_commit.clone()),
            ("org.cuelang.vcs-commit-time", timestamp),
            ("org.cuelang.vcs-type", self.vcs_type.clone()),
        ]))
    }
}

/// An error encountered while validating or publishing a CUE module.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct PublishError(String);

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    schema_version: u32,
    media_type: &'static str,
    config: OciDescriptor,
    layers: [OciDescriptor; 2],
    #[serde(skip_serializing_if = "Option::is_none")]
    annotations: Option<BTreeMap<&'static str, String>>,
}

type PublishResult<T> = Result<T, PublishError>;

/// Arguments for [`put_module`].
pub struct PutModuleArgs<'a0, 'a1, 'a2, 'a3, Impl0: OciPushClient + ?Sized> {
    /// The `client` argument.
    pub client: &'a0 Impl0,
    /// The `module` argument.
    pub module: &'a1 Version,
    /// The `zip_bytes` argument.
    pub zip_bytes: &'a2 [u8],
    /// The `metadata` argument.
    pub metadata: Option<&'a3 Metadata>,
}

/// Validates a CUE module ZIP and uploads its layers and manifest.
///
/// # Errors
///
/// Returns an error if put module fails.
pub fn put_module(
    PutModuleArgs {
        client,
        module,
        zip_bytes,
        metadata,
    }: PutModuleArgs<'_, '_, '_, '_, impl OciPushClient + ?Sized>,
) -> PublishResult<PublishedModule> {
    publish(PublishArgs {
        client,
        module,
        zip_bytes,
        metadata,
        mode: PublishMode::Push,
    })
    .map(|(published, _)| published)
}

/// Arguments for [`put_module_with_options`].
pub struct PutModuleWithOptionsArgs<'a0, 'a1, 'a2, 'a3, 'a4, Impl0: OciPushClient + ?Sized> {
    /// The `client` argument.
    pub client: &'a0 Impl0,
    /// The `module` argument.
    pub module: &'a1 Version,
    /// The `zip_bytes` argument.
    pub zip_bytes: &'a2 [u8],
    /// The `metadata` argument.
    pub metadata: Option<&'a3 Metadata>,
    /// The `mode` argument.
    pub mode: PublishMode<'a4>,
}

/// Validates and publishes a module in the selected mode.
///
/// # Errors
///
/// Returns an error if put module with options fails.
pub fn put_module_with_options(
    PutModuleWithOptionsArgs {
        client,
        module,
        zip_bytes,
        metadata,
        mode,
    }: PutModuleWithOptionsArgs<'_, '_, '_, '_, '_, impl OciPushClient + ?Sized>,
) -> PublishResult<PublishOutcome> {
    let (published, files) = publish(PublishArgs {
        client,
        module,
        zip_bytes,
        metadata,
        mode,
    })?;
    Ok(match mode {
        PublishMode::Json { .. } => PublishOutcome::Json { published, files },
        _ => PublishOutcome::Published(published),
    })
}

struct PublishArgs<'a0, 'a1, 'a2, 'a3, 'a4, Impl0: OciPushClient + ?Sized> {
    client: &'a0 Impl0,
    module: &'a1 Version,
    zip_bytes: &'a2 [u8],
    metadata: Option<&'a3 Metadata>,
    mode: PublishMode<'a4>,
}

fn publish(
    PublishArgs {
        client,
        module,
        zip_bytes,
        metadata,
        mode,
    }: PublishArgs<'_, '_, '_, '_, '_, impl OciPushClient + ?Sized>,
) -> PublishResult<(PublishedModule, Vec<String>)> {
    let context = format!("cannot put module {}", go_quote(&module.to_string(), '"'));
    let mut checked = check_module(
        module,
        zip_bytes,
        if matches!(mode, PublishMode::Json { .. }) {
            RecordFiles::Yes
        } else {
            RecordFiles::No
        },
    )
    .map_err(|message| PublishError(format!("{context}: {message}")))?;
    let location = resolve_location(client, module)
        .map_err(|message| PublishError(format!("{context}: {message}")))?;
    let context = if location.host.is_empty() {
        context
    } else {
        format!("{context} to registry {}", go_quote(&location.host, '"'))
    };
    let error = |message| PublishError(format!("{context}: {message}"));
    let annotations = metadata
        .map(Metadata::annotations)
        .transpose()
        .map_err(|message| error(format!("invalid metadata: {message}")))?;
    let destination = match mode {
        PublishMode::Push => Destination::Push(client, &location),
        PublishMode::Layout(dir) | PublishMode::Json { out_dir: Some(dir) } => {
            let layout = Layout(dir);
            layout.init().map_err(&error)?;
            Destination::Layout(layout)
        }
        PublishMode::DryRun | PublishMode::Json { out_dir: None } => Destination::DryRun,
    };
    let manifest = write_layers(WriteLayersArgs {
        destination: &destination,
        module,
        zip_bytes,
        checked: &mut checked,
        annotations,
    })
    .map_err(&error)?;
    let (descriptor, bytes) = encode_manifest(&manifest).map_err(error)?;
    let tag_error = |message| error(format!("cannot tag {module}: {message}"));
    match destination {
        Destination::Push(client, location) => client
            .push_manifest(location, &bytes)
            .map_err(|cause| tag_error(registry_message(&cause)))?,
        Destination::Layout(layout) => {
            layout.write_blob(&descriptor, &bytes).map_err(tag_error)?;
            layout.write_index(&location.tag, &descriptor)?;
        }
        Destination::DryRun => {}
    }
    Ok((
        PublishedModule {
            location,
            manifest_digest: descriptor.digest,
        },
        checked.files,
    ))
}

fn resolve_location(
    client: &(impl OciPushClient + ?Sized),
    module: &Version,
) -> Result<RegistryLocation, String> {
    let location = client
        .resolve_publish_location(module.base_path(), module.version())
        .map_err(|error| registry_message(&error))?;
    check_module_location(&location, module)?;
    Ok(location)
}

enum Destination<'a, C: ?Sized> {
    Push(&'a C, &'a RegistryLocation),
    DryRun,
    Layout(Layout<'a>),
}

impl<C: OciPushClient + ?Sized> Destination<'_, C> {
    fn write_blob(&self, descriptor: &OciDescriptor, bytes: &[u8]) -> Result<(), String> {
        match self {
            Self::Push(client, location) => {
                if client
                    .blob_exists(location, &descriptor.digest)
                    .unwrap_or(false)
                {
                    return Ok(());
                }
                let result = if descriptor.media_type == ZIP_MEDIA_TYPE {
                    client.push_module_zip(location, descriptor, bytes)
                } else {
                    client.push_blob(location, descriptor, bytes)
                };
                result.map_err(|error| registry_message(&error))
            }
            Self::Layout(layout) => layout.write_blob(descriptor, bytes),
            Self::DryRun => Ok(()),
        }
    }
}

struct WriteLayersArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, Impl0: OciPushClient + ?Sized> {
    destination: &'a0 Destination<'a1, Impl0>,
    module: &'a2 Version,
    zip_bytes: &'a3 [u8],
    checked: &'a4 mut CheckedZip<'a5>,
    annotations: Option<BTreeMap<&'static str, String>>,
}

fn write_layers(
    WriteLayersArgs {
        destination,
        module,
        zip_bytes,
        checked,
        annotations,
    }: WriteLayersArgs<'_, '_, '_, '_, '_, '_, impl OciPushClient + ?Sized>,
) -> Result<Manifest, String> {
    let config = descriptor(CUE_MODULE_ARTIFACT_TYPE, b"{}");
    let zip = descriptor(ZIP_MEDIA_TYPE, zip_bytes);
    let module_file = descriptor(CUE_MODULE_FILE_MEDIA_TYPE, &checked.module_file);
    destination.write_blob(&config, b"{}")?;
    let tagged = match destination {
        Destination::Push(client, _) => same_tagged_zip(SameTaggedZipArgs {
            client: *client,
            module,
            archive: &mut checked.archive,
            zip: &zip,
            module_file: &module_file,
        }),
        _ => None,
    };
    let zip = if let Some(tagged) = tagged {
        OciDescriptor {
            digest: tagged.digest,
            size: tagged.size,
            ..zip
        }
    } else {
        destination
            .write_blob(&zip, zip_bytes)
            .map_err(|message| format!("cannot push module contents: {message}"))?;
        zip
    };
    destination
        .write_blob(&module_file, &checked.module_file)
        .map_err(|message| format!("cannot push cue.mod/module.cue contents: {message}"))?;

    Ok(Manifest {
        schema_version: 2,
        media_type: IMAGE_MANIFEST_MEDIA_TYPE,
        config,
        layers: [zip, module_file],
        annotations,
    })
}

fn encode_manifest(manifest: &Manifest) -> Result<(OciDescriptor, Vec<u8>), String> {
    let json = serde_json::to_string(manifest)
        .map_err(|error| format!("cannot marshal manifest: {error}"))?;
    let mut bytes = Vec::with_capacity(json.len());
    // Serde already escaped the JSON strings. Add the HTML escapes used by Go's encoder.
    let Ok(()) = write_json_escaped::<Infallible>(&json, JsonEscaping::HtmlOnly, |fragment| {
        bytes.extend_from_slice(fragment.as_bytes());
        Ok(())
    });
    Ok((descriptor(IMAGE_MANIFEST_MEDIA_TYPE, &bytes), bytes))
}

struct CheckedZip<'a> {
    archive: ModuleZip<'a>,
    module_file: Vec<u8>,
    files: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecordFiles {
    Yes,
    No,
}

fn check_module<'a>(
    module: &Version,
    bytes: &'a [u8],
    record_files: RecordFiles,
) -> Result<CheckedZip<'a>, String> {
    let record_files = matches!(record_files, RecordFiles::Yes);
    let (mut archive, files) = check_zip(
        bytes,
        if record_files {
            RecordFiles::Yes
        } else {
            RecordFiles::No
        },
    )
    .map_err(|message| format!("module zip file check failed: {message}"))?;
    let mut module_file = Vec::new();
    archive
        .by_name(MODULE_FILE)
        .map_err(zip_error)?
        .read_to_end(&mut module_file)
        .map_err(|error| {
            if error.kind() == io::ErrorKind::InvalidData && error.to_string() == "Invalid checksum"
            {
                "zip: checksum error".to_owned()
            } else {
                error.to_string()
            }
        })?;
    let source = decode_source(&module_file);
    let parsed = CueModFileParser
        .parse_strict(Path::new(MODULE_FILE), &source)
        .map_err(|error| error.to_string())?;
    let qualified = tidy_module_path(&parsed);
    if qualified != module.path() {
        return Err(format!(
            "module path {} found in {MODULE_FILE} does not match module path being published {}",
            go_quote(&qualified, '"'),
            go_quote(module.path(), '"')
        ));
    }
    let (_, major, _) = split_package_version(&qualified);
    if major != semver::major(module.version()) {
        return Err(format!(
            "major version {} found in {MODULE_FILE} does not match version being published {}",
            go_quote(major, '"'),
            go_quote(module.version(), '"')
        ));
    }
    Ok(CheckedZip {
        archive,
        module_file,
        files,
    })
}

fn check_zip(
    bytes: &[u8],
    record_files: RecordFiles,
) -> Result<(ModuleZip<'_>, Vec<String>), String> {
    let record_files = matches!(record_files, RecordFiles::Yes);
    if bytes.len() as u64 > MAX_ZIP_FILE {
        return Err(format!(
            "module zip file is too large ({} bytes; limit is {MAX_ZIP_FILE} bytes)",
            bytes.len()
        ));
    }
    let mut archive = open_zip(bytes).map_err(zip_error)?;
    let directory = bytes
        .get(usize::try_from(archive.central_directory_start()).unwrap_or(usize::MAX)..)
        .ok_or_else(invalid_zip)?;
    let files = check_zip_entries(
        &mut archive,
        directory,
        if record_files {
            RecordFiles::Yes
        } else {
            RecordFiles::No
        },
    )?;
    Ok((archive, files))
}

fn check_zip_entries(
    archive: &mut ModuleZip<'_>,
    mut directory: &[u8],
    record_files: RecordFiles,
) -> Result<Vec<String>, String> {
    let record_files = matches!(record_files, RecordFiles::Yes);
    // ZipArchive indexes by name, which collapses repeated entries. Visit the
    // original central directory names in order for Go's validation and file list.
    let mut files = Vec::new();
    let mut collisions = CollisionChecker::default();
    let mut invalid = Vec::new();
    let mut total = 0_u64;
    let mut module_file = false;
    while let Some((raw_name, size)) = read_zip_entry(&mut directory)? {
        let Ok(raw_name) = std::str::from_utf8(raw_name) else {
            let name = String::from_utf8_lossy(raw_name);
            invalid.push(format!(
                "{name}: malformed file path {}: invalid UTF-8",
                go_quote(&name, '"')
            ));
            continue;
        };
        if record_files {
            files.push(raw_name.to_owned());
        }
        let name = raw_name.strip_suffix('/').unwrap_or(raw_name);
        let is_dir = name != raw_name;
        if let Err(message) = check_zip_path(
            name,
            if is_dir { IsDir::Yes } else { IsDir::No },
            &mut collisions,
        ) {
            invalid.push(format!("{raw_name}: {message}"));
            continue;
        }
        module_file |= name == MODULE_FILE;
        if !is_dir {
            let size = if size == u32::MAX {
                let index = archive.index_for_name(raw_name).ok_or_else(invalid_zip)?;
                archive.by_index_raw(index).map_err(zip_error)?.size()
            } else {
                u64::from(size)
            };
            total = total.saturating_add(size);
            if let Err(message) = check_special_size(name, size) {
                invalid.push(format!("{raw_name}: {message}"));
            }
        }
    }
    if total > MAX_ZIP_FILE {
        return Err(format!(
            "total uncompressed size of module contents too large (max size is {MAX_ZIP_FILE} bytes)"
        ));
    }
    if !invalid.is_empty() {
        return Err(invalid.join("\n"));
    }
    if !module_file {
        return Err("no cue.mod/module.cue file found".to_owned());
    }
    Ok(files)
}

/// Length of a fixed central-directory file header.
const HEADER_LEN: usize = 46;

#[expect(
    clippy::expect_used,
    reason = "invariant checked by the surrounding code; the message names it"
)]
fn read_zip_entry<'a>(directory: &mut &'a [u8]) -> Result<Option<ZipEntry<'a>>, String> {
    if !directory.starts_with(b"PK\x01\x02") {
        return Ok(None);
    }
    let header = directory.get(..HEADER_LEN).ok_or_else(invalid_zip)?;
    let field_len = |index| u16::from_le_bytes([header[index], header[index + 1]]) as usize;
    let name_end = HEADER_LEN + field_len(28);
    let name = directory
        .get(HEADER_LEN..name_end)
        .ok_or_else(invalid_zip)?;
    *directory = directory
        .get(name_end + field_len(30) + field_len(32)..)
        .ok_or_else(invalid_zip)?;
    let size = u32::from_le_bytes(header[24..28].try_into().expect("fixed ZIP header"));
    Ok(Some((name, size)))
}

fn invalid_zip() -> String {
    "zip: not a valid zip file".to_owned()
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn zip_error(error: ZipError) -> String {
    match error {
        ZipError::InvalidArchive(_) | ZipError::FileNotFound => invalid_zip(),
        ZipError::UnsupportedArchive(_) => "zip: unsupported compression algorithm".to_owned(),
        _ => error.to_string(),
    }
}

struct SameTaggedZipArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, Impl0: OciRegistryClient + ?Sized> {
    client: &'a0 Impl0,
    module: &'a1 Version,
    archive: &'a2 mut ModuleZip<'a3>,
    zip: &'a4 OciDescriptor,
    module_file: &'a5 OciDescriptor,
}

fn same_tagged_zip(
    SameTaggedZipArgs {
        client,
        module,
        archive,
        zip,
        module_file,
    }: SameTaggedZipArgs<'_, '_, '_, '_, '_, '_, impl OciRegistryClient + ?Sized>,
) -> Option<OciDescriptor> {
    let tagged = client
        .fetch_module_manifest(module.base_path(), module.version())
        .ok()?;
    let [tagged_zip, tagged_file] = tagged.layers.try_into().ok()?;
    if tagged.config.media_type != CUE_MODULE_ARTIFACT_TYPE
        || (tagged_file.media_type != CUE_MODULE_FILE_MEDIA_TYPE
            && tagged_file.artifact_type.as_deref() != Some(CUE_MODULE_FILE_MEDIA_TYPE))
    {
        return None;
    }
    if tagged_zip.digest == zip.digest {
        return Some(zip.clone());
    }
    if tagged_zip.size > MAX_ZIP_FILE || tagged_file.digest != module_file.digest {
        return None;
    }
    let bytes = client
        .download_blob(module.base_path(), module.version(), &tagged_zip.digest)
        .ok()?;
    let mut tagged_archive = open_zip(bytes.get(..usize::try_from(tagged_zip.size).ok()?)?).ok()?;
    (archive_hash(&mut tagged_archive)? == archive_hash(archive)?).then_some(tagged_zip)
}

/// Go's dirhash.Hash1 over the ZIP's names and decompressed file contents.
fn archive_hash(archive: &mut ModuleZip<'_>) -> Option<sha2::digest::Output<Sha256>> {
    let mut names = archive
        .file_names()
        .map(|name| name.map(std::borrow::Cow::into_owned))
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    names.sort_unstable();
    let mut hash = Sha256::new();
    let mut buffer = [0; 8192];
    for name in names {
        if name.contains('\n') || name.ends_with('/') {
            return None;
        }
        let mut file = archive.by_name(&name).ok()?;
        let mut file_hash = Sha256::new();
        loop {
            let n = file.read(&mut buffer).ok()?;
            if n == 0 {
                break;
            }
            file_hash.update(&buffer[..n]);
        }
        hash.update(hex::encode(file_hash.finalize()));
        hash.update(b"  ");
        hash.update(name.as_bytes());
        hash.update(b"\n");
    }
    Some(hash.finalize())
}

fn descriptor(media_type: &str, data: &[u8]) -> OciDescriptor {
    OciDescriptor {
        media_type: media_type.to_owned(),
        digest: sha256_digest(data),
        size: data.len() as u64,
        artifact_type: None,
    }
}

struct Layout<'a>(&'a Path);

impl Layout<'_> {
    fn init(&self) -> Result<(), String> {
        fs::create_dir(self.0).map_err(|error| {
            format_path_error("mkdir", &rawarg::decode(self.0.as_os_str()), &error)
        })?;
        self.write_file(
            "oci-layout",
            b"{\n    \"imageLayoutVersion\": \"1.0.0\"\n}\n",
        )
    }

    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn write_blob(&self, descriptor: &OciDescriptor, bytes: &[u8]) -> Result<(), String> {
        let (algorithm, hex) = descriptor
            .digest
            .split_once(':')
            .expect("calculated digest");
        let dir = self.0.join("blobs").join(algorithm);
        fs::create_dir_all(&dir).map_err(|error| {
            format_path_error("mkdir", &rawarg::decode(dir.as_os_str()), &error)
        })?;
        self.write_file(&format!("blobs/{algorithm}/{hex}"), bytes)
    }

    fn write_index(&self, tag: &str, descriptor: &OciDescriptor) -> PublishResult<()> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Index<'a> {
            schema_version: u32,
            media_type: &'static str,
            manifests: [NamedManifest<'a>; 1],
        }

        #[derive(Serialize)]
        struct NamedManifest<'a> {
            #[serde(flatten)]
            descriptor: &'a OciDescriptor,
            annotations: BTreeMap<&'static str, &'a str>,
        }

        let index = Index {
            schema_version: 2,
            media_type: "application/vnd.oci.image.index.v1+json",
            manifests: [NamedManifest {
                descriptor,
                annotations: BTreeMap::from([("org.opencontainers.image.ref.name", tag)]),
            }],
        };
        let mut bytes = Vec::new();
        let mut serializer =
            serde_json::Serializer::with_formatter(&mut bytes, PrettyFormatter::with_indent(b"\t"));
        index
            .serialize(&mut serializer)
            .map_err(|error| PublishError(error.to_string()))?;
        bytes.push(b'\n');
        self.write_file("index.json", &bytes).map_err(PublishError)
    }

    fn write_file(&self, name: &str, bytes: &[u8]) -> Result<(), String> {
        let path = self.0.join(name);
        fs::write(&path, bytes)
            .map_err(|error| format_path_error("open", &rawarg::decode(path.as_os_str()), &error))
    }
}
