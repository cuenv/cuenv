//! Tests.
#![expect(
    clippy::unwrap_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use rscue_loader::testing::{MockRegistry, TokenCredential};

const VERSION: &str = "v0.1.0";
const MODULE: &str = "example.com/publish";

fn write_module(root: &Path, source_kind: &str) {
    fs::create_dir_all(root.join("cue.mod")).unwrap();
    fs::write(
        root.join("cue.mod/module.cue"),
        format!(
            "module: \"{MODULE}@v0\"\nlanguage: version: \"v0.18.0\"\nsource: kind: \"{source_kind}\"\n"
        ),
    )
    .unwrap();
    fs::write(root.join("data.cue"), "package example\n\nvalue: 42\n").unwrap();
}

fn run(dir: &Path, registry: &MockRegistry, args: &[&str]) -> Output {
    run_with_registry(dir, &format!("{}+insecure", registry.host()), args)
}

fn run_with_registry(dir: &Path, registry: &str, args: &[&str]) -> Output {
    let cache = tempfile::tempdir().unwrap();
    command(dir, registry, cache.path())
        .args(args)
        .output()
        .unwrap()
}

fn command(dir: &Path, registry: &str, scratch: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rscue"));
    command
        .current_dir(dir)
        .env("CUE_CACHE_DIR", scratch.join("cache"))
        .env("CUE_CONFIG_DIR", scratch.join("config"))
        .env("DOCKER_CONFIG", scratch.join("docker"))
        .env_remove("DOCKER_AUTH_CONFIG")
        .env_remove("XDG_RUNTIME_DIR")
        .env_remove("XDG_CONFIG_HOME")
        .env("CUE_REGISTRY", registry);
    command
}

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
            String::from_utf8(output.stderr).unwrap()
        ),
        (Some(code), stdout.to_owned(), stderr.to_owned())
    );
}

#[test]
fn publish_dry_run_prints_short_reference_without_contacting_registry() {
    let dir = tempfile::tempdir().unwrap();
    let registry = MockRegistry::start();
    write_module(dir.path(), "self");

    for flag in ["--dry-run", "-n"] {
        let output = run(dir.path(), &registry, &["mod", "publish", flag, VERSION]);
        assert_output(AssertOutputArgs {
            output,
            code: 0,
            stdout: &format!(
                "dry-run published {MODULE}@{VERSION} to {}/{MODULE}:{VERSION}\n",
                registry.host()
            ),
            stderr: "",
        });
    }
    assert_eq!(registry.requests(), [] as [std::string::String; 0]);
}

#[test]
fn publish_out_writes_a_readable_oci_image_layout() {
    let dir = tempfile::tempdir().unwrap();
    let registry = MockRegistry::start();
    let module = dir.path().join("module");
    write_module(&module, "self");

    let output = run(
        &module,
        &registry,
        &["mod", "publish", "--out", "../image", VERSION],
    );
    assert_output(AssertOutputArgs {
        output,
        code: 0,
        stdout: "wrote image for example.com/publish@v0.1.0 to ../image\n",
        stderr: "",
    });
    let image = dir.path().join("image");
    assert_eq!(
        fs::read_to_string(image.join("oci-layout")).unwrap(),
        "{\n    \"imageLayoutVersion\": \"1.0.0\"\n}\n"
    );
    let index: serde_json::Value =
        serde_json::from_slice(&fs::read(image.join("index.json")).unwrap()).unwrap();
    let descriptor = &index["manifests"][0];
    let digest = "057f3cf8019979168e3524889533289ce2ed4dd7385543c0b6e5d892a25e1df5";
    assert_eq!(index["schemaVersion"], 2);
    assert_eq!(
        descriptor["annotations"]["org.opencontainers.image.ref.name"],
        VERSION
    );
    assert_eq!(descriptor["digest"], format!("sha256:{digest}"));
    let manifest_bytes = fs::read(image.join("blobs/sha256").join(digest)).unwrap();
    assert_eq!(manifest_bytes.len(), 508);
    let manifest: serde_json::Value = serde_json::from_slice(&manifest_bytes).unwrap();
    for descriptor in [
        &manifest["config"],
        &manifest["layers"][0],
        &manifest["layers"][1],
    ] {
        let digest = descriptor["digest"]
            .as_str()
            .unwrap()
            .strip_prefix("sha256:")
            .unwrap();
        let blob = fs::read(image.join("blobs/sha256").join(digest)).unwrap();
        assert_eq!(blob.len() as u64, descriptor["size"].as_u64().unwrap());
    }
    assert_eq!(registry.requests(), [] as [std::string::String; 0]);
}

#[test]
fn publish_rejects_a_dirty_git_tree() {
    let dir = tempfile::tempdir().unwrap();
    let registry = MockRegistry::start();
    write_module(dir.path(), "git");
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    for args in [
        &["init", "-q"][..],
        &["add", "."][..],
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-qm",
            "initial",
        ][..],
    ] {
        let output = Command::new("git")
            .current_dir(dir.path())
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    fs::write(
        dir.path().join("data.cue"),
        "package example\n\nvalue: 43\n",
    )
    .unwrap();

    let output = run(dir.path(), &registry, &["mod", "publish", "-n", VERSION]);
    assert_output(AssertOutputArgs {
        output,
        code: 1,
        stdout: "",
        stderr: "VCS state is not clean\n",
    });
    assert_eq!(registry.requests(), [] as [std::string::String; 0]);
}

#[test]
fn publish_json_matches_go_format_and_escaping() {
    let dir = tempfile::tempdir().unwrap();
    let registry = MockRegistry::start();
    write_module(dir.path(), "self");
    fs::write(dir.path().join("a&b.cue"), "package example\n").unwrap();

    let output = run(
        dir.path(),
        &registry,
        &["mod", "publish", "--json", VERSION],
    );
    let digest = "68c1c461b1be86e7e3c7f1108e7becf2e8ec070387855dd3f5eacbc6a804170a";
    let expected = format!(
        "{{\n\t\"version\": \"{MODULE}@{VERSION}\",\n\t\"ref\": \"{}/{MODULE}:{VERSION}@sha256:{digest}\",\n\
         \t\"insecure\": true,\n\t\"files\": [\n\t\t\"a\\u0026b.cue\",\n\t\t\"data.cue\",\n\
         \t\t\"cue.mod/module.cue\"\n\t]\n}}\n",
        registry.host()
    );
    assert_output(AssertOutputArgs {
        output,
        code: 0,
        stdout: &expected,
        stderr: "",
    });
    assert_eq!(registry.requests(), [] as [std::string::String; 0]);
}

#[test]
fn publish_is_idempotent_and_rejects_changed_content_at_the_same_version() {
    let dir = tempfile::tempdir().unwrap();
    let registry = MockRegistry::start();
    write_module(dir.path(), "self");
    let host = registry.host();
    let args = ["mod", "publish", VERSION];
    let expected = format!("published {MODULE}@{VERSION} to {host}/{MODULE}:{VERSION}\n");

    assert_output(AssertOutputArgs {
        output: run(dir.path(), &registry, &args),
        code: 0,
        stdout: &expected,
        stderr: "",
    });
    assert_output(AssertOutputArgs {
        output: run(dir.path(), &registry, &args),
        code: 0,
        stdout: &expected,
        stderr: "",
    });

    fs::write(
        dir.path().join("data.cue"),
        "package example\n\nvalue: 43\n",
    )
    .unwrap();
    assert_output(AssertOutputArgs {
        output: run(dir.path(), &registry, &args),
        code: 1,
        stdout: "",
        stderr: &format!(
            "cannot put module \"{MODULE}@{VERSION}\" to registry \"{host}\": cannot tag {MODULE}@{VERSION}: \
             403 Forbidden: requested access to the resource is denied: cannot overwrite tag\n"
        ),
    });
}

#[test]
fn export_fetches_a_module_published_by_rscue() {
    let dir = tempfile::tempdir().unwrap();
    let registry = MockRegistry::start();
    let provider = dir.path().join("provider");
    write_module(&provider, "self");
    assert_output(AssertOutputArgs {
        output: run(&provider, &registry, &["mod", "publish", VERSION]),
        code: 0,
        stdout: &format!(
            "published {MODULE}@{VERSION} to {}/{MODULE}:{VERSION}\n",
            registry.host()
        ),
        stderr: "",
    });

    let consumer = dir.path().join("consumer");
    fs::create_dir_all(consumer.join("cue.mod")).unwrap();
    fs::write(
        consumer.join("cue.mod/module.cue"),
        format!(
            "module: \"example.com/consumer@v0\"\nlanguage: version: \"v0.18.0\"\ndeps: \"{MODULE}@v0\": v: \"{VERSION}\"\n"
        ),
    )
    .unwrap();
    fs::write(
        consumer.join("data.cue"),
        format!("package consumer\n\nimport \"{MODULE}@v0:example\"\n\nresult: example.value\n"),
    )
    .unwrap();
    let before_fetch = registry.recorded_requests().len();
    assert_output(AssertOutputArgs {
        output: run(&consumer, &registry, &["export"]),
        code: 0,
        stdout: "{\n    \"result\": 42\n}\n",
        stderr: "",
    });
    let requests = registry.recorded_requests();
    let manifest = requests[before_fetch..]
        .iter()
        .find(|request| request.target.contains("/manifests/"))
        .unwrap();
    assert_eq!(
        manifest.accept,
        [
            "application/vnd.oci.image.manifest.v1+json",
            "application/vnd.oci.image.index.v1+json",
            "application/vnd.oci.artifact.manifest.v1+json",
            "application/vnd.docker.distribution.manifest.v1+json",
            "application/vnd.docker.distribution.manifest.v2+json",
            "application/vnd.docker.distribution.manifest.list.v2+json",
            "*/*",
        ]
    );
}

#[test]
fn publish_reports_a_missing_registry_config_before_looking_for_the_module() {
    let dir = tempfile::tempdir().unwrap();
    let output = run_with_registry(
        dir.path(),
        "file:registry.cue",
        &["mod", "publish", "-n", VERSION],
    );
    assert_output(AssertOutputArgs {
        output,
        code: 1,
        stdout: "",
        stderr: "open registry.cue: no such file or directory\n",
    });
}

#[test]
fn publish_dry_run_surfaces_invalid_registry_logins() {
    let dir = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let registry = MockRegistry::start();
    write_module(dir.path(), "self");
    fs::create_dir(scratch.path().join("config")).unwrap();
    for (data, reason) in [
        (
            r#"{"registries": 42}"#,
            "json: cannot unmarshal number into Go struct field Logins.registries of type map[string]cueconfig.RegistryLogin",
        ),
        (
            "not json",
            "invalid character 'o' in literal null (expecting 'u')",
        ),
    ] {
        fs::write(scratch.path().join("config/logins.json"), data).unwrap();
        let output = command(
            dir.path(),
            &format!("{}+insecure", registry.host()),
            scratch.path(),
        )
        .args(["mod", "publish", "-n", VERSION])
        .output()
        .unwrap();
        assert_output(AssertOutputArgs {
            output,
            code: 1,
            stdout: "",
            stderr: &format!(
                "cannot put module \"{MODULE}@{VERSION}\": cannot load CUE registry logins: {reason}\n"
            ),
        });
    }
    assert_eq!(registry.requests(), [] as [std::string::String; 0]);
}

#[test]
fn malformed_inline_registry_config_has_go_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    write_module(dir.path(), "self");

    for args in [
        &["mod", "publish", "-n", VERSION][..],
        &["mod", "resolve", "example.com/publish@v0.1.0"][..],
        &["login"][..],
    ] {
        assert_output(AssertOutputArgs {
            output: run_with_registry(dir.path(), "inline:{", args),
            code: 1,
            stdout: "",
            stderr: "bad value for registry: invalid registry configuration file: expected '}', found 'EOF'\n",
        });
    }
}

#[test]
fn unknown_default_registry_field_has_go_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    write_module(dir.path(), "self");
    let registry = r#"inline:{defaultRegistry:{registry:"h+insecure",bogus:1}}"#;

    for args in [
        &["mod", "publish", "-n", VERSION][..],
        &["mod", "resolve", "example.com/publish@v0.1.0"][..],
        &["login"][..],
    ] {
        assert_output(AssertOutputArgs {
            output: run_with_registry(dir.path(), registry, args),
            code: 1,
            stdout: "",
            stderr: "bad value for registry: invalid configuration file: defaultRegistry.bogus: field not allowed\n",
        });
    }
}

#[test]
fn publish_reports_failure_to_create_the_temporary_zip() {
    let dir = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    write_module(dir.path(), "self");
    let missing = scratch.path().join("missing");

    let output = command(dir.path(), "localhost:5762+insecure", scratch.path())
        .env("TMPDIR", &missing)
        .env("TEMP", &missing)
        .env("TMP", &missing)
        .args(["mod", "publish", "-n", VERSION])
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    let prefix = format!("open {}/cue-publish-", missing.display());
    let suffix = ": no such file or directory\n";
    assert_eq!(output.status.code(), Some(1), "{stderr:?}");
    assert_eq!(output.stdout, [] as [u8; 0]);
    let name = stderr
        .strip_prefix(&prefix)
        .and_then(|stderr| stderr.strip_suffix(suffix))
        .unwrap_or_else(|| panic!("unexpected diagnostic: {stderr:?}"));
    assert!(name.parse::<u32>().is_ok(), "{name}");
}

#[test]
fn trailing_brace_in_module_metadata_has_go_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    write_module(dir.path(), "self");

    for (file, body, line) in [
        ("local-module.cue", "{}\n}{\n".to_owned(), 2),
        (
            "module.cue",
            format!(
                "module: \"{MODULE}@v0\"\nlanguage: version: \"v0.18.0\"\nsource: kind: \"self\"\n}}{{\n"
            ),
            4,
        ),
    ] {
        fs::write(dir.path().join("cue.mod").join(file), body).unwrap();
        for (args, prefix) in [
            (&["mod", "publish", "-n", VERSION][..], ""),
            (&["export"][..], "./"),
            (&["vet", "-c=false"][..], "./"),
        ] {
            assert_output(AssertOutputArgs {
                output: run_with_registry(dir.path(), "none", args),
                code: 1,
                stdout: "",
                stderr: &format!(
                    "invalid module file syntax: expected 'EOF', found '}}':\n    {prefix}cue.mod/{file}:{line}:1\n"
                ),
            });
        }
        if file == "local-module.cue" {
            fs::remove_file(dir.path().join("cue.mod").join(file)).unwrap();
        }
    }
}

#[test]
fn publish_reports_a_forbidden_token_response_as_an_http_error() {
    let dir = tempfile::tempdir().unwrap();
    let registry = MockRegistry::start();
    write_module(dir.path(), "self");
    registry.require_bearer_token("required");
    registry.deny_token_requests("no");

    assert_output(AssertOutputArgs {
        output: run(dir.path(), &registry, &["mod", "publish", VERSION]),
        code: 1,
        stdout: "",
        stderr: &format!(
            "cannot put module \"{MODULE}@{VERSION}\" to registry \"{}\": 403 Forbidden: no\n",
            registry.host()
        ),
    });
}

#[test]
fn publish_reports_an_oci_error_body_from_the_token_server_verbatim() {
    let dir = tempfile::tempdir().unwrap();
    let registry = MockRegistry::start();
    write_module(dir.path(), "self");
    registry.require_bearer_token("required");
    let body = r#"{"errors": [{"code": "UNAUTHORIZED", "message": "bad creds"}]}"#;
    registry.deny_token_requests(body);

    assert_output(AssertOutputArgs {
        output: run(dir.path(), &registry, &["mod", "publish", VERSION]),
        code: 1,
        stdout: "",
        stderr: &format!(
            "cannot put module \"{MODULE}@{VERSION}\" to registry \"{}\": 403 Forbidden: {body}\n",
            registry.host()
        ),
    });
}

#[test]
fn publish_reports_a_freshly_issued_token_rejection_as_forbidden() {
    let dir = tempfile::tempdir().unwrap();
    let registry = MockRegistry::start();
    write_module(dir.path(), "self");
    registry.require_bearer_token("required");
    registry.set_issued_token("rejected");

    assert_output(AssertOutputArgs {
        output: run(dir.path(), &registry, &["mod", "publish", VERSION]),
        code: 1,
        stdout: "",
        stderr: &format!(
            "cannot put module \"{MODULE}@{VERSION}\" to registry \"{}\": \
             403 Forbidden: unauthorized response with freshly acquired auth token\n",
            registry.host()
        ),
    });
}

#[test]
fn publish_requests_push_scope_then_empty_scope_after_an_unscoped_challenge() {
    let dir = tempfile::tempdir().unwrap();
    write_module(dir.path(), "self");
    let registry = MockRegistry::start();
    registry.require_bearer_token_for_push("required");
    registry.require_token_credentials(TokenCredential::basic("test", "secret"));

    assert_output(AssertOutputArgs {
        output: run(dir.path(), &registry, &["mod", "publish", VERSION]),
        code: 1,
        stdout: "",
        stderr: &format!(
            "cannot put module \"{MODULE}@{VERSION}\" to registry \"{}\": 401 Unauthorized: {{}}\n",
            registry.host()
        ),
    });
    let requests = registry.recorded_requests();
    let trace: Vec<_> = requests
        .iter()
        .map(|request| (request.method.as_str(), request.target.as_str()))
        .collect();
    assert_eq!(
        trace,
        [
            (
                "HEAD",
                "/v2/example.com/publish/blobs/sha256:44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a"
            ),
            ("POST", "/v2/example.com/publish/blobs/uploads/"),
            (
                "GET",
                "/token?scope=repository%3Aexample.com%2Fpublish%3Apush&service=mock"
            ),
            ("GET", "/token?scope=&service=mock"),
        ]
    );
    assert!(requests.iter().all(|request| request.accept.is_empty()));
}

#[test]
fn trailing_brace_in_a_cue_file_has_go_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("data.cue"),
        "package example\nvalue: 42\n}{\n",
    )
    .unwrap();

    for args in [&["export"][..], &["vet", "-c=false"][..]] {
        assert_output(AssertOutputArgs {
            output: run_with_registry(dir.path(), "none", args),
            code: 1,
            stdout: "",
            stderr: "expected 'EOF', found '}':\n    ./data.cue:3:1\n",
        });
    }
}
