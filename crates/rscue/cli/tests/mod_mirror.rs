//! Tests.
#![expect(
    clippy::unwrap_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output};

use rscue_loader::testing::MockRegistry;

const MODULE: &str = "mirror.test/demo";

fn seed(registry: &MockRegistry, version: &str, value: &str) {
    let (major, _) = version.split_once('.').unwrap();
    let module_file = format!("module: \"{MODULE}@{major}\"\nlanguage: version: \"v0.8.0\"\n");
    registry.push_module(
        MODULE,
        version,
        &[
            ("cue.mod/module.cue", &module_file),
            ("demo.cue", &format!("package demo\nvalue: \"{value}\"\n")),
        ],
    );
}

fn mirror(registry: &str, args: &[&str]) -> Output {
    let dir = tempfile::tempdir().unwrap();
    mirror_in(dir.path(), registry, args)
}

fn mirror_in(dir: &Path, registry: &str, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rscue"))
        .current_dir(dir)
        .env("CUE_REGISTRY", registry)
        .env("CUE_CACHE_DIR", dir.join("cache"))
        .env("CUE_CONFIG_DIR", dir.join("config"))
        .env("DOCKER_CONFIG", dir.join("docker"))
        .env_remove("DOCKER_AUTH_CONFIG")
        .env_remove("XDG_RUNTIME_DIR")
        .env_remove("XDG_CONFIG_HOME")
        .args(["mod", "mirror"])
        .args(args)
        .output()
        .unwrap()
}

// Captured from cue v0.18.0 against local immutable OCI registries.
struct AssertOutputArgs<'a0, 'a1> {
    output: Output,
    code: i32,
    stdout: &'a0 str,
    stderr: &'a1 str,
}

fn assert_output(
    AssertOutputArgs {
        output,
        code,
        stdout,
        stderr,
    }: AssertOutputArgs<'_, '_>,
) {
    assert_eq!(
        (
            output.status.code(),
            String::from_utf8(output.stdout).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        ),
        (Some(code), stdout.to_owned(), stderr.to_owned())
    );
}

#[test]
fn mirror_uses_the_explicit_source_registry() {
    let source = MockRegistry::start();
    let destination = MockRegistry::start();
    seed(&source, "v0.2.0", "two");

    let output = mirror(
        "none",
        &[
            "--from",
            &source.host(),
            "--to",
            &destination.host(),
            "mirror.test/demo@v0.2.0",
        ],
    );
    assert_output(AssertOutputArgs {
        output,
        code: 0,
        stdout: "mirroring mirror.test/demo@v0.2.0\n",
        stderr: "",
    });
    let original = source.manifest_bytes(MODULE, "v0.2.0").unwrap();
    assert_eq!(destination.manifest_bytes(MODULE, "v0.2.0"), Some(original));
}

#[test]
fn mirror_all_versions_includes_prereleases_of_the_requested_major() {
    let source = MockRegistry::start();
    let destination = MockRegistry::start();
    for (version, value) in [
        ("v1.0.0", "other major"),
        ("v0.1.0", "one"),
        ("v0.2.0", "two"),
        ("v0.3.0-rc.1", "rc"),
    ] {
        seed(&source, version, value);
    }

    let output = mirror(
        &destination.host(),
        &["--from", &source.host(), "-a", "mirror.test/demo@v0"],
    );
    assert_output(AssertOutputArgs {
        output,
        code: 0,
        stdout: concat!(
            "mirroring mirror.test/demo@v0.1.0\n",
            "mirroring mirror.test/demo@v0.2.0\n",
            "mirroring mirror.test/demo@v0.3.0-rc.1\n",
        ),
        stderr: "",
    });
    for version in ["v0.1.0", "v0.2.0", "v0.3.0-rc.1"] {
        assert!(destination.manifest_bytes(MODULE, version).is_some());
    }
    assert!(destination.manifest_bytes(MODULE, "v1.0.0").is_none());
}

#[test]
fn mirror_dry_run_skips_existing_artifacts() {
    let source = MockRegistry::start();
    let destination = MockRegistry::start();
    for registry in [&source, &destination] {
        seed(registry, "v0.1.0", "one");
    }

    let output = mirror(
        &source.host(),
        &["-n", "--to", &destination.host(), "mirror.test/demo@v0.1.0"],
    );
    assert_output(AssertOutputArgs {
        output,
        code: 0,
        stdout: "mirroring mirror.test/demo@v0.1.0\n",
        stderr: "",
    });
    assert!(
        destination
            .recorded_requests()
            .iter()
            .all(|request| matches!(request.method.as_str(), "GET" | "HEAD"))
    );
}

#[test]
fn mirror_reports_an_unauthorized_destination() {
    let source = MockRegistry::start();
    seed(&source, "v0.1.0", "one");
    let destination = MockRegistry::start();
    destination.require_basic_auth("foo", "bar");

    let output = mirror(
        &source.host(),
        &["--to", &destination.host(), "mirror.test/demo@v0.1.0"],
    );
    assert_output(AssertOutputArgs {
        output,
        code: 1,
        stdout: "mirroring mirror.test/demo@v0.1.0\n",
        stderr: "cannot mirror mirror.test/demo@v0.1.0: 401 Unauthorized: authentication required: no credentials\n",
    });
}

#[test]
fn mirror_reports_an_unreachable_destination() {
    let source = MockRegistry::start();
    seed(&source, "v0.1.0", "one");
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let destination = listener.local_addr().unwrap().to_string();
    drop(listener);

    let output = mirror(
        &source.host(),
        &["--to", &destination, "mirror.test/demo@v0.1.0"],
    );
    assert_output(AssertOutputArgs {
        output,
        code: 1,
        stdout: "mirroring mirror.test/demo@v0.1.0\n",
        stderr: &format!(
            "cannot mirror mirror.test/demo@v0.1.0: cannot do HTTP request: Post \"http://{destination}/v2/mirror.test/demo/blobs/uploads/\": dial tcp {destination}: connect: connection refused\n"
        ),
    });
}

#[test]
fn mirror_mod_mode_reports_an_unversioned_main_module() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("cue.mod")).unwrap();
    std::fs::write(
        dir.path().join("cue.mod/module.cue"),
        "module: \"self.example\"\nlanguage: version: \"v0.18.0\"\n",
    )
    .unwrap();

    let output = mirror_in(dir.path(), "127.0.0.1:1", &["--mod", "self.example"]);
    assert_output(AssertOutputArgs {
        output,
        code: 1,
        stdout: "",
        stderr: "cannot fetch self.example@v0: module self.example@v0 unexpectedly resolved to empty tag\n",
    });
}

#[test]
fn mirror_rejects_invalid_oci_repository_names_for_canonical_versions() {
    let source = MockRegistry::start();
    let destination = MockRegistry::start();

    for module in [
        "Example.COM/c",
        "example.com/Foo",
        "example.com/c_",
        "example.com/-c",
    ] {
        let version = format!("{module}@v0.0.1");
        let output = mirror(
            &source.host(),
            &["-n", "--to", &destination.host(), &version],
        );
        assert_output(AssertOutputArgs {
            output,
            code: 1,
            stdout: "",
            stderr: &format!(
                "module {version} in registry {:?}: invalid OCI request: name invalid: invalid repository name\n",
                source.host()
            ),
        });
    }
    assert_eq!(source.requests(), [] as [std::string::String; 0]);
}

#[test]
fn mirror_reports_an_empty_module_path_as_not_found() {
    let source = MockRegistry::start();
    let destination = MockRegistry::start();
    let output = mirror(
        &source.host(),
        &["-n", "--to", &destination.host(), "@v0.0.1"],
    );
    assert_output(AssertOutputArgs {
        output,
        code: 1,
        stdout: "",
        stderr: "module @v0.0.1 not found\n",
    });
}

#[test]
fn mirror_reports_http_response_from_an_https_destination() {
    let source = MockRegistry::start();
    seed(&source, "v0.1.0", "one");
    let destination = MockRegistry::start();
    let host = destination.host();
    let output = mirror(
        &source.host(),
        &["--to", &format!("{host}+secure"), "mirror.test/demo@v0.1.0"],
    );
    assert_output(AssertOutputArgs {
        output,
        code: 1,
        stdout: "mirroring mirror.test/demo@v0.1.0\n",
        stderr: &format!(
            "cannot mirror mirror.test/demo@v0.1.0: cannot do HTTP request: Post \"https://{host}/v2/mirror.test/demo/blobs/uploads/\": http: server gave HTTP response to HTTPS client\n"
        ),
    });
}
