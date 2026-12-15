//! Module fetches from faulty registries. Expected output captured from cue v0.18.0
//! behind a fault-injecting proxy in front of a Go ocimem registry.
#![expect(
    clippy::unwrap_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]

use rscue_loader::testing::MockRegistryRespondToOciRequestArgs;
use std::fs;
use std::process::Command;

use rscue_loader::testing::MockRegistry;

const MODULE: &str = "example.com/m1";
const MANIFEST_PATH: &str = "/v2/example.com/m1/manifests/v0.1.0";
const OCI_MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";

struct Fixture {
    registry: MockRegistry,
    manifest: serde_json::Value,
}

impl Fixture {
    fn new() -> Self {
        let registry = MockRegistry::start();
        registry.push_module(
            MODULE,
            "v0.1.0",
            &[
                (
                    "cue.mod/module.cue",
                    "module: \"example.com/m1@v0\"\nlanguage: version: \"v0.18.0\"\n",
                ),
                ("m1.cue", "package m1\nx: 1\n"),
            ],
        );
        let manifest = registry.manifest_bytes(MODULE, "v0.1.0").unwrap();
        let manifest = serde_json::from_slice(&manifest).unwrap();
        Self { registry, manifest }
    }

    fn layer(&self, index: usize) -> String {
        self.manifest["layers"][index]["digest"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    fn corrupt_blob(&self, digest: &str) {
        self.registry
            .respond_to_oci_request(MockRegistryRespondToOciRequestArgs {
                method: "GET",
                path: &format!("/v2/{MODULE}/blobs/{digest}"),
                status: "200 OK",
                headers: &[
                    ("Content-Type", "application/octet-stream"),
                    ("Docker-Content-Digest", digest),
                ],
                body: b"corrupt",
            });
    }

    fn serve_manifest(&self, headers: &[(&'static str, &str)], body: &[u8]) {
        self.registry
            .respond_to_oci_request(MockRegistryRespondToOciRequestArgs {
                method: "GET",
                path: MANIFEST_PATH,
                status: "200 OK",
                headers,
                body,
            });
    }

    /// Runs `rscue mod tidy` in a module importing example.com/m1 and returns its stderr.
    fn tidy_error(&self) -> String {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("cue.mod")).unwrap();
        fs::write(
            dir.path().join("cue.mod/module.cue"),
            "module: \"example.com/c@v0\"\nlanguage: version: \"v0.18.0\"\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("c.cue"),
            "package c\nimport \"example.com/m1@v0\"\ny: m1.x\n",
        )
        .unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_rscue"))
            .current_dir(dir.path())
            .env("CUE_REGISTRY", self.registry.host())
            .env("CUE_CACHE_DIR", dir.path().join("cache"))
            .env("CUE_CONFIG_DIR", dir.path().join("config"))
            .env("DOCKER_CONFIG", dir.path().join("docker"))
            .env_remove("DOCKER_AUTH_CONFIG")
            .args(["mod", "tidy"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        String::from_utf8(output.stderr).unwrap()
    }
}

#[test]
fn tidy_reports_a_corrupt_module_file_blob() {
    let fixture = Fixture::new();
    fixture.corrupt_blob(&fixture.layer(1));

    assert_eq!(
        fixture.tidy_error(),
        "example.com/m1@v0.1.0: digest mismatch when reading blob\n"
    );
}

#[test]
fn tidy_reports_a_corrupt_module_zip_blob() {
    let fixture = Fixture::new();
    fixture.corrupt_blob(&fixture.layer(0));

    assert_eq!(
        fixture.tidy_error(),
        concat!(
            "failed to resolve \"example.com/m1@v0\": cannot fetch example.com/m1@v0.1.0: ",
            "failed to get module zip contents: digest mismatch when reading blob\n"
        )
    );
}

#[test]
fn tidy_verifies_the_manifest_against_its_digest_header() {
    let fixture = Fixture::new();
    let body = serde_json::to_vec(&fixture.manifest).unwrap();
    let other = format!("sha256:{}", "0".repeat(64));
    fixture.serve_manifest(
        &[
            ("Content-Type", OCI_MANIFEST),
            ("Docker-Content-Digest", &other),
        ],
        &body,
    );

    assert_eq!(
        fixture.tidy_error(),
        "example.com/m1@v0.1.0: digest mismatch when reading blob\n"
    );
}

#[test]
fn tidy_rejects_a_malformed_manifest_digest_header() {
    let fixture = Fixture::new();
    let body = serde_json::to_vec(&fixture.manifest).unwrap();
    fixture.serve_manifest(
        &[
            ("Content-Type", OCI_MANIFEST),
            ("Docker-Content-Digest", "nope"),
        ],
        &body,
    );

    assert_eq!(
        fixture.tidy_error(),
        format!(
            "module example.com/m1@v0.1.0 in registry \"{}\": invalid descriptor in response: bad digest \"nope\" found in response\n",
            fixture.registry.host()
        )
    );
}

#[test]
fn tidy_requires_a_json_manifest_content_type() {
    let fixture = Fixture::new();
    fixture.serve_manifest(
        &[("Content-Type", "text/plain")],
        &serde_json::to_vec(&fixture.manifest).unwrap(),
    );

    assert_eq!(
        fixture.tidy_error(),
        "example.com/m1@v0.1.0: module example.com/m1@v0.1.0: expected JSON media type but \"text/plain\" does not look like JSON\n"
    );
}

#[test]
fn tidy_reports_an_empty_config_descriptor_as_not_a_module() {
    let fixture = Fixture::new();
    let mut manifest = fixture.manifest.clone();
    manifest["config"] = serde_json::json!({});
    fixture.serve_manifest(
        &[("Content-Type", OCI_MANIFEST)],
        &serde_json::to_vec(&manifest).unwrap(),
    );

    assert_eq!(
        fixture.tidy_error(),
        "example.com/m1@v0.1.0: example.com/m1@v0.1.0 does not resolve to a manifest (media type is \"application/vnd.oci.image.manifest.v1+json\")\n"
    );
}

#[test]
fn tidy_names_the_response_media_type_of_an_index() {
    let fixture = Fixture::new();
    fixture.serve_manifest(
        &[("Content-Type", "application/vnd.oci.image.index.v1+json")],
        br#"{"schemaVersion":2,"manifests":[]}"#,
    );

    assert_eq!(
        fixture.tidy_error(),
        "example.com/m1@v0.1.0: example.com/m1@v0.1.0 does not resolve to a manifest (media type is \"application/vnd.oci.image.index.v1+json\")\n"
    );
}
