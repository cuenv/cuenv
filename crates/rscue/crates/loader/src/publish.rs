//! Publish a checked CUE module archive as an OCI image manifest.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Cursor, Read};
use std::path::Path;

use chrono::{DateTime, Datelike, FixedOffset, SecondsFormat};
use serde::Serialize;
use serde_json::ser::PrettyFormatter;
use sha2::{Digest, Sha256};
use zip::{ZipArchive, result::ZipError};

use crate::cache::{CollisionChecker, is_clean_path, open_zip};
use crate::modfile::{
    CueModFileParser, LOCAL_MODULE_FILE, MODULE_FILE, ModFileParser, tidy_module_path,
};
use crate::modload::format_path_error;
use crate::modload_error::registry_message;
use crate::module::{Version, check_file_path, go_quote, split_package_version};
use crate::registry::{
    CUE_MODULE_ARTIFACT_TYPE, CUE_MODULE_FILE_MEDIA_TYPE, IMAGE_MANIFEST_MEDIA_TYPE, OciDescriptor,
    OciRegistryClient, RegistryLocation, ZIP_MEDIA_TYPE,
};
use crate::semver;

const MAX_ZIP_BYTES: u64 = 500 << 20;
const MAX_SPECIAL_FILE_BYTES: u64 = 16 << 20;
type ModuleZip<'a> = ZipArchive<Cursor<&'a [u8]>>;

/// The result of publishing a module to its resolved OCI location.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishedModule {
    pub location: RegistryLocation,
    pub manifest_digest: String,
    /// Archive entries in ZIP order, when requested.
    pub files: Option<Vec<String>>,
}

impl PublishedModule {
    /// The OCI reference with both the tag and manifest digest.
    pub fn reference(&self) -> String {
        format!("{}@{}", self.short_reference(), self.manifest_digest)
    }

    /// The OCI reference without the manifest digest.
    pub fn short_reference(&self) -> String {
        let loc = &self.location;
        if loc.host.is_empty() {
            format!("{}:{}", loc.repository, loc.tag)
        } else {
            format!("{}/{}:{}", loc.host, loc.repository, loc.tag)
        }
    }
}

/// Selects the publish destination and optional ZIP entry recording.
#[derive(Clone, Copy, Debug, Default)]
pub struct PublishOptions<'a> {
    /// Resolve the module and prepare its manifest without accessing the registry.
    pub dry_run: bool,
    /// Record archive entries for JSON output. Implies a dry run.
    pub record_files: bool,
    /// Write an OCI image layout at this path. Implies a dry run.
    pub out_dir: Option<&'a Path>,
}

/// Optional VCS annotations for the OCI manifest.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Metadata {
    pub vcs_type: String,
    pub vcs_commit: String,
    pub vcs_commit_time: Option<DateTime<FixedOffset>>,
}

impl Metadata {
    fn annotations(&self) -> Result<BTreeMap<&'static str, String>, String> {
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

/// Validates a CUE module ZIP and uploads its layers and manifest.
pub fn put_module(
    client: &(impl OciRegistryClient + ?Sized),
    module: &Version,
    zip_bytes: &[u8],
    metadata: Option<&Metadata>,
) -> PublishResult<PublishedModule> {
    put_module_with_options(
        client,
        module,
        zip_bytes,
        metadata,
        PublishOptions::default(),
    )
}

/// Validates and publishes a module using the supplied dry-run and layout options.
pub fn put_module_with_options(
    client: &(impl OciRegistryClient + ?Sized),
    module: &Version,
    zip_bytes: &[u8],
    metadata: Option<&Metadata>,
    options: PublishOptions<'_>,
) -> PublishResult<PublishedModule> {
    let context = format!("cannot put module {}", go_quote(&module.to_string(), '"'));
    let CheckedZip {
        mut archive,
        module_file,
        files,
    } = check_module(module, zip_bytes, options.record_files)
        .map_err(|message| PublishError(format!("{context}: {message}")))?;
    let location = client
        .resolve_publish_location(module.base_path(), module.version())
        .map_err(|error| PublishError(format!("{context}: {}", registry_message(&error))))?;
    if location.repository.is_empty() {
        return Err(PublishError(format!(
            "{context}: module {module} unexpectedly resolved to empty location"
        )));
    }
    if location.tag.is_empty() {
        return Err(PublishError(format!(
            "{context}: module {module} unexpectedly resolved to empty tag"
        )));
    }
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
    let config = descriptor(CUE_MODULE_ARTIFACT_TYPE, b"{}");
    let mut zip = descriptor(ZIP_MEDIA_TYPE, zip_bytes);
    let module_file_layer = descriptor(CUE_MODULE_FILE_MEDIA_TYPE, &module_file);

    let dry_run = options.dry_run || options.record_files || options.out_dir.is_some();
    let layout = options.out_dir.map(Layout);
    if let Some(layout) = &layout {
        layout.init().map_err(&error)?;
    }
    let put_blob = |descriptor, bytes: &[u8]| match &layout {
        Some(layout) => layout.write_blob(descriptor, bytes),
        None if dry_run => Ok(()),
        None => push_blob(client, &location, descriptor, bytes),
    };
    put_blob(&config, b"{}").map_err(&error)?;
    let tagged = if dry_run {
        None
    } else {
        same_tagged_zip(client, module, &mut archive, &zip, &module_file_layer)
    };
    if let Some(tagged) = tagged {
        zip.digest = tagged.digest;
        zip.size = tagged.size;
    } else {
        put_blob(&zip, zip_bytes)
            .map_err(|message| error(format!("cannot push module contents: {message}")))?;
    }
    put_blob(&module_file_layer, &module_file).map_err(|message| {
        error(format!(
            "cannot push cue.mod/module.cue contents: {message}"
        ))
    })?;

    let manifest = Manifest {
        schema_version: 2,
        media_type: IMAGE_MANIFEST_MEDIA_TYPE,
        config,
        layers: [zip, module_file_layer],
        annotations,
    };
    let data = serde_json::to_string(&manifest)
        .map_err(|cause| error(format!("cannot marshal manifest: {cause}")))?;
    let data = data
        .replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
        .into_bytes();
    let manifest_descriptor = descriptor(IMAGE_MANIFEST_MEDIA_TYPE, &data);
    let tag_error = |message| error(format!("cannot tag {module}: {message}"));
    if let Some(layout) = &layout {
        layout
            .write_blob(&manifest_descriptor, &data)
            .map_err(tag_error)?;
        layout.write_index(&location.tag, &manifest_descriptor)?;
    } else if !dry_run {
        client
            .push_manifest(&location, &data, IMAGE_MANIFEST_MEDIA_TYPE)
            .map_err(|cause| tag_error(registry_message(&cause)))?;
    }
    Ok(PublishedModule {
        location,
        manifest_digest: manifest_descriptor.digest,
        files,
    })
}

struct CheckedZip<'a> {
    archive: ModuleZip<'a>,
    module_file: Vec<u8>,
    files: Option<Vec<String>>,
}

fn check_module<'a>(
    module: &Version,
    bytes: &'a [u8],
    record_files: bool,
) -> Result<CheckedZip<'a>, String> {
    let (mut archive, files) = check_zip(bytes, record_files)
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
    let source = std::str::from_utf8(&module_file).map_err(|error| error.to_string())?;
    let parsed = CueModFileParser
        .parse_strict(Path::new(MODULE_FILE), source)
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
    record_files: bool,
) -> Result<(ModuleZip<'_>, Option<Vec<String>>), String> {
    if bytes.len() as u64 > MAX_ZIP_BYTES {
        return Err(format!(
            "module zip file is too large ({} bytes; limit is {MAX_ZIP_BYTES} bytes)",
            bytes.len()
        ));
    }
    let mut archive = open_zip(bytes).map_err(zip_error)?;
    // ZipArchive indexes by name, which collapses repeated entries. Visit the
    // original central directory names in order for Go's validation and file list.
    const HEADER_LEN: usize = 46;
    let invalid_zip = || "zip: not a valid zip file".to_owned();
    let mut directory = bytes
        .get(archive.central_directory_start() as usize..)
        .ok_or_else(invalid_zip)?;
    let mut files = record_files.then(Vec::new);
    let mut collisions = CollisionChecker::default();
    let mut invalid = Vec::new();
    let mut total = 0_u64;
    let mut module_file = false;
    while directory.starts_with(b"PK\x01\x02") {
        let header = directory.get(..HEADER_LEN).ok_or_else(invalid_zip)?;
        let field_len = |index| u16::from_le_bytes([header[index], header[index + 1]]) as usize;
        let name_end = HEADER_LEN + field_len(28);
        let raw_name = directory
            .get(HEADER_LEN..name_end)
            .ok_or_else(invalid_zip)?;
        directory = directory
            .get(name_end + field_len(30) + field_len(32)..)
            .ok_or_else(invalid_zip)?;
        let raw_name = match std::str::from_utf8(raw_name) {
            Ok(name) => name,
            Err(_) => {
                let name = String::from_utf8_lossy(raw_name);
                invalid.push(format!(
                    "{name}: malformed file path {}: invalid UTF-8",
                    go_quote(&name, '"')
                ));
                continue;
            }
        };
        if let Some(files) = &mut files {
            files.push(raw_name.to_owned());
        }
        let name = raw_name.strip_suffix('/').unwrap_or(raw_name);
        let is_dir = name != raw_name;
        if let Err(message) = check_zip_path(name, is_dir, &mut collisions) {
            invalid.push(format!("{raw_name}: {message}"));
            continue;
        }
        module_file |= name == MODULE_FILE;
        if !is_dir {
            let size = u32::from_le_bytes(header[24..28].try_into().expect("fixed ZIP header"));
            let size = if size == u32::MAX {
                let index = archive.index_for_name(raw_name).ok_or_else(invalid_zip)?;
                archive.by_index_raw(index).map_err(zip_error)?.size()
            } else {
                u64::from(size)
            };
            total = total.saturating_add(size);
            if matches!(name, MODULE_FILE | "LICENSE") && size > MAX_SPECIAL_FILE_BYTES {
                invalid.push(format!(
                    "{raw_name}: {name} file too large (max size is {MAX_SPECIAL_FILE_BYTES} bytes)"
                ));
            }
        }
    }
    if total > MAX_ZIP_BYTES {
        return Err(format!(
            "total uncompressed size of module contents too large (max size is {MAX_ZIP_BYTES} bytes)"
        ));
    }
    if !invalid.is_empty() {
        return Err(invalid.join("\n"));
    }
    if !module_file {
        return Err("no cue.mod/module.cue file found".to_owned());
    }
    Ok((archive, files))
}

fn check_zip_path(
    name: &str,
    is_dir: bool,
    collisions: &mut CollisionChecker,
) -> Result<(), String> {
    if !matches!(name, "." | "/") && !is_clean_path(name.strip_prefix('/').unwrap_or(name)) {
        return Err("file path is not clean".to_owned());
    }
    check_file_path(name).map_err(|error| error.to_string())?;
    if name == LOCAL_MODULE_FILE {
        return Err("cue.mod/local-module.cue holds development-time configuration and is never part of a published module".to_owned());
    }
    collisions.check(name, is_dir)?;
    let mut end = name.len();
    for part in name.rsplit('/') {
        let start = end - part.len();
        if part.eq_ignore_ascii_case("cue.mod") {
            if start != 0 {
                return Err("cue.mod not in module root directory".to_owned());
            }
            if end == name.len() {
                return Err("cue.mod is not a directory".to_owned());
            }
            if part != "cue.mod" {
                return Err("cue.mod directories must have lowercase names".to_owned());
            }
            if name.eq_ignore_ascii_case(MODULE_FILE) && name != MODULE_FILE {
                return Err("cue.mod/module.cue files must have lowercase names".to_owned());
            }
        }
        end = start.saturating_sub(1);
    }
    Ok(())
}

fn zip_error(error: ZipError) -> String {
    match error {
        ZipError::InvalidArchive(_) | ZipError::FileNotFound => {
            "zip: not a valid zip file".to_owned()
        }
        ZipError::UnsupportedArchive(_) => "zip: unsupported compression algorithm".to_owned(),
        _ => error.to_string(),
    }
}

fn same_tagged_zip(
    client: &(impl OciRegistryClient + ?Sized),
    module: &Version,
    archive: &mut ModuleZip<'_>,
    zip: &OciDescriptor,
    module_file: &OciDescriptor,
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
    if tagged_zip.size > MAX_ZIP_BYTES || tagged_file.digest != module_file.digest {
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
    let mut names: Vec<_> = archive.file_names().map(str::to_owned).collect();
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

fn push_blob(
    client: &(impl OciRegistryClient + ?Sized),
    location: &RegistryLocation,
    descriptor: &OciDescriptor,
    content: &[u8],
) -> Result<(), String> {
    if client
        .blob_exists(location, &descriptor.digest)
        .unwrap_or(false)
    {
        return Ok(());
    }
    client
        .push_blob(location, descriptor, content)
        .map_err(|error| registry_message(&error))
}

fn descriptor(media_type: &str, data: &[u8]) -> OciDescriptor {
    OciDescriptor {
        media_type: media_type.to_owned(),
        digest: digest(data),
        size: data.len() as u64,
        artifact_type: None,
    }
}

fn digest(data: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(data)))
}

struct Layout<'a>(&'a Path);

impl Layout<'_> {
    fn init(&self) -> Result<(), String> {
        fs::create_dir(self.0)
            .map_err(|error| format_path_error("mkdir", &self.0.to_string_lossy(), &error))?;
        self.write_file(
            "oci-layout",
            b"{\n    \"imageLayoutVersion\": \"1.0.0\"\n}\n",
        )
    }

    fn write_blob(&self, descriptor: &OciDescriptor, bytes: &[u8]) -> Result<(), String> {
        let (algorithm, hex) = descriptor
            .digest
            .split_once(':')
            .expect("calculated digest");
        let dir = self.0.join("blobs").join(algorithm);
        fs::create_dir_all(&dir)
            .map_err(|error| format_path_error("mkdir", &dir.to_string_lossy(), &error))?;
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
            .map_err(|error| format_path_error("open", &path.to_string_lossy(), &error))
    }
}
