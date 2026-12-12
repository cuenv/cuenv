use rscue_loader::mirror::{MirrorOptions, mirror};
use rscue_loader::module::parse_version;
use rscue_loader::publish::put_module;
use rscue_loader::testing::MockRegistry;
use rscue_loader::{CueRegistryConfig, OciRegistryClient, UreqOciRegistryClient};

fn client(host: &str) -> UreqOciRegistryClient {
    UreqOciRegistryClient::new(CueRegistryConfig::parse(host).unwrap())
}

#[test]
fn copies_the_go_manifest_and_blobs_unchanged_to_a_different_location() {
    let source = MockRegistry::start();
    let destination = MockRegistry::start();
    let source_client = client(&source.host());
    let destination_client = client(&format!("{}/copy", destination.host()));
    let version = parse_version("example.com/publish@v0.1.0").unwrap();
    let zip = include_bytes!("fixtures/publish/module.zip");
    put_module(&source_client, &version, zip, None).unwrap();

    let mut output = String::new();
    mirror(
        &source_client,
        &destination_client,
        &[version],
        MirrorOptions::default(),
        |line| {
            output.push_str(line);
            Ok(())
        },
    )
    .unwrap();

    assert_eq!(output, "mirroring example.com/publish@v0.1.0\n");
    assert_eq!(
        destination
            .manifest_bytes("copy/example.com/publish", "v0.1.0")
            .unwrap(),
        include_bytes!("fixtures/publish/manifest.json"),
    );
    let archive = destination_client
        .fetch_module_archive("example.com/publish", "v0.1.0")
        .unwrap();
    assert_eq!(archive.zip_bytes, zip);
    assert_eq!(
        archive.module_file_bytes,
        include_bytes!("fixtures/publish/module.cue")
    );
}

#[test]
fn copies_dependencies_depth_first_before_the_requested_version() {
    let source = MockRegistry::start();
    let destination = MockRegistry::start();
    for (repository, module_file) in [
        (
            "baz.org",
            "module: \"baz.org@v0\"\nlanguage: version: \"v0.8.0\"\n",
        ),
        (
            "bar.com",
            "module: \"bar.com@v0\"\nlanguage: version: \"v0.8.0\"\ndeps: \"baz.org@v0\": v: \"v0.5.0\"\n",
        ),
        (
            "example.com",
            "module: \"example.com@v0\"\nlanguage: version: \"v0.8.0\"\ndeps: { \"bar.com@v0\": v: \"v0.5.0\", \"baz.org@v0\": v: \"v0.5.0\" }\n",
        ),
    ] {
        source.push_module(repository, "v0.5.0", &[("cue.mod/module.cue", module_file)]);
    }
    let mut output = String::new();
    mirror(
        &client(&source.host()),
        &client(&destination.host()),
        &[parse_version("example.com@v0.5.0").unwrap()],
        MirrorOptions::default(),
        |line| {
            output.push_str(line);
            Ok(())
        },
    )
    .unwrap();

    assert_eq!(
        output,
        "mirroring baz.org@v0.5.0\nmirroring bar.com@v0.5.0\nmirroring example.com@v0.5.0\n"
    );
    assert!(destination.manifest_bytes("baz.org", "v0.5.0").is_some());
    assert!(destination.manifest_bytes("bar.com", "v0.5.0").is_some());
}

#[test]
fn copies_referrers_by_digest_even_when_the_module_is_already_present() {
    use rscue_loader::OciPushClient as _;
    use sha2::{Digest, Sha256};

    let source = MockRegistry::start();
    let destination = MockRegistry::start();
    let source_client = client(&source.host());
    let destination_client = client(&destination.host());
    let version = parse_version("example.com/publish@v0.1.0").unwrap();
    let zip = include_bytes!("fixtures/publish/module.zip");
    let published = put_module(&source_client, &version, zip, None).unwrap();
    put_module(&destination_client, &version, zip, None).unwrap();

    let module = include_bytes!("fixtures/publish/manifest.json");
    let mut referrer: serde_json::Value = serde_json::from_slice(module).unwrap();
    referrer["subject"] = serde_json::json!({
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "digest": published.manifest_digest,
        "size": module.len(),
    });
    let referrer = serde_json::to_vec(&referrer).unwrap();
    let reference = format!("sha256:{}", hex::encode(Sha256::digest(&referrer)));
    let mut location = published.location;
    location.tag = reference.clone();
    source_client.push_manifest(&location, &referrer).unwrap();

    // A registry without /referrers serves the index at the subject digest's fallback tag.
    location.tag = published.manifest_digest.replace(':', "-");
    let index = serde_json::json!({ "manifests": [{
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "digest": reference,
        "size": referrer.len(),
    }] });
    source_client
        .push_manifest(&location, &serde_json::to_vec(&index).unwrap())
        .unwrap();

    mirror(
        &source_client,
        &destination_client,
        &[version],
        MirrorOptions::default(),
        |_| Ok(()),
    )
    .unwrap();

    assert_eq!(
        destination.manifest_bytes("example.com/publish", &reference),
        Some(referrer),
    );
}
