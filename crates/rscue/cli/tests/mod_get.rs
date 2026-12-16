//! Tests.
#![expect(
    clippy::unwrap_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use rscue_loader::testing::MockRegistry;

const MODULE_FILE: &str = "cue.mod/module.cue";
const MAIN: &str = "module: \"example.com/main@v0\"\nlanguage: version: \"v0.18.0\"\n";

fn get(dir: &Path, args: &[&str]) -> Output {
    get_with_registry(dir, "none", args)
}

fn get_with_registry(dir: &Path, registry: &str, args: &[&str]) -> Output {
    get_command(dir, registry, args).output().unwrap()
}

fn get_command(dir: &Path, registry: &str, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rscue"));
    command
        .current_dir(dir)
        .env("CUE_CACHE_DIR", dir.join("cache"))
        .env("CUE_CONFIG_DIR", dir.join("config"))
        .env("CUE_REGISTRY", registry)
        .args(["mod", "get"])
        .args(args);
    command
}

fn write_module_file(root: &Path, source: &str) -> PathBuf {
    let path = root.join(MODULE_FILE);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, source).unwrap();
    path
}

struct PushModuleArgs<'a0, 'a1, 'a2, 'a3> {
    registry: &'a0 MockRegistry,
    path: &'a1 str,
    version: &'a2 str,
    deps: &'a3 str,
}

fn push_module(
    PushModuleArgs {
        registry,
        path,
        version,
        deps,
    }: PushModuleArgs<'_, '_, '_, '_>,
) {
    let major = version.split('.').next().unwrap();
    let source = format!("module: \"{path}@{major}\"\nlanguage: version: \"v0.18.0\"\n{deps}");
    registry.push_module(path, version, &[(MODULE_FILE, source)]);
}

#[test]
fn get_requires_at_least_one_argument() {
    let dir = tempfile::tempdir().unwrap();
    let output = get(dir.path(), &[]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, [] as [u8; 0]);
    assert_eq!(
        output.stderr,
        b"requires at least 1 arg(s), only received 0\n"
    );
}

#[test]
fn get_uses_cobra_help_and_flags() {
    let dir = tempfile::tempdir().unwrap();
    let output = get(dir.path(), &["--help"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stderr, [] as [u8; 0]);
    assert!(String::from_utf8(output.stdout).unwrap().contains(
        "Usage:\n  cue mod get [flags]\n\nFlags:\n  -h, --help[=true|false]   help for get\n"
    ));

    let output = get(dir.path(), &["--check"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, [] as [u8; 0]);
    assert_eq!(output.stderr, b"unknown flag: --check\n");
}

#[test]
fn get_suggests_mod_fix_for_a_missing_language_version() {
    let dir = tempfile::tempdir().unwrap();
    let original = "module: \"example.com/main@v0\"\n";
    let path = write_module_file(dir.path(), original);

    let output = get(dir.path(), &["example.com/dep@v0.1.0"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, [] as [u8; 0]);
    assert_eq!(
        output.stderr,
        b"no language version declared in module.cue; run 'cue mod fix'\n"
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), original);
}

#[test]
fn get_reports_an_invalid_dependency_in_graph_context() {
    let registry = MockRegistry::start();
    registry.push_module(
        "example.com/dep",
        "v0.1.0",
        &[(MODULE_FILE, "module: \"example.com/dep@v0\"\n")],
    );
    let dir = tempfile::tempdir().unwrap();
    let path = write_module_file(dir.path(), MAIN);

    let output = get_with_registry(dir.path(), &registry.host(), &["example.com/dep@v0.1.0"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, [] as [u8; 0]);
    assert_eq!(
        output.stderr,
        b"cannot determine new module graph: module example.com/dep@v0.1.0: no language version declared in module.cue\n"
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), MAIN);
}

#[test]
fn get_resolves_exact_and_partial_version_queries() {
    let registry = MockRegistry::start();
    for version in [
        "v1.1.0",
        "v1.1.1",
        "v1.2.0",
        "v1.3.0-alpha",
        "v2.0.0",
        "v3.0.0-alpha.1",
        "v3.0.0-alpha.2",
    ] {
        push_module(PushModuleArgs {
            registry: &registry,
            path: "example.com/dep",
            version,
            deps: "",
        });
    }

    // Captured with cue v0.18.0 using the same registry fixtures.
    for (suffix, version) in [
        ("", "v2.0.0"),
        ("@latest", "v2.0.0"),
        ("@v1", "v1.2.0"),
        ("@v1.1", "v1.1.1"),
        ("@v1.1.0", "v1.1.0"),
        ("@v1.latest", "v1.2.0"),
        ("@v1.1.latest", "v1.1.1"),
        ("@v3.latest", "v3.0.0-alpha.2"),
        ("@v3.0.latest", "v3.0.0-alpha.2"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = write_module_file(dir.path(), MAIN);
        let query = format!("example.com/dep{suffix}");
        let output = get_with_registry(dir.path(), &registry.host(), &[&query]);
        assert_eq!(output.status.code(), Some(0), "{query}: {output:?}");
        assert!(output.stdout.is_empty(), "{query}: {output:?}");
        assert!(output.stderr.is_empty(), "{query}: {output:?}");
        let major = version.split('.').next().unwrap();
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            format!("{MAIN}deps: \"example.com/dep@{major}\": v: \"{version}\"\n"),
            "{query}",
        );
    }
}

#[test]
fn get_only_uses_explicit_default_majors_for_bare_queries() {
    let registry = MockRegistry::start();
    for version in ["v1.1.0", "v1.2.0", "v2.0.0"] {
        push_module(PushModuleArgs {
            registry: &registry,
            path: "example.com/dep",
            version,
            deps: "",
        });
    }
    let default = "deps: \"example.com/dep@v1\": { v: \"v1.1.0\", default: true }\n";
    let implicit = "deps: \"example.com/dep@v1\": v: \"v1.1.0\"\n";
    for (deps, query, expected) in [
        (
            default,
            "example.com/dep",
            "deps: \"example.com/dep@v1\": {\n\tv:       \"v1.2.0\"\n\tdefault: true\n}\n",
        ),
        (
            default,
            "example.com/dep@latest",
            concat!(
                "deps: {\n",
                "\t\"example.com/dep@v1\": {\n\t\tv:       \"v1.1.0\"\n\t\tdefault: true\n\t}\n",
                "\t\"example.com/dep@v2\": v: \"v2.0.0\"\n}\n",
            ),
        ),
        (
            implicit,
            "example.com/dep",
            concat!(
                "deps: {\n",
                "\t\"example.com/dep@v1\": v: \"v1.1.0\"\n",
                "\t\"example.com/dep@v2\": v: \"v2.0.0\"\n}\n",
            ),
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = write_module_file(dir.path(), &format!("{MAIN}{deps}"));
        let output = get_with_registry(dir.path(), &registry.host(), &[query]);
        assert_eq!(output.status.code(), Some(0), "{query}: {output:?}");
        assert!(output.stdout.is_empty(), "{query}: {output:?}");
        assert!(output.stderr.is_empty(), "{query}: {output:?}");
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            format!("{MAIN}{expected}")
        );
    }
}

#[test]
fn get_treats_an_unversioned_default_as_a_latest_query() {
    let dir = tempfile::tempdir().unwrap();
    let original = format!("{MAIN}deps: \"example.com/dep@v0\": default: true\n");
    let path = write_module_file(dir.path(), &original);
    let output = get(dir.path(), &["example.com/dep"]);

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, [] as [u8; 0]);
    assert_eq!(
        output.stderr,
        b"no versions found for module example.com/dep\n"
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), original);
}

#[test]
fn get_leaves_module_file_unchanged_after_a_blocked_downgrade() {
    let registry = MockRegistry::start();
    push_module(PushModuleArgs {
        registry: &registry,
        path: "example.com/leaf",
        version: "v0.1.0",
        deps: "",
    });
    push_module(PushModuleArgs {
        registry: &registry,
        path: "example.com/leaf",
        version: "v0.2.0",
        deps: "",
    });
    let dependency = "deps: \"example.com/leaf@v0\": v: \"v0.2.0\"\n";
    push_module(PushModuleArgs {
        registry: &registry,
        path: "example.com/dep",
        version: "v0.1.0",
        deps: dependency,
    });
    let original = format!("{MAIN}deps: \"example.com/dep@v0\": v: \"v0.1.0\"\n{dependency}");
    let dir = tempfile::tempdir().unwrap();
    let path = write_module_file(dir.path(), &original);

    let output = get_with_registry(dir.path(), &registry.host(), &["example.com/leaf@v0.1.0"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, [] as [u8; 0]);
    assert_eq!(
        output.stderr,
        b"other requirements prevent changing module example.com/leaf@v0 to version v0.1.0 (actual selected version: v0.2.0)\n"
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), original);
}

#[test]
fn get_can_replace_a_version_missing_from_the_registry() {
    let registry = MockRegistry::start();
    push_module(PushModuleArgs {
        registry: &registry,
        path: "example.com/dep",
        version: "v1.2.0",
        deps: "",
    });
    push_module(PushModuleArgs {
        registry: &registry,
        path: "example.com/other",
        version: "v0.1.0",
        deps: "",
    });
    let dir = tempfile::tempdir().unwrap();
    let path = write_module_file(
        dir.path(),
        &format!("{MAIN}deps: \"example.com/dep@v1\": v: \"v1.9.0\"\n"),
    );

    let output = get_with_registry(
        dir.path(),
        &registry.host(),
        &["example.com/dep@v1.2.0", "example.com/other@v0.1.0"],
    );
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, [] as [u8; 0]);
    assert_eq!(output.stderr, [] as [u8; 0]);
    assert_eq!(
        std::fs::read_to_string(path).unwrap(),
        format!(
            "{MAIN}deps: {{\n\t\"example.com/dep@v1\": v:   \"v1.2.0\"\n\t\"example.com/other@v0\": v: \"v0.1.0\"\n}}\n"
        ),
    );
}

#[test]
fn get_reports_query_errors_without_writing_the_module_file() {
    let registry = MockRegistry::start();
    push_module(PushModuleArgs {
        registry: &registry,
        path: "example.com/dep",
        version: "v1.2.0",
        deps: "",
    });
    for (query, expected) in [
        ("foo/", "no versions found: invalid module path in \"foo/\""),
        (
            "foo/@v0.1.0",
            "cannot determine new module graph: foo/@v0.1.0: trailing slash",
        ),
        (
            "example.com/dep@",
            "\"example.com/dep@\" does not specify a valid semantic version",
        ),
        (
            "example.com/dep@wat",
            "\"example.com/dep@wat\" does not specify a valid semantic version",
        ),
        (
            "example.com/dep@wat.latest",
            "invalid version specified \"wat.latest\"",
        ),
        (
            "example.com/dep@v1.2.3.latest",
            "cannot use .latest on canonical version \"v1.2.3.latest\"",
        ),
        (
            "example.com/dep@v1.2.3+meta",
            "build version suffixes not supported (example.com/dep@v1.2.3+meta)",
        ),
        (
            "example.com/dep@v1.2.3+meta.latest",
            "no versions found for module example.com/dep@v1.2.3+meta.latest",
        ),
        (
            "example.com/dep@v8.1",
            "no versions found for module example.com/dep@v8.1",
        ),
        (
            "example.com/missing",
            "no versions found for module example.com/missing",
        ),
        (
            "example.com/dep@v1.2.3-rc.latest",
            "cannot determine new module graph: module example.com/dep@v1.2.3-rc.latest not found",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = write_module_file(dir.path(), MAIN);
        let output = get_with_registry(dir.path(), &registry.host(), &[query]);
        assert_eq!(output.status.code(), Some(1), "{query}: {output:?}");
        assert!(output.stdout.is_empty(), "{query}: {output:?}");
        assert_eq!(
            String::from_utf8(output.stderr).unwrap(),
            format!("{expected}\n"),
            "{query}"
        );
        assert_eq!(std::fs::read_to_string(path).unwrap(), MAIN, "{query}");
    }
}

#[test]
fn get_rejects_inconsistent_update_requests_before_loading_the_graph() {
    for (queries, expected) in [
        (
            &["example.com/dep@v1.1.0", "example.com/dep@v1.2.0"][..],
            "conflicting version update requirements example.com/dep@v1.1.0 vs example.com/dep@v1.2.0",
        ),
        (
            &["example.com/main@v0.1.0"][..],
            "cannot update version of main module",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = write_module_file(dir.path(), MAIN);
        let output = get(dir.path(), queries);
        assert_eq!(output.status.code(), Some(1), "{queries:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{queries:?}: {output:?}");
        assert_eq!(
            String::from_utf8(output.stderr).unwrap(),
            format!("{expected}\n")
        );
        assert_eq!(std::fs::read_to_string(path).unwrap(), MAIN);
    }
}

#[test]
fn get_reports_cache_setup_errors_before_module_root_lookup() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("cache"), "").unwrap();
    let output = get_command(dir.path(), "none", &["example.com/dep@v1.2.0"])
        .env("CUE_CACHE_DIR", "cache")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, [] as [u8; 0]);
    assert_eq!(output.stderr, b"\"cache\" is not a directory\n");
}
