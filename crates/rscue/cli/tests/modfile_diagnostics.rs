//! Module metadata and byte-literal parity recorded from Go CUE v0.18.0.
#![expect(
    clippy::unwrap_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]
use std::path::Path;
use std::process::{Command, Output};

const MODULE: &str = "module: \"test.example/root\"\nlanguage: version: \"v0.18.0\"\n";

fn fixture(contents: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("cue.mod")).unwrap();
    std::fs::write(dir.path().join("cue.mod/module.cue"), contents).unwrap();
    std::fs::write(dir.path().join("main.cue"), "package example\nx: 1\n").unwrap();
    dir
}

fn cue(dir: &Path, args: &[&str]) -> Output {
    let cache = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_rscue"))
        .args(args)
        .current_dir(dir)
        .env("CUE_REGISTRY", "r.example")
        .env("CUE_CONFIG_DIR", dir.join(".config"))
        .env("CUE_CACHE_DIR", cache.path())
        .output()
        .unwrap()
}

fn assert_failure(output: Output, expected: &str) {
    assert!(output.stdout.is_empty(), "{output:?}");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(String::from_utf8(output.stderr).unwrap(), expected);
}

#[test]
fn readers_reject_list_ellipsis_in_custom_data() {
    let contents = format!("{MODULE}custom: a: {{l: [1, ...]}}\n");
    let dir = fixture(&contents);
    let sub = dir.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    std::fs::write(sub.join("main.cue"), "package sub\nx: 1\n").unwrap();
    let cases: &[(&Path, &[&str], &str)] = &[
        (dir.path(), &["mod", "tidy"], "cue.mod/module.cue"),
        (dir.path(), &["mod", "resolve"], "./cue.mod/module.cue"),
        (&sub, &["mod", "resolve", "--deps"], "../cue.mod/module.cue"),
        (dir.path(), &["export", "."], "./cue.mod/module.cue"),
    ];
    for (cwd, args, path) in cases {
        let expected = format!(
            "invalid module file syntax: ellipsis not allowed in data mode:\n    {path}:3:20\n"
        );
        assert_failure(cue(cwd, args), &expected);
    }
    assert_eq!(
        std::fs::read_to_string(dir.path().join("cue.mod/module.cue")).unwrap(),
        contents
    );
}

#[test]
fn tidy_reports_local_module_syntax_and_schema_errors() {
    let dir = fixture(MODULE);
    for (local, expected) in [
        (
            "deps: {\n",
            "invalid module file syntax: expected '}', found 'EOF':\n    cue.mod/local-module.cue:1:9\n",
        ),
        (
            "deps: false\n",
            "deps: conflicting values false and {[#Module]:#Dep} (mismatched types bool and struct):\n    cue.mod/local-module.cue:1:7\n    cuelang.org/go/mod/modfile/schema.cue:89:10\n",
        ),
    ] {
        std::fs::write(dir.path().join("cue.mod/local-module.cue"), local).unwrap();
        assert_failure(cue(dir.path(), &["mod", "tidy"]), expected);
    }
}

#[test]
fn tidy_preserves_raw_bytes_in_custom_data() {
    let contents = format!("{MODULE}custom: a: b: 'ab\\x00\\xff'\n");
    let dir = fixture(&contents);
    let output = cue(dir.path(), &["mod", "tidy"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, [] as [u8; 0]);
    assert_eq!(output.stderr, [] as [u8; 0]);
    assert_eq!(
        std::fs::read(dir.path().join("cue.mod/module.cue")).unwrap(),
        contents.as_bytes()
    );
}
