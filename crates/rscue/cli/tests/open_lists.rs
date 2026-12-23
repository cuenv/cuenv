//! Open lists export as their elements, as in stock CUE v0.18.0.
//!
//! The expectations were recorded with stock `cue export` and `cue vet -c`, so this test needs
//! no `cue` executable.
#![expect(
    clippy::expect_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

fn rscue(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rscue"))
        .args(args)
        .current_dir(dir)
        .output()
        .expect("failed to execute rscue")
}

fn fixture(source: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join("cue.mod")).expect("cue.mod");
    std::fs::write(
        dir.path().join("cue.mod/module.cue"),
        "module: \"example.com/openlists\"\nlanguage: version: \"v0.18.0\"\n",
    )
    .expect("module.cue");
    std::fs::write(dir.path().join("t.cue"), format!("package t\n\n{source}\n")).expect("t.cue");
    dir
}

/// `Some(json)` when stock CUE exports the source (and `vet -c` passes), `None` when it rejects it.
const CASES: &[(&str, &str, Option<&str>)] = &[
    (
        "prefix",
        r#"x: args: ["a", ...string]"#,
        Some(r#"{"x":{"args":["a"]}}"#),
    ),
    ("empty", "y: [...int]", Some(r#"{"y":[]}"#)),
    ("bare ellipsis", "z: {l: [...]}", Some(r#"{"z":{"l":[]}}"#)),
    (
        "nested",
        r#"a: [[...int], ["b", ...string]]"#,
        Some(r#"{"a":[[],["b"]]}"#),
    ),
    (
        "definition filled",
        "#T: {args: [...string]}\nx: #T & {args: [\"build\"]}",
        Some(r#"{"x":{"args":["build"]}}"#),
    ),
    (
        "definition unfilled",
        "#T: {args: [...string]}\nx: #T",
        Some(r#"{"x":{"args":[]}}"#),
    ),
    (
        "closed by unification",
        "x: [...int] & [1, 2]",
        Some(r#"{"x":[1,2]}"#),
    ),
    ("tail bound", "x: [1, ...>3]", Some(r#"{"x":[1]}"#)),
    (
        "default arm",
        "x: *[...int] | [string]",
        Some(r#"{"x":[]}"#),
    ),
    (
        "comprehension prefix",
        "x: [for i in [1, 2] {i}, ...int]",
        Some(r#"{"x":[1,2]}"#),
    ),
    // An incomplete element is still an error.
    ("incomplete element", "x: [string, ...string]", None),
    ("incomplete elements", "x: [...int] & [_, _]", None),
];

#[test]
fn open_lists_export_like_stock_cue() {
    for &(name, source, expected) in CASES {
        let dir = fixture(source);
        let export = rscue(dir.path(), &["export", "--compact", "."]);
        let vet = rscue(dir.path(), &["vet", "-c", "."]);
        if let Some(json_text) = expected {
            assert!(
                export.status.success(),
                "{name}: export failed: {}",
                String::from_utf8_lossy(&export.stderr)
            );
            let got: Value = serde_json::from_slice(&export.stdout).expect("JSON");
            let want: Value = serde_json::from_str(json_text).expect("expected JSON");
            assert_eq!(got, want, "{name}");
            assert!(
                vet.status.success(),
                "{name}: vet -c failed: {}",
                String::from_utf8_lossy(&vet.stderr)
            );
        } else {
            assert!(!export.status.success(), "{name}: export accepted");
            assert!(!vet.status.success(), "{name}: vet -c accepted");
        }
    }
}
