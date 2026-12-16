//! Source files are decoded as cue v0.18.0's `internal/encoding` does: a UTF-8 or UTF-16
//! byte order mark selects the encoding, and invalid UTF-8 becomes U+FFFD. Expected
//! output captured from cue.
#![expect(
    clippy::unwrap_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

const MODULE: &str = "module: \"x.example@v0\"\nlanguage: version: \"v0.18.0\"\n";
const PACKAGE: &str = "package x\n\na: 1\ns: \"héllo\"\n";
const PACKAGE_JSON: &str = "{\n    \"a\": 1,\n    \"s\": \"héllo\"\n}\n";

fn utf16le(text: &str) -> Vec<u8> {
    let mut bytes = vec![0xff, 0xfe];
    bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
    bytes
}

fn utf16be(text: &str) -> Vec<u8> {
    let mut bytes = vec![0xfe, 0xff];
    bytes.extend(text.encode_utf16().flat_map(u16::to_be_bytes));
    bytes
}

fn workspace(files: &[(&str, &[u8])]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (path, data) in files {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }
    dir
}

fn rscue(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rscue"))
        .current_dir(dir)
        .env("CUE_REGISTRY", "none")
        .env("CUE_CACHE_DIR", dir.join(".cache"))
        .args(args)
        .output()
        .unwrap()
}

#[track_caller]
#[expect(
    clippy::needless_pass_by_value,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn assert_stdout(output: Output, stdout: &str) {
    assert_eq!(
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stdout).into_owned()
        ),
        (Some(0), stdout.to_owned()),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[track_caller]
#[expect(
    clippy::needless_pass_by_value,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn assert_failure_containing(output: Output, message: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains(message), "{stderr}");
}

#[test]
fn utf16_module_files_are_read_by_every_command() {
    for module in [utf16le(MODULE), utf16be(MODULE)] {
        let files: [(&str, &[u8]); 2] = [
            ("cue.mod/module.cue", &module),
            ("x.cue", PACKAGE.as_bytes()),
        ];

        assert_stdout(rscue(workspace(&files).path(), &["export"]), PACKAGE_JSON);
        assert_stdout(rscue(workspace(&files).path(), &["vet"]), "");
        assert_stdout(
            rscue(workspace(&files).path(), &["mod", "tidy", "--check"]),
            "",
        );

        // mod tidy rewrites the file as formatted UTF-8.
        let dir = workspace(&files);
        assert_stdout(rscue(dir.path(), &["mod", "tidy"]), "");
        assert_eq!(
            fs::read_to_string(dir.path().join("cue.mod/module.cue")).unwrap(),
            MODULE
        );

        assert_failure_containing(
            rscue(
                workspace(&files).path(),
                &["mod", "get", "a.example@v0.1.0"],
            ),
            "cannot determine new module graph: module a.example@v0.1.0 not found",
        );
        assert_failure_containing(
            rscue(
                workspace(&files).path(),
                &["mod", "publish", "v0.1.0", "--dry-run"],
            ),
            "publishing a module requires a source field in cue.mod/module.cue",
        );
    }

    let local = utf16le("deps: \"a.example@v0\": replaceWith: \"./a\"\n");
    let files: [(&str, &[u8]); 3] = [
        ("cue.mod/module.cue", MODULE.as_bytes()),
        ("cue.mod/local-module.cue", &local),
        ("x.cue", PACKAGE.as_bytes()),
    ];
    assert_stdout(rscue(workspace(&files).path(), &["export"]), PACKAGE_JSON);
}

#[test]
fn utf16_and_bom_cue_files_are_decoded() {
    for package in [
        utf16le(PACKAGE),
        utf16be(PACKAGE),
        [b"\xef\xbb\xbf", PACKAGE.as_bytes()].concat(),
    ] {
        let files: [(&str, &[u8]); 2] = [
            ("cue.mod/module.cue", MODULE.as_bytes()),
            ("x.cue", &package),
        ];
        assert_stdout(rscue(workspace(&files).path(), &["export"]), PACKAGE_JSON);
        assert_stdout(
            rscue(workspace(&files).path(), &["eval"]),
            "a: 1\ns: \"héllo\"\n",
        );
    }

    let file = utf16le("a: 1\n");
    let dir = workspace(&[("f.cue", &file)]);
    assert_stdout(
        rscue(dir.path(), &["export", "f.cue"]),
        "{\n    \"a\": 1\n}\n",
    );
}

#[test]
fn invalid_utf8_becomes_the_replacement_character() {
    let module = ("cue.mod/module.cue", MODULE.as_bytes());

    let dir = workspace(&[module, ("x.cue", b"package x\n\ns: \"a\xffb\"\n")]);
    assert_stdout(
        rscue(dir.path(), &["export"]),
        "{\n    \"s\": \"a\u{fffd}b\"\n}\n",
    );

    let dir = workspace(&[module, ("x.cue", b"package x\n\n// \xff\na: 1\n")]);
    assert_stdout(rscue(dir.path(), &["export"]), "{\n    \"a\": 1\n}\n");

    // An unpaired UTF-16 surrogate decodes to U+FFFD as well.
    let mut lone = utf16le("package x\n\ns: \"");
    lone.extend([0x00, 0xd8]);
    lone.extend(&utf16le("\"\n")[2..]);
    let dir = workspace(&[module, ("x.cue", &lone)]);
    assert_stdout(
        rscue(dir.path(), &["export"]),
        "{\n    \"s\": \"\u{fffd}\"\n}\n",
    );

    let dir = workspace(&[module, ("x.cue", b"package x\n\na\xff: 1\n")]);
    assert_failure_containing(rscue(dir.path(), &["export"]), "illegal character U+FFFD");
}

#[test]
fn utf16_and_invalid_utf8_data_files_are_decoded() {
    let json = utf16le("{\"a\": 1, \"s\": \"h\u{e9}\"}\n");
    let yaml = utf16le("a: 1\ns: h\u{e9}\n");
    let want = "{\n    \"a\": 1,\n    \"s\": \"h\u{e9}\"\n}\n";

    assert_stdout(
        rscue(
            workspace(&[("d.json", &json)]).path(),
            &["export", "d.json"],
        ),
        want,
    );
    assert_stdout(
        rscue(
            workspace(&[("d.yaml", &yaml)]).path(),
            &["export", "d.yaml"],
        ),
        want,
    );
    assert_stdout(
        rscue(
            workspace(&[("d.json", b"{\"s\": \"a\xffb\"}\n")]).path(),
            &["export", "d.json"],
        ),
        "{\n    \"s\": \"a\u{fffd}b\"\n}\n",
    );

    let data = utf16le("a: 1\n");
    let dir = workspace(&[("s.cue", b"a: int\n"), ("d.yaml", &data)]);
    assert_stdout(rscue(dir.path(), &["vet", "s.cue", "d.yaml"]), "");

    // JSON Lines decode too: the two values then conflict, as in cue.
    let lines = utf16le("{\"a\": 1}\n{\"a\": 2}\n");
    let dir = workspace(&[("d.jsonl", &lines)]);
    assert_failure_containing(
        rscue(dir.path(), &["export", "d.jsonl"]),
        "conflicting values",
    );
}
