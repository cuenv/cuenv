use std::fs;
use std::path::Path;

use rscue_loader::cache::CueCacheLayout;
use rscue_loader::modload::{CacheRegistry, Registry};
use rscue_loader::module::{Version, new_version};
use rscue_loader::publish::put_module;
use rscue_loader::testing::MockRegistry;
use rscue_loader::{CueModFileParser, CueRegistryConfig, OciRegistryClient, UreqOciRegistryClient};

const ZIP: &[u8] = include_bytes!("fixtures/publish/module.zip");
const MODULE_FILE: &[u8] = include_bytes!("fixtures/publish/module.cue");
const MAIN_FILE: &[u8] = include_bytes!("fixtures/publish/main.cue");
const DIGEST: &str = "sha256:c36e12b06561218d652086e9ff48bf5770da2289d955d5fcc0c4169f44bda251";

fn version() -> Version {
    new_version("example.com/publish@v0", "v0.1.0").unwrap()
}

fn client(host: &str) -> UreqOciRegistryClient {
    UreqOciRegistryClient::new(CueRegistryConfig::parse(host).unwrap())
}

#[test]
fn publishes_the_go_manifest_and_fetches_the_same_module_from_cache() {
    let registry = MockRegistry::start();
    let client = client(&registry.host());
    let version = version();
    let published = put_module(&client, &version, ZIP, None).unwrap();
    assert_eq!(published.manifest_digest, DIGEST);

    let archive = client
        .fetch_module_archive(version.base_path(), version.version())
        .unwrap();
    assert_eq!(archive.zip_bytes, ZIP);
    assert_eq!(archive.module_file_bytes, MODULE_FILE);

    let tmp = tempfile::tempdir().unwrap();
    let cache = CacheRegistry::new(
        &client,
        CueCacheLayout::from_cue_cache_dir(tmp.path()),
        CueModFileParser,
    );
    assert_eq!(
        cache.mod_file(&version).unwrap().qualified_module(),
        version.path()
    );
    let extracted = cache.fetch(&version).unwrap();
    assert_eq!(fs::read(extracted.join("main.cue")).unwrap(), MAIN_FILE);
    assert_eq!(
        fs::read(extracted.join(Path::new("cue.mod/module.cue"))).unwrap(),
        MODULE_FILE
    );
}

#[test]
fn writes_the_go_image_layout_and_records_the_archive_files_without_network() {
    use rscue_loader::publish::{PublishOptions, put_module_with_options};

    let tmp = tempfile::tempdir().unwrap();
    let output = tmp.path().join("image");
    let client = client("registry.example");
    let published = put_module_with_options(
        &client,
        &version(),
        ZIP,
        None,
        PublishOptions {
            record_files: true,
            out_dir: Some(&output),
            ..PublishOptions::default()
        },
    )
    .unwrap();
    let expected: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/publish/publish.json")).unwrap();
    assert_eq!(published.reference(), expected["ref"].as_str().unwrap());
    assert_eq!(serde_json::json!(published.files), expected["files"]);
    assert_eq!(
        fs::read(output.join("oci-layout")).unwrap(),
        include_bytes!("fixtures/publish/oci-layout")
    );
    assert_eq!(
        fs::read(output.join("index.json")).unwrap(),
        include_bytes!("fixtures/publish/index.json")
    );
    let manifest_bytes = include_bytes!("fixtures/publish/manifest.json");
    let manifest: serde_json::Value = serde_json::from_slice(manifest_bytes).unwrap();
    for (digest, bytes) in [
        (DIGEST, manifest_bytes.as_slice()),
        (manifest["config"]["digest"].as_str().unwrap(), b"{}"),
        (manifest["layers"][0]["digest"].as_str().unwrap(), ZIP),
        (
            manifest["layers"][1]["digest"].as_str().unwrap(),
            MODULE_FILE,
        ),
    ] {
        let digest = digest.strip_prefix("sha256:").unwrap();
        assert_eq!(
            fs::read(output.join("blobs/sha256").join(digest)).unwrap(),
            bytes
        );
    }
    assert_eq!(
        fs::read_dir(output.join("blobs/sha256")).unwrap().count(),
        4
    );
}

#[test]
fn writes_the_go_manifest_with_git_annotations_byte_for_byte() {
    use rscue_loader::publish::{Metadata, PublishOptions, put_module_with_options};

    let tmp = tempfile::tempdir().unwrap();
    let output = tmp.path().join("image");
    let expected = include_bytes!("fixtures/publish/manifest-git.json");
    let metadata = Metadata {
        vcs_type: "git".to_owned(),
        vcs_commit: "0123456789abcdef0123456789abcdef01234567".to_owned(),
        vcs_commit_time: Some("2025-06-07T08:09:10.1234Z".parse().unwrap()),
    };
    let published = put_module_with_options(
        &client("registry.example"),
        &version(),
        ZIP,
        Some(&metadata),
        PublishOptions {
            out_dir: Some(&output),
            ..PublishOptions::default()
        },
    )
    .unwrap();
    let digest = published.manifest_digest.strip_prefix("sha256:").unwrap();
    assert_eq!(
        fs::read(output.join("blobs/sha256").join(digest)).unwrap(),
        expected
    );
}

#[test]
fn preserves_the_existing_manifest_for_a_repacked_zip_with_the_same_files() {
    let registry = MockRegistry::start();
    let client = client(&registry.host());
    let version = version();
    put_module(&client, &version, ZIP, None).unwrap();

    let repacked = include_bytes!("fixtures/publish/repacked.zip");
    assert_ne!(ZIP, repacked);
    assert_eq!(
        put_module(&client, &version, repacked, None)
            .unwrap()
            .manifest_digest,
        DIGEST
    );
    assert_eq!(
        client
            .fetch_module_archive(version.base_path(), version.version())
            .unwrap()
            .zip_bytes,
        ZIP
    );
}

#[test]
fn rejects_non_zip_input_with_go_diagnostic() {
    let error =
        put_module(&client("registry.example"), &version(), b"not a zip", None).unwrap_err();
    assert_eq!(
        error.to_string(),
        include_str!("fixtures/publish/zip-error.txt").trim_end()
    );
}

#[test]
fn accepts_the_same_digest_under_an_existing_immutable_tag() {
    let registry = MockRegistry::start();
    let client = client(&registry.host());
    let version = version();
    let first = put_module(&client, &version, ZIP, None).unwrap();
    let request_count = registry.requests().len();
    let second = put_module(&client, &version, ZIP, None).unwrap();
    assert_eq!(first, second);
    assert_eq!(second.manifest_digest, DIGEST);
    assert!(
        !registry.requests()[request_count..]
            .iter()
            .any(|request| request.starts_with("POST "))
    );
}

#[test]
fn refuses_to_overwrite_the_tag_with_different_module_contents() {
    let registry = MockRegistry::start();
    let client = client(&registry.host());
    let version = version();
    put_module(&client, &version, ZIP, None).unwrap();

    let changed = include_bytes!("fixtures/publish/changed.zip");
    let error = put_module(&client, &version, changed, None).unwrap_err();
    assert_eq!(
        error.to_string(),
        include_str!("fixtures/publish/republish-error.txt")
            .trim_end()
            .replace("registry.example", &registry.host())
    );
    assert_eq!(
        client
            .fetch_module_archive(version.base_path(), version.version())
            .unwrap()
            .zip_bytes,
        ZIP
    );
}

#[test]
fn obtains_a_token_with_pull_and_push_scope_for_the_resolved_repository() {
    let registry = MockRegistry::start();
    registry.require_bearer_token("registry-token");
    let client = client(&format!("{}/prefix", registry.host()));
    let published = put_module(&client, &version(), ZIP, None).unwrap();
    assert_eq!(published.manifest_digest, DIGEST);
    assert!(registry.requests().iter().any(|request| {
        request.starts_with("GET /token?")
            && request.contains("scope=repository%3Aprefix%2Fexample.com%2Fpublish%3Apull%2Cpush")
    }));
}

#[test]
fn rejects_a_zip_whose_module_path_differs_from_the_requested_version() {
    let other = new_version("example.com/other@v0", "v0.1.0").unwrap();
    let error = put_module(&client("registry.example"), &other, ZIP, None).unwrap_err();
    assert_eq!(
        error.to_string(),
        include_str!("fixtures/publish/module-path-error.txt").trim_end()
    );
}

#[test]
fn rejects_missing_commit_time_before_creating_an_image_layout() {
    use rscue_loader::publish::{Metadata, PublishOptions, put_module_with_options};

    let tmp = tempfile::tempdir().unwrap();
    let output = tmp.path().join("image");
    let error = put_module_with_options(
        &client("registry.example"),
        &version(),
        ZIP,
        Some(&Metadata::default()),
        PublishOptions {
            out_dir: Some(&output),
            ..PublishOptions::default()
        },
    )
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        include_str!("fixtures/publish/metadata-error.txt").trim_end()
    );
    assert!(!output.exists());
}

#[test]
fn rejects_duplicate_file_names_in_the_archive() {
    let zip = include_bytes!("fixtures/publish/duplicate.zip");
    let error = put_module(&client("registry.example"), &version(), zip, None).unwrap_err();
    assert_eq!(
        error.to_string(),
        include_str!("fixtures/publish/duplicate-error.txt").trim_end()
    );
}

#[test]
fn dry_run_returns_the_reference_and_sends_no_registry_requests() {
    use rscue_loader::publish::{PublishOptions, put_module_with_options};

    let registry = MockRegistry::start();
    let published = put_module_with_options(
        &client(&registry.host()),
        &version(),
        ZIP,
        None,
        PublishOptions {
            dry_run: true,
            ..PublishOptions::default()
        },
    )
    .unwrap();
    assert_eq!(published.manifest_digest, DIGEST);
    assert_eq!(published.files, None);
    assert!(registry.requests().is_empty());
}

#[test]
fn records_repeated_directory_entries_in_archive_order() {
    use rscue_loader::publish::{PublishOptions, put_module_with_options};

    let published = put_module_with_options(
        &client("registry.example"),
        &version(),
        include_bytes!("fixtures/publish/directory-entries.zip"),
        None,
        PublishOptions {
            record_files: true,
            ..PublishOptions::default()
        },
    )
    .unwrap();
    let names: Vec<String> =
        serde_json::from_str(include_str!("fixtures/publish/directory-files.json")).unwrap();
    assert_eq!(published.files.unwrap(), names);
}
