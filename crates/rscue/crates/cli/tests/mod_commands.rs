//! `rscue mod init` and `rscue mod resolve` end to end. Expected files, output, wording and exit
//! codes were recorded from Go `cue` v0.18.0 on the same inputs.

use std::path::Path;
use std::process::{Command, Output};

fn rscue(dir: &Path, registry: Option<&str>, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rscue"));
    command
        .args(args)
        .current_dir(dir)
        .env("CUE_CONFIG_DIR", dir.join(".config"))
        .env("CUE_CACHE_DIR", dir.join(".cache"))
        .env_remove("CUE_REGISTRY");
    if let Some(registry) = registry {
        command.env("CUE_REGISTRY", registry);
    }
    command.output().expect("run rscue")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn module_file(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("cue.mod/module.cue")).unwrap()
}

/// Asserts a failure whose first stderr line ends with Go's message.
fn assert_fails_with(out: &Output, expected: &str, context: &str) {
    assert_eq!(out.status.code(), Some(1), "{context}: {}", stderr(out));
    let err = stderr(out);
    let line = err.lines().next().unwrap_or_default();
    assert!(
        line.ends_with(expected),
        "{context}: want {expected:?}, got {err:?}"
    );
}

#[test]
fn init_writes_the_default_module() {
    let dir = tempfile::tempdir().unwrap();

    let out = rscue(dir.path(), None, &["mod", "init"]);

    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "");
    assert_eq!(
        module_file(dir.path()),
        "module: \"cue.example\"\nlanguage: version: \"v0.18.0\"\n"
    );
}

#[test]
fn init_takes_module_source_and_language_version() {
    let dir = tempfile::tempdir().unwrap();

    let out = rscue(
        dir.path(),
        None,
        &[
            "mod",
            "init",
            "example.com/foo@v1",
            "--source",
            "git",
            "--language-version",
            "v0.9.0",
        ],
    );

    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        module_file(dir.path()),
        "module: \"example.com/foo@v1\"\nlanguage: version: \"v0.9.0\"\nsource: kind:      \"git\"\n"
    );
}

#[test]
fn init_errors_match_go() {
    let cases: &[(&[&str], &str)] = &[
        (
            &["Example.com/x"],
            r#"malformed module path "Example.com/x": invalid char 'E'"#,
        ),
        (&["example.com/x", "extra"], "too many arguments"),
        (
            &["a.example", "--source", "bogus"],
            r#"unrecognized source kind "bogus""#,
        ),
        (
            &["a.example", "--language-version", "v0.1.0"],
            r#"language version "v0.1.0" is too early for module.cue schema (earliest allowed is v0.8.0-alpha.0)"#,
        ),
        (
            &["a.example", "--language-version", "v9.0.0"],
            r#"language version "v9.0.0" may not be after current language version v0.18.0"#,
        ),
        (
            &["a.example", "--language-version", "latest"],
            r#"language version "latest" is not canonical (must include major, minor and patch versions)"#,
        ),
    ];
    for (args, expected) in cases {
        let dir = tempfile::tempdir().unwrap();
        let mut full = vec!["mod", "init"];
        full.extend_from_slice(args);
        let out = rscue(dir.path(), None, &full);
        assert_fails_with(&out, expected, &format!("{args:?}"));
        assert!(
            !dir.path().join("cue.mod").exists(),
            "{args:?} left cue.mod behind"
        );
    }
}

#[test]
fn init_refuses_an_existing_cue_mod() {
    for legacy_file in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        if legacy_file {
            std::fs::write(dir.path().join("cue.mod"), "module: \"x.example\"\n").unwrap();
        } else {
            std::fs::create_dir(dir.path().join("cue.mod")).unwrap();
        }
        let out = rscue(dir.path(), None, &["mod", "init", "x.example"]);
        assert_fails_with(
            &out,
            "cue.mod already exists",
            &format!("legacy file: {legacy_file}"),
        );
    }
}

const ROUTED_REGISTRY: &str =
    "registry.example/prefix,foo.example=other.example:5000/x+insecure,z.example=none";

/// A module with one resolvable dependency, as `cue mod init` and `cue mod edit` leave it.
fn resolve_fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("cue.mod")).unwrap();
    std::fs::create_dir_all(dir.path().join("sub/dir")).unwrap();
    std::fs::write(
        dir.path().join("cue.mod/module.cue"),
        "module: \"example.com/main\"\nlanguage: version: \"v0.18.0\"\ndeps: \"foo.example/bar@v0\": v: \"v0.1.0\"\n",
    )
    .unwrap();
    dir
}

#[test]
fn resolve_prints_registry_references() {
    let dir = resolve_fixture();

    let out = rscue(dir.path(), Some(ROUTED_REGISTRY), &["mod", "resolve"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "registry.example/prefix/example.com/main\n");

    // Found from a subdirectory too.
    let out = rscue(
        &dir.path().join("sub/dir"),
        Some(ROUTED_REGISTRY),
        &["mod", "resolve"],
    );
    assert_eq!(stdout(&out), "registry.example/prefix/example.com/main\n");

    let out = rscue(
        dir.path(),
        Some(ROUTED_REGISTRY),
        &[
            "mod",
            "resolve",
            ".",
            "foo.example/bar@v0.1.0",
            "foo.example/bar",
        ],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        "registry.example/prefix/example.com/main\n\
         other.example:5000/x/foo.example/bar:v0.1.0\n\
         other.example:5000/x/foo.example/bar\n"
    );

    let out = rscue(
        dir.path(),
        Some(ROUTED_REGISTRY),
        &["mod", "resolve", "--deps"],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        "foo.example/bar@v0: other.example:5000/x/foo.example/bar:v0.1.0\n"
    );
}

#[test]
fn resolve_follows_registry_configuration_files() {
    let dir = resolve_fixture();
    let inline = r#"inline:{"moduleRegistries":{"a.example":{"registry":"r.example/repo","pathEncoding":"hashAsRepo","prefixForTags":"p-"}},"defaultRegistry":{"registry":"d.example"}}"#;

    let out = rscue(
        dir.path(),
        Some(inline),
        &[
            "mod",
            "resolve",
            "a.example/x@v1.2.3",
            "b.example@v0.0.1",
            "a.example/x",
        ],
    );

    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        "r.example/repo/787dfc968ff5bde6600d8cf53d72526a84e9d8cee34bf5761226c490845f22d0:p-v1.2.3\n\
         d.example/b.example:v0.0.1\n\
         r.example/repo/787dfc968ff5bde6600d8cf53d72526a84e9d8cee34bf5761226c490845f22d0\n"
    );
}

#[test]
fn resolve_errors_match_go() {
    let dir = resolve_fixture();
    let cases: &[(&[&str], &str)] = &[
        (
            &["z.example/longer/path@v1.2.3"],
            r#"no registry found for module "z.example/longer/path@v1.2.3""#,
        ),
        (
            &["--deps", "x.example"],
            "cannot specify module arguments with --deps flag",
        ),
        (&["Bad.example"], "invalid module path: invalid char 'B'"),
        (
            &["foo.example/bar@v1"],
            r#"invalid module path: module version in "foo.example/bar@v1" is not canonical"#,
        ),
    ];
    for (args, expected) in cases {
        let mut full = vec!["mod", "resolve"];
        full.extend_from_slice(args);
        let out = rscue(dir.path(), Some(ROUTED_REGISTRY), &full);
        assert_fails_with(&out, expected, &format!("{args:?}"));
    }

    // Earlier arguments are printed before the failing one stops the command.
    let out = rscue(
        dir.path(),
        Some(ROUTED_REGISTRY),
        &["mod", "resolve", "foo.example/bar", "a.example@v0"],
    );
    assert_eq!(stdout(&out), "other.example:5000/x/foo.example/bar\n");
    assert_fails_with(
        &out,
        r#"invalid module path: module version in "a.example@v0" is not canonical"#,
        "partial output",
    );
}

#[test]
fn resolve_deps_reports_each_failure_and_continues() {
    let dir = resolve_fixture();
    std::fs::write(
        dir.path().join("cue.mod/module.cue"),
        "module: \"example.com/main\"\nlanguage: version: \"v0.18.0\"\ndeps: {\n\t\"foo.example/bar@v0\": v: \"v0.1.0\"\n\t\"z.example/q@v1\": v: \"v1.0.0\"\n}\n",
    )
    .unwrap();

    let out = rscue(
        dir.path(),
        Some(ROUTED_REGISTRY),
        &["mod", "resolve", "--deps"],
    );

    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        stdout(&out),
        "foo.example/bar@v0: other.example:5000/x/foo.example/bar:v0.1.0\n"
    );
    assert!(
        stderr(&out).contains(r#"z.example/q@v1: no registry found for module "z.example/q@v1""#),
        "{}",
        stderr(&out)
    );
}

#[test]
fn resolve_outside_a_module() {
    let dir = tempfile::tempdir().unwrap();
    for args in [&["mod", "resolve"][..], &["mod", "resolve", "--deps"]] {
        let out = rscue(dir.path(), Some(ROUTED_REGISTRY), args);
        assert_fails_with(&out, "module root not found", &format!("{args:?}"));
    }
}
