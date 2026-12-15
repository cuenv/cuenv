//! `rscue mod fix` and `rscue mod edit` errors and edge cases. Expected output
//! captured from cue v0.18.0; Go's own scripts are run by go_scripts.rs.
#![expect(
    clippy::unwrap_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn module_dir(module: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("cue.mod")).unwrap();
    fs::write(dir.path().join("cue.mod/module.cue"), module).unwrap();
    dir
}

fn rscue(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rscue"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap()
}

fn assert_failure(output: Output, stderr: &str) {
    assert_eq!(
        (
            output.status.code(),
            String::from_utf8(output.stdout).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        ),
        (Some(1), String::new(), stderr.to_owned())
    );
}

fn module_file(dir: &Path) -> String {
    fs::read_to_string(dir.join("cue.mod/module.cue")).unwrap()
}

#[test]
fn fix_reports_non_data_legacy_files_with_positions() {
    let cases = [
        (
            "x: y\ny: 1\n",
            "invalid module file syntax: references not allowed in data mode:\n    ./cue.mod/module.cue:2:4\n",
        ),
        (
            "x: int\n",
            "invalid module file syntax: references not allowed in data mode:\n    ./cue.mod/module.cue:2:4\n",
        ),
        (
            "x: 1 + 2\n",
            "invalid module file syntax: expressions not allowed in data mode:\n    ./cue.mod/module.cue:2:4\n",
        ),
        (
            "#def: 5\n",
            "invalid module file syntax: definitions not allowed in data mode:\n    ./cue.mod/module.cue:2:1\n",
        ),
        (
            "x: 1\nx: 2\n",
            concat!(
                "x: invalid module file syntax: conflicting values 2 and 1:\n",
                "    ./cue.mod/module.cue:2:4\n",
                "    ./cue.mod/module.cue:3:4\n",
            ),
        ),
    ];
    for (legacy, stderr) in cases {
        let original = format!("module: \"foo.com\"\n{legacy}");
        let dir = module_dir(&original);

        assert_failure(rscue(dir.path(), &["mod", "fix"]), stderr);
        assert_eq!(module_file(dir.path()), original);
    }
}

#[test]
fn fix_moves_legacy_fields_and_is_idempotent() {
    let dir = module_dir("module: \"foo.com\"\nfoo: \"bar\"\n");
    let want = "module: \"foo.com\"\nlanguage: version: \"v0.9.0\"\ncustom: legacy: foo: \"bar\"\n";

    for _ in 0..2 {
        let output = rscue(dir.path(), &["mod", "fix"]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(module_file(dir.path()), want);
    }
}

#[test]
fn edit_rejects_invalid_flags_before_reading_the_module() {
    let cases = [
        (
            ["--require", "foo.bar@v0"],
            "invalid argument \"foo.bar@v0\" for \"--require\" flag: module version in \"foo.bar@v0\" is not canonical\n",
        ),
        (
            ["--drop-require", "bad!"],
            "invalid argument \"bad!\" for \"--drop-require\" flag: malformed module path \"bad!\": invalid char '!'\n",
        ),
        (
            ["--module", "Bad.org"],
            "invalid argument \"Bad.org\" for \"--module\" flag: malformed module path \"Bad.org\": invalid char 'B'\n",
        ),
        (
            ["--source", "bogus"],
            "invalid argument \"bogus\" for \"--source\" flag: unrecognized source kind \"bogus\"\n",
        ),
        (
            ["--replace", "nobar"],
            "invalid argument \"nobar\" for \"--replace\" flag: invalid replace \"nobar\": missing '=' (want path@majorversion=replacement)\n",
        ),
        (
            ["--replace", "example.com/dep=./x"],
            "invalid argument \"example.com/dep=./x\" for \"--replace\" flag: path \"example.com/dep\" has no major version\n",
        ),
        (
            ["--replace", "example.com/dep@v0=bad"],
            "invalid argument \"example.com/dep@v0=bad\" for \"--replace\" flag: invalid replacement \"bad\": invalid replacement module path \"bad\": missing dot in first path element\n",
        ),
        (
            ["--drop-replace", "example.com/dep"],
            "invalid argument \"example.com/dep\" for \"--drop-replace\" flag: path \"example.com/dep\" has no major version\n",
        ),
    ];
    // No module root: flag errors come first, as in cobra.
    let dir = tempfile::tempdir().unwrap();
    for (args, stderr) in cases {
        let mut command = vec!["mod", "edit"];
        command.extend(args);
        assert_failure(rscue(dir.path(), &command), stderr);
    }
    assert_failure(
        rscue(dir.path(), &["mod", "edit", "--drop-source=false"]),
        "invalid argument \"false\" for \"--drop-source\" flag: cannot set --drop-source to false\n",
    );
}

#[test]
fn fix_and_edit_need_a_module_root_and_no_arguments() {
    let empty = tempfile::tempdir().unwrap();
    assert_failure(
        rscue(empty.path(), &["mod", "fix"]),
        "module root not found\n",
    );
    assert_failure(
        rscue(empty.path(), &["mod", "edit", "--drop-source"]),
        "module root not found\n",
    );

    let dir = module_dir("module: \"main.org@v0\"\nlanguage: version: \"v0.9.0\"\n");
    assert_failure(
        rscue(dir.path(), &["mod", "fix", "extra"]),
        "accepts 0 arg(s), received 1\n",
    );
    assert_failure(
        rscue(dir.path(), &["mod", "edit", "extra"]),
        "accepts 0 arg(s), received 1\n",
    );
}

#[test]
fn edit_validates_the_edited_module_file() {
    let dir = module_dir("module: \"main.org@v0\"\nlanguage: version: \"v0.8.0\"\n");
    assert_failure(
        rscue(dir.path(), &["mod", "edit", "--source", "self"]),
        "invalid module file: source: not allowed at this language version; need at least v0.9.0-alpha.0\n",
    );

    let dir = module_dir("module: \"main.org@v0\"\n");
    assert_failure(
        rscue(dir.path(), &["mod", "edit", "--source", "self"]),
        "no language version declared in module.cue\n",
    );
}

#[test]
fn edit_without_flags_formats_the_module_file() {
    let dir = module_dir("language: version: \"v0.9.0\"\nmodule:   \"main.org@v0\"\n");

    let output = rscue(dir.path(), &["mod", "edit"]);

    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        module_file(dir.path()),
        "module: \"main.org@v0\"\nlanguage: version: \"v0.9.0\"\n"
    );
}

#[test]
fn edit_finds_the_module_root_from_a_subdirectory() {
    let dir = module_dir("module: \"main.org@v0\"\nlanguage: version: \"v0.9.0\"\n");
    fs::create_dir(dir.path().join("sub")).unwrap();

    let output = rscue(
        &dir.path().join("sub"),
        &["mod", "edit", "--source", "self"],
    );

    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        module_file(dir.path()),
        "module: \"main.org@v0\"\nlanguage: version: \"v0.9.0\"\nsource: kind:      \"self\"\n"
    );
}

#[test]
fn replace_reports_the_language_version_gate_before_other_dependency_errors() {
    let module = concat!(
        "module: \"main.org@v0\"\n",
        "language: version: \"v0.9.0\"\n",
        "deps: \"b.example@v1\": v: \"v1.2.0\"\n",
    );
    let gate = "invalid module file: deps.\"z.example@v1\".replaceWith: not allowed at this language version; need at least v0.17.0\n";
    let args = ["mod", "edit", "--replace", "z.example@v1=./z"];

    let dir = module_dir(module);
    assert_failure(rscue(dir.path(), &args), gate);
    assert!(!dir.path().join("cue.mod/local-module.cue").exists());

    // The gate also wins when reading an existing local-module.cue.
    let dir = module_dir(module);
    let local = "deps: \"a.example@v1\": {}\ndeps: \"z.example@v1\": replaceWith: \"./z\"\n";
    fs::write(dir.path().join("cue.mod/local-module.cue"), local).unwrap();
    assert_failure(
        rscue(
            dir.path(),
            &["mod", "edit", "--drop-replace", "z.example@v1"],
        ),
        gate,
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("cue.mod/local-module.cue")).unwrap(),
        local
    );
}

#[test]
fn invalid_source_below_its_language_version_reports_the_conflict_with_the_gate() {
    let old = "module: \"example.com/a@v0\"\nlanguage: version: \"v0.8.0\"\n";

    let dir = module_dir(&format!("{old}source: 123\n"));
    assert_failure(
        rscue(dir.path(), &["mod", "edit"]),
        concat!(
            "source: conflicting values 123 and {kind!:(\"self\"|\"git\")} (mismatched types int and struct):\n",
            "    ./cue.mod/module.cue:3:9\n",
            "    cuelang.org/go/mod/modfile/schema.cue:83:12\n",
            "    cuelang.org/go/mod/modfile/schema.cue:155:11\n",
            "source: not allowed at this language version; need at least v0.9.0-alpha.0:\n",
            "    cuelang.org/go/mod/modfile/schema.cue:50:18\n",
        ),
    );

    // The kind conflict also outranks an unknown field under the gate.
    let dir = module_dir(&format!("{old}source: {{kind: \"bogus\", extra: 1}}\n"));
    assert_failure(
        rscue(dir.path(), &["mod", "edit"]),
        concat!(
            "source.kind: 2 errors in empty disjunction:\n",
            "source.kind: conflicting values \"git\" and \"bogus\":\n",
            "    ./cue.mod/module.cue:3:16\n",
            "    cuelang.org/go/mod/modfile/schema.cue:83:12\n",
            "    cuelang.org/go/mod/modfile/schema.cue:166:19\n",
            "source.kind: conflicting values \"self\" and \"bogus\":\n",
            "    ./cue.mod/module.cue:3:16\n",
            "    cuelang.org/go/mod/modfile/schema.cue:83:12\n",
            "    cuelang.org/go/mod/modfile/schema.cue:166:10\n",
            "source: not allowed at this language version; need at least v0.9.0-alpha.0:\n",
            "    cuelang.org/go/mod/modfile/schema.cue:50:18\n",
        ),
    );

    // An invalid source is not a pure gate, so a later replaceWith gate wins.
    let dir = module_dir(&format!(
        "{old}source: 123\ndeps: \"a.b@v0\": {{ v: \"v0.1.0\", replaceWith: \"./a\" }}\n"
    ));
    assert_failure(
        rscue(dir.path(), &["mod", "edit"]),
        "invalid module file: deps.\"a.b@v0\".replaceWith: not allowed at this language version; need at least v0.17.0\n",
    );
}

#[test]
fn empty_local_language_version_lists_the_absolute_file_position_first() {
    let dir = module_dir(concat!(
        "module: \"example.com/a@v0\"\n",
        "language: version: \"v0.17.0\"\n",
        "deps: \"d.example@v0\": v: \"v0.1.0\"\n",
    ));
    fs::write(
        dir.path().join("cue.mod/local-module.cue"),
        "language: version: \"\"\ndeps: \"d.example@v0\": replaceWith: \"./d\"\n",
    )
    .unwrap();

    assert_failure(
        rscue(
            dir.path(),
            &["mod", "edit", "--replace", "c.example@v0=./c"],
        ),
        concat!(
            "language.version: invalid module file value: conflicting values \"v0.17.0\" and \"\":\n",
            "    ./cue.mod/local-module.cue:1:20\n",
            "    1:20\n",
        ),
    );
}

const MODULE_V17: &str = concat!(
    "module: \"main.org@v0\"\n",
    "language: version: \"v0.17.0\"\n",
    "deps: \"a.example@v0\": v: \"v0.1.0\"\n",
);

fn local_module_file(dir: &Path) -> Option<String> {
    fs::read_to_string(dir.join("cue.mod/local-module.cue")).ok()
}

#[test]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn module_edits_are_written_before_the_local_module_file_is_checked() {
    let cases = [
        (
            ["--module", "other.org@v0", "--replace", "b.example@v0=./b"],
            "module: \"main.org@v0\"\ndeps: \"a.example@v0\": replaceWith: \"./a\"\n",
            "module: \"other.org@v0\"\nlanguage: version: \"v0.17.0\"\ndeps: \"a.example@v0\": v: \"v0.1.0\"\n",
            "module path \"main.org@v0\" in {local} does not match module path \"other.org@v0\" in module.cue\n",
        ),
        (
            [
                "--drop-require",
                "a.example@v0",
                "--replace",
                "c.example@v0=./c",
            ],
            "deps: \"a.example@v0\": {}\ndeps: \"b.example@v0\": replaceWith: \"./b\"\n",
            "module: \"main.org@v0\"\nlanguage: version: \"v0.17.0\"\n",
            "dependency \"a.example@v0\" in {local} has no version and is not present in module.cue\n",
        ),
    ];
    for (flags, local, module, stderr) in cases {
        let dir = module_dir(MODULE_V17);
        let local_path = dir.path().join("cue.mod/local-module.cue");
        fs::write(&local_path, local).unwrap();
        let mut args = vec!["mod", "edit"];
        args.extend(flags);

        let local_display = local_path.canonicalize().unwrap().display().to_string();
        assert_failure(
            rscue(dir.path(), &args),
            &stderr.replace("{local}", &local_display),
        );
        assert_eq!(module_file(dir.path()), module);
        assert_eq!(local_module_file(dir.path()).as_deref(), Some(local));
    }
}

#[test]
fn raising_the_language_version_allows_a_replace_in_the_same_run() {
    let dir = module_dir(concat!(
        "module: \"main.org@v0\"\n",
        "language: version: \"v0.9.0\"\n",
        "deps: \"a.example@v0\": v: \"v0.1.0\"\n",
    ));

    let output = rscue(
        dir.path(),
        &[
            "mod",
            "edit",
            "--language-version",
            "v0.17.0",
            "--replace",
            "a.example@v0=./a",
        ],
    );

    assert!(output.status.success(), "{output:?}");
    assert_eq!(module_file(dir.path()), MODULE_V17);
    assert_eq!(
        local_module_file(dir.path()).as_deref(),
        Some("deps: \"a.example@v0\": replaceWith: \"./a\"\n")
    );
}

#[test]
fn fix_flattens_an_invalid_generated_file_error_as_go_wraps_it() {
    let dir = module_dir(concat!(
        "module: \"a.com\"\n",
        "language: version: \"v0.18.0\"\n",
        "deps: \"b.com@v1\": {replaceWith: \"./x\"}\n",
    ));

    assert_failure(
        rscue(dir.path(), &["mod", "fix"]),
        "internal error: invalid module.cue file generated: deps.\"b.com@v1\".v: 2 errors in empty disjunction: (and 2 more errors)\n",
    );
}

#[cfg(unix)]
#[test]
fn edit_removes_a_dangling_local_module_symlink_when_no_replacement_remains() {
    let dir = module_dir("module: \"a.com@v1\"\nlanguage: version: \"v0.18.0\"\n");
    let local = dir.path().join("cue.mod/local-module.cue");
    std::os::unix::fs::symlink("/nonexistent", &local).unwrap();

    let output = rscue(dir.path(), &["mod", "edit", "--drop-replace", "a.com@v1"]);

    assert!(output.status.success(), "{output:?}");
    assert!(fs::symlink_metadata(&local).is_err());
}

/// `cue help mod [command]` output, captured from cue v0.18.0 in testdata/help_mod.
fn help_fixture(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/testdata/help_mod");
    fs::read_to_string(path.join(format!("{name}.txt"))).unwrap()
}

#[test]
fn help_mod_prints_each_command_help_without_the_help_flag() {
    let dir = tempfile::tempdir().unwrap();
    let topics = [
        ("mod", vec!["help", "mod"]),
        ("edit", vec!["help", "mod", "edit"]),
        ("fix", vec!["help", "mod", "fix"]),
        ("get", vec!["help", "mod", "get"]),
        ("init", vec!["help", "mod", "init"]),
        ("mirror", vec!["help", "mod", "mirror"]),
        ("publish", vec!["help", "mod", "publish"]),
        ("resolve", vec!["help", "mod", "resolve"]),
        ("tidy", vec!["help", "mod", "tidy"]),
        ("help", vec!["help", "mod", "edit", "-h"]),
    ];
    for (fixture, args) in topics {
        let output = rscue(dir.path(), &args);
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            help_fixture(fixture),
            "{args:?}"
        );
    }
}

#[test]
fn help_mod_reports_unknown_topics_and_bad_flags_as_cobra_does() {
    let dir = tempfile::tempdir().unwrap();
    let usage = |fixture: &str| {
        let help = help_fixture(fixture);
        help[help.find("\nUsage:").unwrap()..].to_owned()
    };
    // Cobra prints the nearest command's usage, which for `mod` omits the -h flag section.
    let mod_usage = usage("mod");

    assert_failure(
        rscue(dir.path(), &["help", "mod", "nosuch"]),
        &format!("Unknown help topic: mod nosuch{mod_usage}"),
    );
    assert_failure(
        rscue(dir.path(), &["help", "mod", "init", "x"]),
        &format!("Unknown help topic: mod init x{}", usage("init")),
    );
    assert_failure(
        rscue(dir.path(), &["help", "mod", "edit", "--source=git"]),
        "unknown flag: --source\n",
    );
    assert_failure(
        rscue(dir.path(), &["help", "mod", "edit", "-C", "x"]),
        "invalid argument \"x\" for \"-C, --chdir\" flag: must be the first argument\n",
    );
}

#[test]
fn fix_rejects_number_literals_outside_the_decimal_exponent_range() {
    // Go's apd limits: each written exponent and the adjusted exponent within
    // ±100000, and the last digit's exponent at least -100000; zero is exempt.
    for literal in [
        "1e100001",
        "1e-100001",
        "10e100000",
        "0.1e100001",
        "1.5e-100000",
    ] {
        let original = format!("module: \"foo.com\"\nx: {literal}\n");
        let dir = module_dir(&original);

        assert_failure(
            rscue(dir.path(), &["mod", "fix"]),
            &format!(
                "x: invalid module file syntax: error converting number to decimal: exponent out of range in number \"{literal}\":\n    ./cue.mod/module.cue:2:4\n"
            ),
        );
        assert_eq!(module_file(dir.path()), original);
    }
    for literal in ["1e100000", "1e-100000", "0e100001", "123e99998"] {
        let dir = module_dir(&format!("module: \"foo.com\"\nx: {literal}\n"));
        let output = rscue(dir.path(), &["mod", "fix"]);
        assert!(output.status.success(), "{literal}: {output:?}");
    }
}
