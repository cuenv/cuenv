//! Module commands end to end. Expected files, output, wording and exit
//! codes were recorded from Go `cue` v0.18.0 on the same inputs.
#![expect(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]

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
fn module_command_errors_quote_arguments_like_go() {
    let cases: &[(&[&str], &str)] = &[
        (
            &["mod", "init", "--language-version", "v0.18\x07"],
            "language version \"v0.18\\a\" is not canonical (must include major, minor and patch versions)\n",
        ),
        (
            &["mod", "init", "--source", "a\"b\x01c"],
            "unrecognized source kind \"a\\\"b\\x01c\"\n",
        ),
        (
            &["mod", "a\"b\x01c"],
            "mod must be run as one of its subcommands: unknown subcommand \"a\\\"b\\x01c\"\nRun 'cue help mod' for known subcommands.\n",
        ),
        (
            &["mod", "tidy", "--check=a\"b\x01c"],
            "invalid argument \"a\\\"b\\x01c\" for \"--check\" flag: must be true or false\n",
        ),
        (
            &["mod", "init", "--force=a\"b\x01c"],
            "invalid argument \"a\\\"b\\x01c\" for \"-f, --force\" flag: must be true or false\n",
        ),
        (
            &["mod", "init", "-\x01"],
            "unknown shorthand flag: '\\x01' in -\x01\n",
        ),
        (
            &["mod", "init", "-é"],
            "unknown shorthand flag: 'Ã' in -é\n",
        ),
    ];
    for (args, expected) in cases {
        let dir = tempfile::tempdir().unwrap();
        let out = rscue(dir.path(), Some("none"), args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        assert_eq!(stderr(&out), *expected, "{args:?}");
        assert!(!dir.path().join("cue.mod").exists(), "{args:?}");
    }
}

#[test]
fn resolve_errors_quote_registry_values_like_go() {
    let cases = [
        (
            "bad\x07.example",
            r#"invalid registry "bad\a.example": invalid host name "bad\a.example" in registry"#,
        ),
        (
            "host.example/bad\x07",
            r#"invalid registry "host.example/bad\a": invalid reference syntax ("host.example/bad\a")"#,
        ),
        (
            "host.example+bad\x07",
            r#"invalid registry "host.example+bad\a": unknown suffix ("+bad\a"), need +insecure, +secure or no suffix)"#,
        ),
        (
            "bad\x07.example=none",
            r#"invalid module path "bad\a.example": invalid char '\a'"#,
        ),
        (
            r#"inline:defaultRegistry: {registry: "host.example", prefixForTags: "bad\a"}"#,
            r#"invalid default registry configuration: invalid tag prefix "bad\a""#,
        ),
    ];
    for (registry, expected) in cases {
        let dir = tempfile::tempdir().unwrap();
        let out = rscue(
            dir.path(),
            Some(registry),
            &["mod", "resolve", "example.com/a"],
        );
        assert_eq!(out.status.code(), Some(1), "{registry:?}");
        assert!(out.stdout.is_empty(), "{registry:?}");
        assert_eq!(
            stderr(&out),
            format!("bad value for registry: {expected}\n"),
            "{registry:?}"
        );
        assert!(!dir.path().join("cue.mod").exists(), "{registry:?}");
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

#[test]
fn init_validates_the_formatted_module_before_creating_it() {
    let dir = tempfile::tempdir().unwrap();
    let out = rscue(dir.path(), Some("r.example"), &["mod", "init", "local"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(out.stdout, [] as [u8; 0]);
    assert_eq!(
        stderr(&out),
        "module path \"local\" is not valid: missing dot in first path element\n"
    );
    assert!(!dir.path().join("cue.mod").exists());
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
fn resolve_hash_as_repo_keeps_an_empty_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let inline = r#"inline:{"defaultRegistry":{"registry":"r.example","pathEncoding":"hashAsRepo","prefixForTags":"p-"}}"#;
    let out = rscue(
        dir.path(),
        Some(inline),
        &["mod", "resolve", "a.example/x@v1.2.3", "a.example/x"],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(out.stderr, [] as [u8; 0]);
    assert_eq!(
        stdout(&out),
        "r.example//787dfc968ff5bde6600d8cf53d72526a84e9d8cee34bf5761226c490845f22d0:p-v1.2.3\n\
         r.example//787dfc968ff5bde6600d8cf53d72526a84e9d8cee34bf5761226c490845f22d0\n"
    );
}

#[test]
fn resolve_requires_language_version_but_accepts_unqualified_dependencies() {
    let dir = resolve_fixture();
    let path = dir.path().join("cue.mod/module.cue");
    let unversioned = "module: \"example.com/main\"\ndeps: \"a.example/x\": v: \"v0.1.0\"\n";
    std::fs::write(&path, unversioned).unwrap();
    for args in [&["mod", "resolve"][..], &["mod", "resolve", "--deps"]] {
        let out = rscue(dir.path(), Some("r.example"), args);
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(out.stdout, [] as [u8; 0]);
        assert_eq!(stderr(&out), "no language version declared in module.cue\n");
    }

    std::fs::write(
        &path,
        format!("{unversioned}language: version: \"v0.18.0\"\n"),
    )
    .unwrap();
    let out = rscue(dir.path(), Some("r.example"), &["mod", "resolve", "--deps"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(out.stderr, [] as [u8; 0]);
    assert_eq!(stdout(&out), "a.example/x: r.example/a.example/x:v0.1.0\n");
}

#[test]
#[cfg(unix)]
fn mod_commands_report_module_file_io_errors() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let path = root.join("cue.mod/module.cue");
    std::fs::create_dir(path.parent().unwrap()).unwrap();
    let check = |operation, reason| {
        for (command, expected) in [
            (
                "resolve",
                format!("{operation} {}: {reason}\n", path.display()),
            ),
            (
                "tidy",
                format!("cannot read cue.mod file: {operation} cue.mod/module.cue: {reason}\n"),
            ),
        ] {
            let out = rscue(&root, Some("r.example"), &["mod", command]);
            assert_eq!(out.status.code(), Some(1));
            assert_eq!(out.stdout, [] as [u8; 0]);
            assert_eq!(stderr(&out), expected);
        }
    };
    check("open", "no such file or directory");
    std::fs::create_dir(&path).unwrap();
    check("read", "is a directory");

    std::fs::remove_dir(&path).unwrap();
    std::fs::write(&path, "").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&path).is_err() {
        check("open", "permission denied");
    }
    std::fs::remove_file(&path).unwrap();
    symlink("module.cue", &path).unwrap();
    check("open", "too many levels of symbolic links");

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    symlink("cue.mod", root.join("cue.mod")).unwrap();
    let out = rscue(&root, Some("r.example"), &["mod", "init", "test.org"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(out.stdout, [] as [u8; 0]);
    assert_eq!(
        stderr(&out),
        format!(
            "open {}: too many levels of symbolic links\n",
            root.join("cue.mod/module.cue").display()
        )
    );
}

#[test]
fn tidy_rejects_unterminated_raw_import_with_utf8_after_quote() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let module = "module: \"example.com/a@v0\"\nlanguage: version: \"v0.18.0\"\n";
    std::fs::create_dir(root.join("cue.mod")).unwrap();
    std::fs::write(root.join("cue.mod/module.cue"), module).unwrap();
    std::fs::write(root.join("a.cue"), "package a\nimport #\"foo\"é\n").unwrap();

    let output = rscue(root, Some("none"), &["mod", "tidy"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert_eq!(stdout(&output), "");
    assert_eq!(
        stderr(&output),
        "invalid import path \"#\\\"foo\\\"é\" in a.cue\n"
    );
    assert_eq!(module_file(root), module);
}

#[test]
fn tidy_replacement_errors_skip_the_unversioned_dependency_prefix() {
    let dir = resolve_fixture();
    std::fs::write(
        dir.path().join("main.cue"),
        "package main\nimport \"dep.example/c\"\nx: c.x\n",
    )
    .unwrap();
    for (version, prefix) in [("", ""), ("v: \"v0.1.0\", ", "dep.example/c@v0.1.0: ")] {
        std::fs::write(
            dir.path().join("cue.mod/local-module.cue"),
            format!("deps: \"dep.example/c@v0\": {{{version}replaceWith: \"./other\"}}\n"),
        )
        .unwrap();
        let out = rscue(dir.path(), Some("none"), &["mod", "tidy", "--local-only"]);
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(out.stdout, [] as [u8; 0]);
        assert_eq!(
            stderr(&out),
            format!(
                "failed to resolve \"dep.example/c\": cannot expand module graph: {prefix}replacement directory \"./other\": open cue.mod/module.cue: no such file or directory\n"
            )
        );
    }
}

#[test]
fn tidy_keeps_replacement_module_file_diagnostics_on_one_line() {
    let dir = resolve_fixture();
    let root = dir.path();
    std::fs::write(
        root.join("main.cue"),
        "package main\nimport \"dep.example/c\"\nx: c.x\n",
    )
    .unwrap();
    std::fs::write(
        root.join("cue.mod/local-module.cue"),
        "deps: \"dep.example/c@v0\": replaceWith: \"./other\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(root.join("other/cue.mod")).unwrap();
    std::fs::write(root.join("other/dep.cue"), "package c\nx: 1\n").unwrap();
    for (source, error) in [
        (
            "this is not CUE {{{\n",
            "invalid module file syntax: expected label or ':', found 'IDENT' is",
        ),
        (
            "module: 123\nlanguage: version: \"v0.18.0\"\n",
            "module: 2 errors in empty disjunction: (and 2 more errors)",
        ),
    ] {
        std::fs::write(root.join("other/cue.mod/module.cue"), source).unwrap();
        let out = rscue(root, Some("none"), &["mod", "tidy", "--local-only"]);
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(out.stdout, [] as [u8; 0]);
        assert_eq!(
            stderr(&out),
            format!(
                "failed to resolve \"dep.example/c\": cannot expand module graph: replacement directory \"./other\": {error}\n"
            )
        );
    }
}

#[test]
fn tidy_reports_invalid_docker_config_when_fetching_a_dependency() {
    let dir = resolve_fixture();
    let root = dir.path();
    let docker = root.join("dockerconfig");
    std::fs::create_dir(&docker).unwrap();
    std::fs::write(docker.join("config.json"), "should be JSON but isn't\n").unwrap();
    std::fs::write(
        root.join("main.cue"),
        "package main\nimport \"foo.example/bar\"\nx: bar.x\n",
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_rscue"))
        .args(["mod", "tidy"])
        .current_dir(root)
        .env("CUE_CACHE_DIR", root.join(".cache"))
        .env("CUE_CONFIG_DIR", root.join(".config"))
        .env("CUE_REGISTRY", "r.example")
        .env("DOCKER_CONFIG", docker)
        .env_remove("DOCKER_AUTH_CONFIG")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(out.stdout, [] as [u8; 0]);
    assert_eq!(
        stderr(&out),
        "failed to resolve \"foo.example/bar\": cannot fetch foo.example/bar@v0.1.0: cannot load OCI auth configuration: invalid config file at $DOCKER_CONFIG: decode failed: invalid character 's' looking for beginning of value\n"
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
