//! Arguments that are not valid UTF-8 keep their bytes, as in cue v0.18.0: `%q` messages
//! escape them (`\xff`), other messages print them raw, and values written to files or
//! injected as tags become U+FFFD. Expected output captured from cue.
#![expect(
    clippy::unwrap_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]
#![cfg(unix)]

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::{Command, Output};

/// Argument list and expected output.
type Case<'a> = (&'a [&'a [u8]], &'a [u8]);

const MODULE: &str = "module: \"main.org@v0\"\nlanguage: version: \"v0.18.0\"\n";

fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("cue.mod")).unwrap();
    fs::write(dir.path().join("cue.mod/module.cue"), MODULE).unwrap();
    fs::write(
        dir.path().join("a.cue"),
        "package main\nx: string @tag(x)\n",
    )
    .unwrap();
    dir
}

fn rscue(dir: &Path, args: &[&[u8]]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rscue"))
        .current_dir(dir)
        .env("CUE_REGISTRY", "none")
        .env("CUE_CACHE_DIR", dir.join(".cache"))
        .args(args.iter().map(|arg| OsStr::from_bytes(arg)))
        .output()
        .unwrap()
}

struct AssertOutputArgs<'a0, 'a1, 'a2> {
    output: &'a0 Output,
    code: i32,
    stdout: &'a1 [u8],
    stderr: &'a2 [u8],
}

#[track_caller]
fn assert_output(
    AssertOutputArgs {
        output,
        code,
        stdout,
        stderr,
    }: AssertOutputArgs<'_, '_, '_>,
) {
    assert_eq!(
        (
            output.status.code(),
            output.stdout.escape_ascii().to_string(),
            output.stderr.escape_ascii().to_string()
        ),
        (
            Some(code),
            stdout.escape_ascii().to_string(),
            stderr.escape_ascii().to_string()
        )
    );
}

#[track_caller]
fn assert_failure_containing(output: &Output, message: &[u8]) {
    let stderr = output.stderr.escape_ascii().to_string();
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        output
            .stderr
            .windows(message.len())
            .any(|window| window == message),
        "{stderr} does not contain {}",
        message.escape_ascii()
    );
}

#[test]
fn invalid_arguments_report_their_bytes_as_cue_does() {
    let cases: &[Case] = &[
        (
            &[b"mod", b"edit", b"--source", b"\xff"],
            b"invalid argument \"\\xff\" for \"--source\" flag: unrecognized source kind \"\\xff\"\n",
        ),
        (
            &[b"mod", b"edit", b"--module", b"a.com/\xff"],
            b"invalid argument \"a.com/\\xff\" for \"--module\" flag: malformed module path \"a.com/\\xff\": invalid UTF-8\n",
        ),
        (
            &[b"mod", b"edit", b"--require", b"a.com@v0.1.\xff"],
            b"invalid argument \"a.com@v0.1.\\xff\" for \"--require\" flag: module version in \"a.com@v0.1.\\xff\" is not canonical\n",
        ),
        (
            &[b"mod", b"edit", b"--replace", b"a.com@v0=x.com/\xff"],
            b"invalid argument \"a.com@v0=x.com/\\xff\" for \"--replace\" flag: invalid replacement \"x.com/\\xff\": invalid replacement module path \"x.com/\\xff\": invalid UTF-8\n",
        ),
        (
            &[b"mod", b"edit", b"--drop-replace", b"\xff"],
            b"invalid argument \"\\xff\" for \"--drop-replace\" flag: path \"\\xff\" has no major version\n",
        ),
        (
            &[b"mod", b"edit", b"--drop-require", b"\xff"],
            b"invalid argument \"\\xff\" for \"--drop-require\" flag: malformed module path \"\\xff\": invalid UTF-8\n",
        ),
        (
            &[b"mod", b"edit", b"--language-version", b"\xff"],
            b"invalid argument \"\\xff\" for \"--language-version\" flag: language version \"\\xff\" is not canonical (must include major, minor and patch versions)\n",
        ),
        (
            &[b"mod", b"init", b"a.com/\xff"],
            b"malformed module path \"a.com/\\xff\": invalid UTF-8\n",
        ),
        (
            &[b"mod", b"get", b"a.com@\xff"],
            b"\"a.com@\\xff\" does not specify a valid semantic version\n",
        ),
        (
            &[b"mod", b"tidy", b"\xff"],
            b"accepts 0 arg(s), received 1\n",
        ),
        (
            &[b"mod", b"resolve", b"a.com/\xff"],
            b"invalid module path: invalid UTF-8\n",
        ),
        (
            &[b"mod", b"publish", b"\xff"],
            b"invalid publish version \"\\xff\"; must be valid semantic version (see http://semver.org)\n",
        ),
        (
            &[b"mod", b"mirror", b"a.com/\xff"],
            b"no versions found for module a.com/\xff\n",
        ),
        (
            &[b"mod", b"\xff"],
            b"mod must be run as one of its subcommands: unknown subcommand \"\\xff\"\nRun 'cue help mod' for known subcommands.\n",
        ),
        (
            &[b"vet", b"\xff"],
            b"cannot determine package name for \"\\xff\"; set it explicitly with ':'\nstandard library import path \"\\xff\" cannot be imported as a CUE package\n",
        ),
    ];
    for (args, stderr) in cases {
        let dir = workspace();
        let output = rscue(dir.path(), args);
        assert_output(AssertOutputArgs {
            output: &output,
            code: 1,
            stdout: b"",
            stderr,
        });
        assert_eq!(
            fs::read_to_string(dir.path().join("cue.mod/module.cue")).unwrap(),
            MODULE
        );
    }
}

#[test]
fn invalid_arguments_keep_their_bytes_where_rscue_words_the_error_differently() {
    let dir = workspace();
    // Go quotes the registry with %q.
    assert_failure_containing(
        &rscue(dir.path(), &[b"login", b"\xff"]),
        b"invalid registry \"\\xff\": invalid host name \"\\xff\" in registry",
    );
    // An expression is lexed from its bytes.
    assert_failure_containing(
        &rscue(dir.path(), &[b"export", b"-e", b"\"a\xff\""]),
        b"illegal UTF-8 encoding",
    );
    // Paths keep their raw bytes.
    assert_failure_containing(&rscue(dir.path(), &[b"export", b"./\xff"]), b"\xff");
    assert_failure_containing(&rscue(dir.path(), &[b"-C", b"\xff", b"export"]), b"\xff");
}

#[test]
fn invalid_bytes_become_replacement_characters_in_values() {
    // A replacement path is written as valid UTF-8, one U+FFFD for each run of bad bytes.
    let dir = workspace();
    let output = rscue(
        dir.path(),
        &[b"mod", b"edit", b"--replace", b"a.com@v0=./d\xff\xff"],
    );
    assert_output(AssertOutputArgs {
        output: &output,
        code: 0,
        stdout: b"",
        stderr: b"",
    });
    assert_eq!(
        fs::read_to_string(dir.path().join("cue.mod/local-module.cue")).unwrap(),
        "deps: \"a.com@v0\": replaceWith: \"./d\u{fffd}\"\n"
    );

    // A tag value becomes one U+FFFD for each bad byte.
    let output = rscue(dir.path(), &[b"export", b"-t", b"x=a\xff\xffb"]);
    assert_output(AssertOutputArgs {
        output: &output,
        code: 0,
        stdout: "{\n    \"x\": \"a\u{fffd}\u{fffd}b\"\n}\n".as_bytes(),
        stderr: b"",
    });
}
