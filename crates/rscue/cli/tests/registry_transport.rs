//! Tests.
#![expect(
    clippy::unwrap_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]
use std::fs;
use std::process::Command;

const MAIN: &str = "module: \"example.com/main@v0\"\nlanguage: version: \"v0.18.0\"\n";

fn assert_registry_failure(registry: &str, query: &str, expected: &[&str]) {
    let dir = tempfile::tempdir().unwrap();
    let module = dir.path().join("cue.mod/module.cue");
    fs::create_dir(module.parent().unwrap()).unwrap();
    fs::write(&module, MAIN).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_rscue"))
        .current_dir(dir.path())
        .env("CUE_CACHE_DIR", dir.path().join("cache"))
        .env("CUE_CONFIG_DIR", dir.path().join("config"))
        .env("CUE_REGISTRY", format!("{registry}+insecure"))
        .env("NO_PROXY", "*")
        .args(["mod", "get", query])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, [] as [u8; 0]);
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(expected.contains(&stderr.as_str()), "{stderr}");
    assert_eq!(fs::read_to_string(module).unwrap(), MAIN);
}

#[test]
fn get_reports_an_unresolvable_registry_host() {
    const PREFIX: &str = concat!(
        "module example.com/dep in registry \"nonexistent.invalid:1\": ",
        "cannot do HTTP request: Get ",
        "\"http://nonexistent.invalid:1/v2/example.com/dep/tags/list?n=1000\": ",
        "dial tcp: lookup nonexistent.invalid: ",
    );
    // A sandbox without a resolver cannot tell that the host does not exist.
    assert_registry_failure(
        "nonexistent.invalid:1",
        "example.com/dep@latest",
        &[
            &format!("{PREFIX}no such host\n"),
            &format!("{PREFIX}Temporary failure in name resolution\n"),
        ],
    );
}

#[test]
fn get_reports_a_refused_registry_connection() {
    assert_registry_failure(
        "127.0.0.1:1",
        "example.com/dep@v0.1.0",
        &[concat!(
            "cannot determine new module graph: module example.com/dep@v0.1.0 ",
            "in registry \"127.0.0.1:1\": cannot do HTTP request: Get ",
            "\"http://127.0.0.1:1/v2/example.com/dep/manifests/v0.1.0\": ",
            "dial tcp 127.0.0.1:1: connect: connection refused\n",
        )],
    );
}
