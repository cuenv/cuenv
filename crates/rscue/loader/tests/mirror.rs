//! Tests.
#![expect(
    clippy::unwrap_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]
use rscue_loader::mirror::{MirrorArgs, MirrorOptions, mirror};
use rscue_loader::module::parse_version;
use rscue_loader::publish::{PutModuleArgs, put_module};
use rscue_loader::testing::{MockRegistry, MockRegistryRespondToOciRequestArgs};
use rscue_loader::{CueRegistryConfig, OciMirrorSource, OciRegistryClient, UreqOciRegistryClient};

fn client(host: &str) -> UreqOciRegistryClient {
    UreqOciRegistryClient::new(CueRegistryConfig::parse(host).unwrap())
}

#[test]
fn copies_one_version_without_parsing_its_module_file() {
    let source = MockRegistry::start();
    let destination = MockRegistry::start();
    let repository = "example.com/broken";
    let version = parse_version("example.com/broken@v0.1.0").unwrap();
    source.push_module(
        repository,
        version.version(),
        &[("cue.mod/module.cue", "module: {")],
    );

    rscue_loader::mirror::mirror_version(
        &client(&source.host()),
        &client(&destination.host()),
        &version,
    )
    .unwrap();

    let manifest = source
        .manifest_bytes(repository, version.version())
        .unwrap();
    assert_eq!(
        destination.manifest_bytes(repository, version.version()),
        Some(manifest)
    );
}

#[test]
fn copies_the_go_manifest_and_blobs_unchanged_to_a_different_location() {
    let source = MockRegistry::start();
    let destination = MockRegistry::start();
    let source_client = client(&source.host());
    let destination_client = client(&format!("{}/copy", destination.host()));
    let version = parse_version("example.com/publish@v0.1.0").unwrap();
    let zip = include_bytes!("testdata/publish/module.zip");
    put_module(PutModuleArgs {
        client: &source_client,
        module: &version,
        zip_bytes: zip,
        metadata: None,
    })
    .unwrap();

    let mut output = String::new();
    mirror(MirrorArgs {
        source: &source_client,
        destination: &destination_client,
        versions: &[version],
        options: MirrorOptions {
            follow_dependencies: true,
            dry_run: false,
        },
        report: |line| {
            output.push_str(line);
            Ok(())
        },
    })
    .unwrap();

    assert_eq!(output, "mirroring example.com/publish@v0.1.0\n");
    assert_eq!(
        destination
            .manifest_bytes("copy/example.com/publish", "v0.1.0")
            .unwrap(),
        include_bytes!("testdata/publish/manifest.json"),
    );
    let archive = destination_client
        .fetch_module_archive("example.com/publish", "v0.1.0")
        .unwrap();
    assert_eq!(archive.zip_bytes, zip);
    assert_eq!(
        archive.module_file_bytes,
        include_bytes!("testdata/publish/module.cue")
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
    mirror(MirrorArgs {
        source: &client(&source.host()),
        destination: &client(&destination.host()),
        versions: &[parse_version("example.com@v0.5.0").unwrap()],
        options: MirrorOptions {
            follow_dependencies: true,
            dry_run: false,
        },
        report: |line| {
            output.push_str(line);
            Ok(())
        },
    })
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
    let zip = include_bytes!("testdata/publish/module.zip");
    let published = put_module(PutModuleArgs {
        client: &source_client,
        module: &version,
        zip_bytes: zip,
        metadata: None,
    })
    .unwrap();
    put_module(PutModuleArgs {
        client: &destination_client,
        module: &version,
        zip_bytes: zip,
        metadata: None,
    })
    .unwrap();

    let module = include_bytes!("testdata/publish/manifest.json");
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

    mirror(MirrorArgs {
        source: &source_client,
        destination: &destination_client,
        versions: std::slice::from_ref(&version),
        options: MirrorOptions {
            follow_dependencies: true,
            dry_run: false,
        },
        report: |_| Ok(()),
    })
    .unwrap();

    assert_eq!(
        destination.manifest_bytes("example.com/publish", &reference),
        Some(referrer),
    );
    let descriptors = destination_client
        .list_referrers(&version, &published.manifest_digest)
        .unwrap();
    assert_eq!(descriptors.len(), 1);
    assert_eq!(descriptors[0].digest, reference);

    // A repeated mirror must not append duplicate descriptors or rewrite the index.
    rscue_loader::mirror::mirror_version(&source_client, &destination_client, &version).unwrap();
    let put_index = format!("PUT {REPOSITORY_API}/manifests/{}", location.tag);
    assert_eq!(
        destination
            .requests()
            .iter()
            .filter(|req| *req == &put_index)
            .count(),
        1
    );
}

#[test]
fn reports_a_mismatched_destination_blob_size() {
    use rscue_loader::OciPushClient as _;

    let source = MockRegistry::start();
    let destination = MockRegistry::start();
    let source_client = client(&source.host());
    let destination_client = client(&destination.host());
    let version = parse_version("example.com/publish@v0.1.0").unwrap();
    let zip = include_bytes!("testdata/publish/module.zip");
    let mut location = put_module(PutModuleArgs {
        client: &source_client,
        module: &version,
        zip_bytes: zip,
        metadata: None,
    })
    .unwrap()
    .location;
    put_module(PutModuleArgs {
        client: &destination_client,
        module: &version,
        zip_bytes: zip,
        metadata: None,
    })
    .unwrap();
    let mut manifest: serde_json::Value =
        serde_json::from_slice(include_bytes!("testdata/publish/manifest.json")).unwrap();
    manifest["config"]["size"] = 3.into();
    location.tag = "v0.1.1".to_owned();
    source_client
        .push_manifest(&location, &serde_json::to_vec(&manifest).unwrap())
        .unwrap();

    let error = mirror(MirrorArgs {
        source: &source_client,
        destination: &destination_client,
        versions: &[parse_version("example.com/publish@v0.1.1").unwrap()],
        options: MirrorOptions {
            follow_dependencies: true,
            dry_run: false,
        },
        report: |_| Ok(()),
    })
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        concat!(
            "cannot mirror example.com/publish@v0.1.1: ",
            "destination size (2) does not agree with source size (3) in blob ",
            "sha256:44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a"
        )
    );
}

#[test]
fn reports_a_tag_conflict_at_the_destination() {
    let source = MockRegistry::start();
    let destination = MockRegistry::start();
    for (registry, value) in [(&source, "1"), (&destination, "2")] {
        registry.push_module(
            "example.com/publish",
            "v0.1.0",
            &[
                (
                    "cue.mod/module.cue",
                    include_str!("testdata/publish/module.cue"),
                ),
                ("publish.cue", &format!("package publish\nvalue: {value}\n")),
            ],
        );
    }

    assert_eq!(
        mirror_error(&source, &destination.host()),
        concat!(
            "cannot mirror example.com/publish@v0.1.0: cannot tag example.com/publish@v0.1.0: ",
            "403 Forbidden: requested access to the resource is denied: cannot overwrite tag"
        )
    );
}

#[test]
fn reports_that_a_module_cannot_be_resolved_at_the_destination() {
    let source = MockRegistry::start();
    let version = parse_version("example.com/publish@v0.1.0").unwrap();
    put_module(PutModuleArgs {
        client: &client(&source.host()),
        module: &version,
        zip_bytes: include_bytes!("testdata/publish/module.zip"),
        metadata: None,
    })
    .unwrap();

    assert_eq!(
        mirror_error(&source, "none"),
        concat!(
            "cannot mirror example.com/publish@v0.1.0: cannot resolve module in destination: ",
            "cannot resolve example.com/publish (version \"v0.1.0\") to registry: ",
            "no registry configured for module"
        )
    );
}

fn mirror_error(source: &MockRegistry, destination: &str) -> String {
    mirror(MirrorArgs {
        source: &client(&source.host()),
        destination: &client(destination),
        versions: &[parse_version("example.com/publish@v0.1.0").unwrap()],
        options: MirrorOptions {
            follow_dependencies: true,
            dry_run: false,
        },
        report: |_| Ok(()),
    })
    .unwrap_err()
    .to_string()
}

const REPOSITORY_API: &str = "/v2/example.com/publish";
const OCI_MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
const OCI_INDEX: &str = "application/vnd.oci.image.index.v1+json";

struct ReferrerFixture {
    source: MockRegistry,
    destination: MockRegistry,
    module_digest: String,
}

impl ReferrerFixture {
    fn new() -> Self {
        let source = MockRegistry::start();
        let destination = MockRegistry::start();
        let version = parse_version("example.com/publish@v0.1.0").unwrap();
        let zip = include_bytes!("testdata/publish/module.zip");
        let published = put_module(PutModuleArgs {
            client: &client(&source.host()),
            module: &version,
            zip_bytes: zip,
            metadata: None,
        })
        .unwrap();
        put_module(PutModuleArgs {
            client: &client(&destination.host()),
            module: &version,
            zip_bytes: zip,
            metadata: None,
        })
        .unwrap();
        Self {
            source,
            destination,
            module_digest: published.manifest_digest,
        }
    }

    fn list_path(&self) -> String {
        format!("{REPOSITORY_API}/referrers/{}", self.module_digest)
    }

    fn list(&self, digest: &str, size: usize) {
        let index = serde_json::json!({
            "schemaVersion": 2,
            "mediaType": OCI_INDEX,
            "manifests": [{ "mediaType": OCI_MANIFEST, "digest": digest, "size": size }],
        });
        self.source
            .respond_to_oci_request(MockRegistryRespondToOciRequestArgs {
                method: "GET",
                path: &self.list_path(),
                status: "200 OK",
                headers: &[("Content-Type", OCI_INDEX)],
                body: &serde_json::to_vec(&index).unwrap(),
            });
    }

    fn error(&self) -> String {
        mirror_error(&self.source, &self.destination.host())
    }
}

fn referrer_manifest() -> String {
    include_str!("testdata/publish/manifest.json").replacen(
        "\"schemaVersion\":2",
        "\"schemaVersion\":2,\"artifactType\":\"fixture\"",
        1,
    )
}

const REFERRER_DIGEST: &str =
    "sha256:a685ae26465fcc30f17dff682d744ea862f0e4c26c45097c90626a0d950f8516";

#[test]
fn reports_a_truncated_referrer_manifest_body() {
    let fixture = ReferrerFixture::new();
    let manifest = referrer_manifest();
    fixture.list(REFERRER_DIGEST, manifest.len());
    fixture
        .source
        .respond_to_oci_request(MockRegistryRespondToOciRequestArgs {
            method: "GET",
            path: &format!("{REPOSITORY_API}/manifests/{REFERRER_DIGEST}"),
            status: "200 OK",
            headers: &[
                ("Content-Type", OCI_MANIFEST),
                ("Docker-Content-Digest", REFERRER_DIGEST),
                ("Content-Length", &(manifest.len() + 10).to_string()),
            ],
            body: manifest.as_bytes(),
        });

    assert_eq!(
        fixture.error(),
        format!(
            "cannot mirror example.com/publish@v0.1.0: failed to read referrer manifest {REFERRER_DIGEST}: unexpected EOF"
        )
    );
}

#[test]
fn reports_a_referrers_list_error() {
    let fixture = ReferrerFixture::new();
    fixture
        .source
        .respond_to_oci_request(MockRegistryRespondToOciRequestArgs {
            method: "GET",
            path: &fixture.list_path(),
            status: "400 Bad Request",
            headers: &[("Content-Type", "application/json")],
            body: br#"{"errors":[{"code":"UNSUPPORTED","message":"referrer listing disabled"}]}"#,
        });

    assert_eq!(
        fixture.error(),
        "cannot mirror example.com/publish@v0.1.0: failed to get referrers: 400 Bad Request: referrer listing disabled"
    );
}

#[test]
fn reports_a_missing_referrer_manifest() {
    let fixture = ReferrerFixture::new();
    let digest = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    fixture.list(digest, referrer_manifest().len());
    fixture
        .source
        .respond_to_oci_request(MockRegistryRespondToOciRequestArgs {
            method: "GET",
            path: &format!("{REPOSITORY_API}/manifests/{digest}"),
            status: "404 Not Found",
            headers: &[("Content-Type", "application/json")],
            body: br#"{"errors":[{"code":"MANIFEST_UNKNOWN"}]}"#,
        });

    assert_eq!(
        fixture.error(),
        format!(
            "cannot mirror example.com/publish@v0.1.0: failed to get referrer manifest {digest}: 404 Not Found: manifest unknown"
        )
    );
}

#[test]
fn reports_a_non_json_referrer_manifest() {
    let fixture = ReferrerFixture::new();
    let manifest = referrer_manifest();
    fixture.list(REFERRER_DIGEST, manifest.len());
    fixture
        .source
        .respond_to_oci_request(MockRegistryRespondToOciRequestArgs {
            method: "GET",
            path: &format!("{REPOSITORY_API}/manifests/{REFERRER_DIGEST}"),
            status: "200 OK",
            headers: &[
                ("Content-Type", "application/octet-stream"),
                ("Docker-Content-Digest", REFERRER_DIGEST),
            ],
            body: manifest.as_bytes(),
        });

    assert_eq!(
        fixture.error(),
        format!(
            "cannot mirror example.com/publish@v0.1.0: failed to parse referrer manifest {REFERRER_DIGEST}: expected JSON media type but \"application/octet-stream\" does not look like JSON"
        )
    );
}

#[test]
fn reports_a_missing_blob_referenced_by_a_referrer() {
    let fixture = ReferrerFixture::new();
    let blob_digest = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let manifest = referrer_manifest().replacen(
        "sha256:44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a",
        blob_digest,
        1,
    );
    let digest = "sha256:c8d403c40fdb6e3460849c6ac5bc229fba82edacc12ad6e0da9da456e07ef643";
    fixture.list(digest, manifest.len());
    fixture
        .source
        .respond_to_oci_request(MockRegistryRespondToOciRequestArgs {
            method: "GET",
            path: &format!("{REPOSITORY_API}/manifests/{digest}"),
            status: "200 OK",
            headers: &[
                ("Content-Type", OCI_MANIFEST),
                ("Docker-Content-Digest", digest),
            ],
            body: manifest.as_bytes(),
        });
    fixture
        .source
        .respond_to_oci_request(MockRegistryRespondToOciRequestArgs {
            method: "GET",
            path: &format!("{REPOSITORY_API}/blobs/{blob_digest}"),
            status: "404 Not Found",
            headers: &[("Content-Type", "application/json")],
            body: br#"{"errors":[{"code":"BLOB_UNKNOWN"}]}"#,
        });

    assert_eq!(
        fixture.error(),
        format!(
            "cannot mirror example.com/publish@v0.1.0: failed to mirror blobs for referrer {digest}: 404 Not Found: blob unknown"
        )
    );
}

#[test]
fn reports_a_referrer_manifest_push_error() {
    let fixture = ReferrerFixture::new();
    let manifest = referrer_manifest();
    let path = format!("{REPOSITORY_API}/manifests/{REFERRER_DIGEST}");
    fixture.list(REFERRER_DIGEST, manifest.len());
    fixture
        .source
        .respond_to_oci_request(MockRegistryRespondToOciRequestArgs {
            method: "GET",
            path: &path,
            status: "200 OK",
            headers: &[
                ("Content-Type", OCI_MANIFEST),
                ("Docker-Content-Digest", REFERRER_DIGEST),
            ],
            body: manifest.as_bytes(),
        });
    fixture
        .destination
        .respond_to_oci_request(MockRegistryRespondToOciRequestArgs {
            method: "PUT",
            path: &path,
            status: "403 Forbidden",
            headers: &[("Content-Type", "application/json")],
            body: br#"{"errors":[{"code":"DENIED","message":"referrer push disabled"}]}"#,
        });

    assert_eq!(
        fixture.error(),
        format!(
            "cannot mirror example.com/publish@v0.1.0: failed to push referrer manifest {REFERRER_DIGEST}: 403 Forbidden: referrer push disabled"
        )
    );
}

impl ReferrerFixture {
    fn fall_back_to_tag(&self, status: &'static str, content_type: &str, body: &[u8]) {
        self.source
            .respond_to_oci_request(MockRegistryRespondToOciRequestArgs {
                method: "GET",
                path: &self.list_path(),
                status: "404 Not Found",
                headers: &[],
                body: b"",
            });
        let tag = self.module_digest.replace(':', "-");
        self.source
            .respond_to_oci_request(MockRegistryRespondToOciRequestArgs {
                method: "GET",
                path: &format!("{REPOSITORY_API}/manifests/{tag}"),
                status,
                headers: &[("Content-Type", content_type)],
                body,
            });
    }
}

#[test]
fn treats_a_missing_referrers_tag_as_no_referrers() {
    let fixture = ReferrerFixture::new();
    fixture.fall_back_to_tag(
        "404 Not Found",
        "application/json",
        br#"{"errors":[{"code":"MANIFEST_UNKNOWN"}]}"#,
    );

    mirror_error_or_ok(&fixture.source, &fixture.destination.host()).unwrap();
}

#[test]
fn reports_a_referrers_tag_404_that_is_not_manifest_unknown() {
    let fixture = ReferrerFixture::new();
    fixture.fall_back_to_tag(
        "404 Not Found",
        "application/json",
        br#"{"errors":[{"code":"NAME_UNKNOWN","message":"repo unknown"}]}"#,
    );

    assert_eq!(
        fixture.error(),
        "cannot mirror example.com/publish@v0.1.0: failed to get referrers: 404 Not Found: repo unknown"
    );
}

#[test]
fn reports_a_plain_referrers_tag_404() {
    let fixture = ReferrerFixture::new();
    fixture.fall_back_to_tag("404 Not Found", "text/plain", b"no such tag");

    assert_eq!(
        fixture.error(),
        "cannot mirror example.com/publish@v0.1.0: failed to get referrers: 404 Not Found: no such tag"
    );
}

#[test]
fn lists_referrers_without_a_page_size() {
    let fixture = ReferrerFixture::new();
    fixture.list(REFERRER_DIGEST, 0);
    fixture
        .destination
        .respond_to_oci_request(MockRegistryRespondToOciRequestArgs {
            method: "HEAD",
            path: &format!("{REPOSITORY_API}/manifests/{REFERRER_DIGEST}"),
            status: "200 OK",
            headers: &[
                ("Docker-Content-Digest", REFERRER_DIGEST),
                ("Content-Length", "0"),
            ],
            body: b"",
        });

    mirror_error_or_ok(&fixture.source, &fixture.destination.host()).unwrap();

    let list = format!("GET {}", fixture.list_path());
    assert!(
        fixture.source.requests().contains(&list),
        "{:?}",
        fixture.source.requests()
    );
}

#[test]
fn reports_an_image_index_referrer_as_a_badly_formed_config_digest() {
    let fixture = ReferrerFixture::new();
    let index = serde_json::to_vec(&serde_json::json!({
        "schemaVersion": 2,
        "mediaType": OCI_INDEX,
        "manifests": [],
    }))
    .unwrap();
    let digest = format!(
        "sha256:{}",
        hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&index))
    );
    fixture.list(&digest, index.len());
    fixture
        .source
        .respond_to_oci_request(MockRegistryRespondToOciRequestArgs {
            method: "GET",
            path: &format!("{REPOSITORY_API}/manifests/{digest}"),
            status: "200 OK",
            headers: &[
                ("Content-Type", OCI_INDEX),
                ("Docker-Content-Digest", &digest),
            ],
            body: &index,
        });

    assert_eq!(
        fixture.error(),
        format!(
            "cannot mirror example.com/publish@v0.1.0: failed to mirror blobs for referrer {digest}: invalid OCI request: digest invalid: badly formed digest"
        )
    );
}

#[test]
fn dry_run_reports_a_corrupt_source_blob_after_the_other_blobs() {
    let source = MockRegistry::start();
    let destination = MockRegistry::start();
    let version = parse_version("example.com/publish@v0.1.0").unwrap();
    let zip = include_bytes!("testdata/publish/module.zip");
    put_module(PutModuleArgs {
        client: &client(&source.host()),
        module: &version,
        zip_bytes: zip,
        metadata: None,
    })
    .unwrap();
    let zip_digest = "sha256:b23351c4ead4c9a47779993e7da1454caaa1425af4272a3a7847de89ee0343d8";
    source.respond_to_oci_request(MockRegistryRespondToOciRequestArgs {
        method: "GET",
        path: &format!("{REPOSITORY_API}/blobs/{zip_digest}"),
        status: "200 OK",
        headers: &[
            ("Content-Type", "application/octet-stream"),
            ("Docker-Content-Digest", zip_digest),
        ],
        body: b"corrupted!",
    });

    let mut output = String::new();
    let error = mirror(MirrorArgs {
        source: &client(&source.host()),
        destination: &client(&destination.host()),
        versions: &[version],
        options: MirrorOptions {
            follow_dependencies: false,
            dry_run: true,
        },
        report: |line| {
            output.push_str(line);
            Ok(())
        },
    })
    .unwrap_err();

    let host = destination.host();
    assert_eq!(
        error.to_string(),
        "cannot mirror example.com/publish@v0.1.0: cannot read blob data: digest mismatch when reading blob"
    );
    assert_eq!(
        output,
        format!(
            "mirroring example.com/publish@v0.1.0\n\
             push {host}/example.com/publish@sha256:44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a [2 bytes]\n\
             push {host}/example.com/publish@sha256:6da36d6a4474c89a1cd3bb352a157719fdbe8b78499cdd0863abac27dc24ac77 [83 bytes]\n"
        )
    );
}

fn mirror_error_or_ok(
    source: &MockRegistry,
    destination: &str,
) -> Result<(), rscue_loader::modload::TidyError> {
    mirror(MirrorArgs {
        source: &client(&source.host()),
        destination: &client(destination),
        versions: &[parse_version("example.com/publish@v0.1.0").unwrap()],
        options: MirrorOptions {
            follow_dependencies: true,
            dry_run: false,
        },
        report: |_| Ok(()),
    })
}

impl ReferrerFixture {
    fn serve_referrer(&self, digest: &str, body: &[u8]) {
        self.source
            .respond_to_oci_request(MockRegistryRespondToOciRequestArgs {
                method: "GET",
                path: &format!("{REPOSITORY_API}/manifests/{digest}"),
                status: "200 OK",
                headers: &[
                    ("Content-Type", OCI_MANIFEST),
                    ("Docker-Content-Digest", digest),
                ],
                body,
            });
    }

    fn dry_run_error(&self) -> String {
        mirror(MirrorArgs {
            source: &client(&self.source.host()),
            destination: &client(&self.destination.host()),
            versions: &[parse_version("example.com/publish@v0.1.0").unwrap()],
            options: MirrorOptions {
                follow_dependencies: true,
                dry_run: true,
            },
            report: |_| Ok(()),
        })
        .unwrap_err()
        .to_string()
    }
}

fn sha256_of(bytes: &[u8]) -> String {
    format!(
        "sha256:{}",
        hex::encode(<sha2::Sha256 as sha2::Digest>::digest(bytes))
    )
}

#[test]
fn reports_a_referrer_manifest_that_does_not_match_its_digest() {
    let fixture = ReferrerFixture::new();
    let manifest = referrer_manifest();
    fixture.list(REFERRER_DIGEST, manifest.len());
    fixture.serve_referrer(REFERRER_DIGEST, format!("{manifest} ").as_bytes());

    assert_eq!(
        fixture.error(),
        format!(
            "cannot mirror example.com/publish@v0.1.0: failed to read referrer manifest {REFERRER_DIGEST}: digest mismatch when reading blob"
        )
    );
}

#[test]
fn rejects_an_invalid_referrer_reference_without_sending_requests() {
    let fixture = ReferrerFixture::new();
    fixture.list("../evil", 2);

    assert_eq!(
        fixture.error(),
        "cannot mirror example.com/publish@v0.1.0: failed to get referrer manifest ../evil: invalid OCI request: 404 Not Found: page not found"
    );
    let requests = [fixture.source.requests(), fixture.destination.requests()].concat();
    assert!(
        !requests.iter().any(|request| request.contains("evil")),
        "{requests:?}"
    );
}

#[test]
fn dry_run_reports_a_corrupt_sha512_blob_of_a_referrer() {
    let fixture = ReferrerFixture::new();
    let blob = format!("sha512:{}", "ab".repeat(64));
    let manifest = referrer_manifest().replacen(
        "sha256:b23351c4ead4c9a47779993e7da1454caaa1425af4272a3a7847de89ee0343d8",
        &blob,
        1,
    );
    let digest = sha256_of(manifest.as_bytes());
    fixture.list(&digest, manifest.len());
    fixture.serve_referrer(&digest, manifest.as_bytes());
    fixture
        .source
        .respond_to_oci_request(MockRegistryRespondToOciRequestArgs {
            method: "GET",
            path: &format!("{REPOSITORY_API}/blobs/{blob}"),
            status: "200 OK",
            headers: &[
                ("Content-Type", "application/octet-stream"),
                ("Docker-Content-Digest", &blob),
            ],
            body: b"corrupt",
        });

    assert_eq!(
        fixture.dry_run_error(),
        format!(
            "cannot mirror example.com/publish@v0.1.0: failed to mirror blobs for referrer {digest}: cannot read blob data: digest mismatch when reading blob"
        )
    );
}

#[test]
fn treats_any_json_manifest_unknown_error_on_the_referrers_tag_as_no_referrers() {
    let fixture = ReferrerFixture::new();
    fixture.fall_back_to_tag(
        "400 Bad Request",
        "application/json",
        br#"{"errors":[{"code":"MANIFEST_UNKNOWN"}]}"#,
    );

    mirror_error_or_ok(&fixture.source, &fixture.destination.host()).unwrap();
}

#[test]
fn reports_a_non_json_referrers_tag_error_body_verbatim() {
    let fixture = ReferrerFixture::new();
    fixture.fall_back_to_tag(
        "404 Not Found",
        "text/plain",
        br#"{"errors":[{"code":"MANIFEST_UNKNOWN"}]}"#,
    );

    assert_eq!(
        fixture.error(),
        r#"cannot mirror example.com/publish@v0.1.0: failed to get referrers: 404 Not Found: {"errors":[{"code":"MANIFEST_UNKNOWN"}]}"#
    );
}

#[test]
fn reports_a_module_manifest_that_does_not_match_its_digest_header() {
    let fixture = ReferrerFixture::new();
    let manifest = fixture
        .source
        .manifest_bytes("example.com/publish", "v0.1.0")
        .unwrap();
    fixture
        .source
        .respond_to_oci_request(MockRegistryRespondToOciRequestArgs {
            method: "GET",
            path: &format!("{REPOSITORY_API}/manifests/v0.1.0"),
            status: "200 OK",
            headers: &[
                ("Content-Type", OCI_MANIFEST),
                ("Docker-Content-Digest", &sha256_of(b"other")),
            ],
            body: &manifest,
        });

    assert_eq!(
        fixture.error(),
        "cannot fetch example.com/publish@v0.1.0: digest mismatch when reading blob"
    );
}

#[test]
fn reports_an_empty_config_descriptor_as_not_a_module() {
    let fixture = ReferrerFixture::new();
    let manifest = fixture
        .source
        .manifest_bytes("example.com/publish", "v0.1.0")
        .unwrap();
    let mut manifest: serde_json::Value = serde_json::from_slice(&manifest).unwrap();
    manifest["config"] = serde_json::json!({});
    fixture
        .source
        .respond_to_oci_request(MockRegistryRespondToOciRequestArgs {
            method: "GET",
            path: &format!("{REPOSITORY_API}/manifests/v0.1.0"),
            status: "200 OK",
            headers: &[("Content-Type", OCI_MANIFEST)],
            body: &serde_json::to_vec(&manifest).unwrap(),
        });

    assert_eq!(
        fixture.error(),
        "cannot fetch example.com/publish@v0.1.0: example.com/publish@v0.1.0 does not resolve to a manifest (media type is \"application/vnd.oci.image.manifest.v1+json\")"
    );
}

#[test]
fn mirrors_each_version_tag_even_if_manifests_are_identical() {
    let fixture = ReferrerFixture::new();
    let version = parse_version("example.com/publish@v0.1.1").unwrap();
    let source = client(&fixture.source.host());
    let destination = client(&fixture.destination.host());
    let published = put_module(PutModuleArgs {
        client: &source,
        module: &version,
        zip_bytes: include_bytes!("testdata/publish/module.zip"),
        metadata: None,
    })
    .unwrap();
    assert_eq!(published.manifest_digest, fixture.module_digest);

    rscue_loader::mirror::mirror_version(&source, &destination, &version).unwrap();
    assert_eq!(
        fixture
            .destination
            .manifest_bytes("example.com/publish", "v0.1.1"),
        fixture
            .source
            .manifest_bytes("example.com/publish", "v0.1.1"),
    );
}

#[test]
fn rejects_replacement_referrer_even_with_a_matching_digest_header() {
    let fixture = ReferrerFixture::new();
    let manifest = referrer_manifest();
    let digest = sha256_of(b"different manifest");
    fixture.list(&digest, manifest.len());
    fixture
        .source
        .respond_to_oci_request(MockRegistryRespondToOciRequestArgs {
            method: "GET",
            path: &format!("{REPOSITORY_API}/manifests/{digest}"),
            status: "200 OK",
            headers: &[
                ("Content-Type", OCI_MANIFEST),
                ("Docker-Content-Digest", REFERRER_DIGEST),
            ],
            body: manifest.as_bytes(),
        });
    assert_eq!(
        fixture.error(),
        format!(
            "cannot mirror example.com/publish@v0.1.0: failed to read referrer manifest {digest}: digest mismatch when reading blob"
        )
    );
}

#[test]
fn normalizes_case_and_parameters_of_manifest_content_type() {
    let fixture = ReferrerFixture::new();
    let manifest = fixture
        .source
        .manifest_bytes("example.com/publish", "v0.1.0")
        .unwrap();
    fixture
        .source
        .respond_to_oci_request(MockRegistryRespondToOciRequestArgs {
            method: "GET",
            path: &format!("{REPOSITORY_API}/manifests/v0.1.0"),
            status: "200 OK",
            headers: &[(
                "Content-Type",
                "Application/vnd.oci.image.manifest.v1+JSON; charset=utf-8",
            )],
            body: &manifest,
        });
    mirror_error_or_ok(&fixture.source, &fixture.destination.host()).unwrap();
}

#[test]
fn merges_existing_fallback_descriptors_without_dropping_metadata() {
    let fixture = ReferrerFixture::new();
    let manifest = referrer_manifest();
    fixture.list(REFERRER_DIGEST, manifest.len());
    fixture.serve_referrer(REFERRER_DIGEST, manifest.as_bytes());

    let tag = fixture.module_digest.replace(':', "-");
    let existing = serde_json::json!({
        "schemaVersion": 2,
        "mediaType": OCI_INDEX,
        "manifests": [{
            "mediaType": OCI_MANIFEST,
            "digest": sha256_of(b"other signature"),
            "size": 15,
            "annotations": { "example.com/key": "value" }
        }]
    });
    fixture
        .destination
        .respond_to_oci_request(MockRegistryRespondToOciRequestArgs {
            method: "GET",
            path: &format!("{REPOSITORY_API}/manifests/{tag}"),
            status: "200 OK",
            headers: &[("Content-Type", OCI_INDEX)],
            body: &serde_json::to_vec(&existing).unwrap(),
        });

    mirror_error_or_ok(&fixture.source, &fixture.destination.host()).unwrap();

    let bytes = fixture
        .destination
        .manifest_bytes("example.com/publish", &tag)
        .unwrap();
    let updated: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(updated["manifests"][0], existing["manifests"][0]);
    assert_eq!(updated["manifests"][1]["digest"], REFERRER_DIGEST);
}

#[test]
fn does_not_write_a_fallback_index_when_referrers_are_native() {
    let fixture = ReferrerFixture::new();
    let manifest = referrer_manifest();
    fixture.list(REFERRER_DIGEST, manifest.len());
    fixture.serve_referrer(REFERRER_DIGEST, manifest.as_bytes());
    fixture
        .destination
        .respond_to_oci_request(MockRegistryRespondToOciRequestArgs {
            method: "GET",
            path: &fixture.list_path(),
            status: "200 OK",
            headers: &[("Content-Type", OCI_INDEX)],
            body: br#"{"schemaVersion":2,"manifests":[]}"#,
        });

    mirror_error_or_ok(&fixture.source, &fixture.destination.host()).unwrap();

    let tag = fixture.module_digest.replace(':', "-");
    assert!(
        fixture
            .destination
            .manifest_bytes("example.com/publish", &tag)
            .is_none()
    );
}

#[test]
fn rejects_a_mutable_tag_as_a_referrer_digest() {
    let fixture = ReferrerFixture::new();
    fixture.list("latest", 42);
    assert!(
        fixture
            .error()
            .contains("failed to get referrer manifest latest")
    );
    assert!(
        !fixture
            .destination
            .requests()
            .iter()
            .any(|r| r.contains("latest"))
    );
}
