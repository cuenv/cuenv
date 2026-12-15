//! Package loading cases checked against Go cue v0.18.0.
#![expect(
    clippy::unwrap_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]

use rscue_loader::testing::MockRegistryPushModuleWithConfigMediaTypeArgs;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use rscue_loader::testing::MockRegistry;

fn write(root: &Path, file: &str, contents: &str) {
    let path = root.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

fn run(root: &Path, registry: &str, args: &[&str]) -> Output {
    let cache = tempfile::tempdir_in(root).unwrap();
    run_with_cache(RunWithCacheArgs {
        root,
        registry,
        cache: cache.path(),
        args,
    })
}

struct RunWithCacheArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    root: &'a0 Path,
    registry: &'a1 str,
    cache: &'a2 Path,
    args: &'a3 [&'a4 str],
}

fn run_with_cache(
    RunWithCacheArgs {
        root,
        registry,
        cache,
        args,
    }: RunWithCacheArgs<'_, '_, '_, '_, '_>,
) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rscue"))
        .current_dir(root)
        .env("CUE_REGISTRY", registry)
        .env("CUE_CACHE_DIR", cache)
        .args(args)
        .output()
        .unwrap()
}

fn assert_result(root: &Path, registry: &str, expected: &str) {
    for command in ["export", "eval"] {
        let output = run(root, registry, &[command, "-e", "result"]);
        assert!(
            output.status.success(),
            "{command}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, expected.as_bytes());
        assert_eq!(output.stderr, [] as [u8; 0]);
    }
}

fn assert_load_error(root: &Path, expected: &str) {
    for command in ["export", "eval"] {
        let output = run(root, "none", &[command, "-e", "result"]);
        assert_eq!(output.status.code(), Some(1), "{command}: {output:?}");
        assert_eq!(output.stdout, [] as [u8; 0]);
        assert_eq!(String::from_utf8_lossy(&output.stderr), expected);
    }
}

fn module(root: &Path, name: &str, deps: &str) {
    write(
        root,
        "cue.mod/module.cue",
        &format!("module: \"example.com/{name}@v0\"\nlanguage: version: \"v0.18.0\"\n{deps}"),
    );
}

#[test]
fn published_module_replacement_is_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("app");
    module(
        &root,
        "app",
        "deps: \"example.com/dep@v0\": replaceWith: \"../dep\"\n",
    );
    module(&tmp.path().join("dep"), "dep", "");
    write(tmp.path(), "dep/pkg.cue", "package dep\nvalue: 42\n");
    write(
        &root,
        "main.cue",
        "package main\nimport \"example.com/dep@v0\"\nresult: dep.value\n",
    );
    assert_load_error(
        &root,
        "module replace for \"example.com/dep@v0\" is not allowed in module.cue; move it to cue.mod/local-module.cue\n",
    );
}

#[test]
fn replacement_directory_must_declare_replaced_module() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("app");
    module(&root, "app", "");
    module(&tmp.path().join("dep3"), "other", "");
    write(tmp.path(), "dep3/pkg.cue", "package dep\nvalue: 42\n");
    write(
        &root,
        "cue.mod/local-module.cue",
        "deps: \"example.com/dep@v0\": replaceWith: \"../dep3\"\n",
    );
    write(
        &root,
        "main.cue",
        "package main\nimport \"example.com/dep@v0\"\nresult: dep.value\n",
    );
    assert_load_error(
        &root,
        "replacement directory ../dep3 has module path \"example.com/other@v0\", want \"example.com/dep@v0\"\n",
    );
}

#[test]
fn unused_replacement_directory_is_checked_when_its_module_file_parses() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("app");
    module(&root, "app", "");
    write(&root, "main.cue", "package main\nresult: 42\n");
    write(
        &root,
        "cue.mod/local-module.cue",
        "deps: \"example.com/dep@v0\": replaceWith: \"../dep3\"\n",
    );
    assert_result(&root, "none", "42\n");

    write(
        tmp.path(),
        "dep3/cue.mod/module.cue",
        "module: \"example.com/dep@v1\"\n",
    );
    assert_result(&root, "none", "42\n");

    write(
        tmp.path(),
        "dep3/cue.mod/module.cue",
        "module: \"example.com/dep@v1\"\nlanguage: version: \"v0.18.0\"\n",
    );
    assert_load_error(
        &root,
        "replacement directory ../dep3 has module path \"example.com/dep@v1\", want \"example.com/dep@v0\"\n",
    );
}

#[test]
fn cached_dependency_requires_a_language_version() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path().join("work");
    let cache = tmp.path().join("cache");
    module(
        &work,
        "main",
        "deps: \"example.com/baddep@v0\": v: \"v0.1.0\"\n",
    );
    write(
        &work,
        "main.cue",
        "package main\nimport \"example.com/baddep\"\nx: baddep.x\n",
    );
    let modfile = "module: \"example.com/baddep@v0\"\n";
    write(
        &cache,
        "mod/download/example.com/baddep/@v/v0.1.0.mod",
        modfile,
    );
    let dep = cache.join("mod/extract/example.com/baddep@v0.1.0");
    write(&dep, "cue.mod/module.cue", modfile);
    write(&dep, "b.cue", "package baddep\nx: 1\n");

    for command in ["export", "eval"] {
        let output = run_with_cache(RunWithCacheArgs {
            root: &work,
            registry: "none",
            cache: &cache,
            args: &[command, "."],
        });
        assert_eq!(output.status.code(), Some(1), "{command}: {output:?}");
        assert_eq!(output.stdout, [] as [u8; 0]);
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            "import failed: example.com/baddep@v0.1.0: no language version declared in module.cue:\n    ./main.cue:2:8\n"
        );
    }
    let output = run_with_cache(RunWithCacheArgs {
        root: &work,
        registry: "none",
        cache: &cache,
        args: &["export", "example.com/baddep"],
    });
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, [] as [u8; 0]);
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "example.com/baddep@v0.1.0: no language version declared in module.cue\n"
    );
}

#[test]
fn graph_metadata_requires_a_language_version_on_download_and_cache_hits() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path().join("work");
    let cache = tmp.path().join("cache");
    module(
        &work,
        "app",
        "deps: \"example.com/dep@v0\": v: \"v0.1.0\"\n",
    );
    let registry = MockRegistry::start();
    let modfile = "module: \"example.com/dep@v0\"\n";
    registry.push_module(
        "example.com/dep",
        "v0.1.0",
        &[("cue.mod/module.cue", modfile)],
    );
    let check = |host: &str| {
        // Resolving an unlisted package expands the graph without fetching dep's source.
        let output = run_with_cache(RunWithCacheArgs {
            root: &work,
            registry: host,
            cache: &cache,
            args: &["export", "example.com/missing"],
        });
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(output.stdout, [] as [u8; 0]);
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            "cannot find package \"example.com/missing\": cannot expand module graph: module example.com/dep@v0.1.0: no language version declared in module.cue\n",
        );
    };
    check(&registry.host());
    let metadata = cache.join("mod/download/example.com/dep/@v/v0.1.0.mod");
    assert_eq!(fs::read_to_string(&metadata).unwrap(), modfile);
    check("none");

    fs::remove_file(metadata).unwrap();
    write(
        &cache,
        "mod/extract/example.com/dep@v0.1.0/cue.mod/module.cue",
        modfile,
    );
    check("none");
}

#[test]
fn used_replacement_directory_requires_a_valid_module_file() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let root = base.join("main");
    module(&root, "main", "");
    write(
        &root,
        "cue.mod/local-module.cue",
        "deps: \"example.com/repl@v0\": replaceWith: \"../repl\"\n",
    );
    write(&base, "repl/repl.cue", "package repl\nv: 1\n");
    write(
        &root,
        "main.cue",
        "package main\nimport \"example.com/repl@v0\"\nresult: repl.v\n",
    );
    let missing = format!(
        "open {}: no such file or directory",
        base.join("repl/cue.mod/module.cue").display()
    );
    assert_load_error(
        &root,
        &format!("import failed: {missing}:\n    ./main.cue:2:8\n"),
    );

    write(
        &base,
        "repl/cue.mod/module.cue",
        "module: \"example.com/repl@v0\"\n",
    );
    assert_load_error(
        &root,
        "import failed: example.com/repl@v0: no language version declared in module.cue:\n    ./main.cue:2:8\n",
    );

    module(
        &base.join("repl"),
        "repl",
        "deps: \"example.com/sub\": v: \"v0.1.0\"\n",
    );
    assert_load_error(
        &root,
        "import failed: example.com/repl@v0: invalid module file cue.mod/module.cue: no major version in \"example.com/sub\":\n    ./main.cue:2:8\n",
    );
}

#[test]
fn module_graph_expansion_requires_replacement_module_files() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let root = base.join("main");
    module(&root, "main", "");
    write(
        &root,
        "cue.mod/local-module.cue",
        "deps: \"example.com/repl@v0\": replaceWith: \"../repl\"\n",
    );
    write(&base, "repl/repl.cue", "package repl\nv: 1\n");
    write(
        &root,
        "main.cue",
        "package main\nimport \"example.com/missing@v0\"\nresult: missing.v\n",
    );
    let prefix = "example.com/main@v0: import failed: cannot find package \"example.com/missing@v0\": cannot expand module graph: replacement directory \"../repl\"";
    assert_load_error(
        &root,
        &format!(
            "{prefix}: open {}: no such file or directory:\n    ./main.cue:2:8\n",
            base.join("repl/cue.mod/module.cue").display()
        ),
    );

    write(
        &base,
        "repl/cue.mod/module.cue",
        "module: \"example.com/repl@v0\"\n",
    );
    assert_load_error(
        &root,
        &format!("{prefix}: no language version declared in module.cue:\n    ./main.cue:2:8\n"),
    );
}

#[test]
fn local_module_path_must_match_published_major() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    write(
        &root,
        "cue.mod/module.cue",
        "module: \"example.com/app@v1\"\nlanguage: version: \"v0.18.0\"\n",
    );
    write(&root, "main.cue", "package main\nresult: 42\n");
    write(
        &root,
        "cue.mod/local-module.cue",
        "module: \"example.com/app@v0\"\n",
    );
    assert_load_error(
        &root,
        &format!(
            "module path \"example.com/app@v0\" in {} does not match module path \"example.com/app@v1\" in module.cue\n",
            root.join("cue.mod/local-module.cue").display()
        ),
    );
}

#[test]
fn local_only_dependency_requires_a_version_or_replacement() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    module(&root, "app", "");
    write(&root, "main.cue", "package main\nresult: 42\n");
    write(
        &root,
        "cue.mod/local-module.cue",
        "deps: \"example.com/dep@v0\": replaceWith: \"\"\n",
    );
    assert_load_error(
        &root,
        &format!(
            "dependency \"example.com/dep@v0\" in {} has no version and is not present in module.cue\n",
            root.join("cue.mod/local-module.cue").display()
        ),
    );
}

#[cfg(not(windows))]
#[test]
fn local_module_file_cannot_be_a_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    module(&root, "app", "");
    write(&root, "main.cue", "package main\nresult: 42\n");
    let local = root.join("cue.mod/local-module.cue");
    fs::create_dir(&local).unwrap();
    assert_load_error(
        &root,
        &format!("read {}: is a directory\n", local.display()),
    );
}

fn local_only(root: &Path) {
    module(root, "main", "");
    module(&root.join("localdep"), "localdep", "");
    write(root, "localdep/pkg.cue", "package localdep\nvalue: 42\n");
    write(
        root,
        "cue.mod/local-module.cue",
        "deps: \"example.com/localdep@v0\": replaceWith: \"./localdep\"\n",
    );
}

#[test]
fn replace_only_dependency_with_explicit_major() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    local_only(root);
    write(
        root,
        "main.cue",
        "package main\nimport \"example.com/localdep@v0\"\nresult: localdep.value\n",
    );
    assert_result(root, "none", "42\n");
}

#[test]
fn replace_only_dependency_has_no_implicit_major() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    local_only(root);
    write(
        root,
        "main.cue",
        "package main\nimport \"example.com/localdep\"\nresult: localdep.value\n",
    );
    for command in ["export", "eval"] {
        let output = run(root, "none", &[command, "-e", "result"]);
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(output.stdout, [] as [u8; 0]);
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            "example.com/main@v0: import failed: cannot find package \"example.com/localdep\": cannot find module providing package example.com/localdep:\n    ./main.cue:2:8\n"
        );
    }
}

#[test]
fn main_replacement_applies_to_transitive_import() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    module(root, "main", "deps: \"example.com/a@v0\": v: \"v0.1.0\"\n");
    module(
        &root.join("a"),
        "a",
        "deps: \"example.com/b@v0\": v: \"v0.1.0\"\n",
    );
    module(&root.join("b"), "b", "");
    write(
        root,
        "cue.mod/local-module.cue",
        "deps: {\n\"example.com/a@v0\": replaceWith: \"./a\"\n\"example.com/b@v0\": {v: \"v0.2.0\", replaceWith: \"./b\"}\n}\n",
    );
    write(
        root,
        "main.cue",
        "package main\nimport \"example.com/a\"\nresult: a.value\n",
    );
    write(
        root,
        "a/pkg.cue",
        "package a\nimport \"example.com/b\"\nvalue: b.value\n",
    );
    write(root, "b/pkg.cue", "package b\nvalue: 42\n");
    assert_result(root, "none", "42\n");
}

#[test]
fn module_replacement_resolves_imports_in_the_replacement_namespace() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("main");
    let cache = tmp.path().join("cache");
    let target = cache.join("mod/extract/example.com/b@v0.1.0");
    let modfile = "module: \"example.com/b@v0\"\nlanguage: version: \"v0.18.0\"\n";
    write(&cache, "mod/download/example.com/b/@v/v0.1.0.mod", modfile);
    write(&target, "cue.mod/module.cue", modfile);
    write(
        &target,
        "b.cue",
        "package b\nimport \"example.com/b/sub\"\nval: sub.v\n",
    );
    write(&target, "sub/sub.cue", "package sub\nv: \"from-b-sub\"\n");
    module(&root, "main", "");
    write(
        &root,
        "cue.mod/local-module.cue",
        "deps: \"example.com/a@v0\": {v: \"v0.1.0\", replaceWith: \"example.com/b@v0.1.0\"}\n",
    );
    write(
        &root,
        "main.cue",
        "package main\nimport \"example.com/a@v0:b\"\nx: b.val\n",
    );
    for (command, expected) in [
        ("export", "{\n    \"x\": \"from-b-sub\"\n}\n"),
        ("eval", "x: \"from-b-sub\"\n"),
    ] {
        let output = run_with_cache(RunWithCacheArgs {
            root: &root,
            registry: "none",
            cache: &cache,
            args: &[command],
        });
        assert_eq!(output.status.code(), Some(0), "{command}: {output:?}");
        assert_eq!(output.stdout, expected.as_bytes());
        assert_eq!(output.stderr, [] as [u8; 0]);
    }
}

#[test]
fn dependency_local_module_file_is_ignored() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    module(
        root,
        "main",
        "deps: \"example.com/localdep@v0\": v: \"v0.1.0\"\n",
    );
    module(&root.join("localdep"), "localdep", "");
    write(
        root,
        "cue.mod/local-module.cue",
        "deps: \"example.com/localdep@v0\": replaceWith: \"./localdep\"\n",
    );
    write(
        root,
        "localdep/cue.mod/local-module.cue",
        "this does not parse\n",
    );
    write(
        root,
        "main.cue",
        "package main\nimport \"example.com/localdep\"\nresult: localdep.value\n",
    );
    write(root, "localdep/pkg.cue", "package localdep\nvalue: 42\n");
    assert_result(root, "none", "42\n");
}

struct PushArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    registry: &'a0 MockRegistry,
    path: &'a1 str,
    version: &'a2 str,
    deps: &'a3 str,
    source: &'a4 str,
}

fn push(
    PushArgs {
        registry,
        path,
        version,
        deps,
        source,
    }: PushArgs<'_, '_, '_, '_, '_>,
) {
    let major = version.split('.').next().unwrap();
    let modfile = format!("module: \"{path}@{major}\"\nlanguage: version: \"v0.18.0\"\n{deps}");
    registry.push_module(
        path,
        version,
        &[
            ("cue.mod/module.cue", modfile.as_str()),
            ("pkg.cue", source),
        ],
    );
}

#[test]
fn relative_imports_report_the_import_position() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    module(root, "main", "");
    for (path, reported) in [
        ("./rel", "./rel"),
        ("../rel", "../rel"),
        (".", "."),
        ("..", ".."),
        ("./rel:rel", "./rel"),
        ("./rel:other", "./rel:other"),
    ] {
        write(
            root,
            "main.cue",
            &format!("package main\nimport \"{path}\"\nresult: 1\n"),
        );
        assert_load_error(
            root,
            &format!(
                "import failed: relative import paths not allowed (\"{reported}\"):\n    ./main.cue:2:8\n"
            ),
        );
    }
}

#[test]
fn import_diagnostics_count_bytes_in_utf8_columns() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    module(root, "app", "");
    write(
        root,
        "main.cue",
        "package café, import \"example.com/missing\"\nresult: missing.value\n",
    );
    assert_load_error(
        root,
        concat!(
            "example.com/app@v0: import failed: cannot find package \"example.com/missing\": ",
            "cannot find module providing package example.com/missing:\n",
            "    ./main.cue:1:23\n",
        ),
    );
}

#[test]
fn import_rejects_a_manifest_with_the_wrong_config_media_type() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let registry = MockRegistry::start();
    let host = format!("{}+insecure", registry.host());
    module(
        root,
        "main",
        "deps: \"example.com/dep@v0\": v: \"v0.1.0\"\n",
    );
    write(
        root,
        "main.cue",
        "package main\nimport \"example.com/dep\"\nx: dep.x\n",
    );
    registry.push_module_with_config_media_type(MockRegistryPushModuleWithConfigMediaTypeArgs {
        repository: "example.com/dep",
        tag: "v0.1.0",
        files: &[
            (
                "cue.mod/module.cue",
                "module: \"example.com/dep@v0\"\nlanguage: version: \"v0.18.0\"\n",
            ),
            ("pkg.cue", "package dep\nx: 1\n"),
        ],
        media_type: "application/vnd.cue.modulefile.v1",
    });

    let expected = concat!(
        "example.com/main@v0: import failed: cannot find package \"example.com/dep\": ",
        "cannot fetch example.com/dep@v0.1.0: example.com/dep@v0.1.0 does not resolve to a manifest ",
        "(media type is \"application/vnd.oci.image.manifest.v1+json\"):\n",
        "    ./main.cue:2:8\n",
    );
    let output = run(root, &host, &["export", "."]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, [] as [u8; 0]);
    assert_eq!(String::from_utf8_lossy(&output.stderr), expected);
}

#[test]
fn missing_transitive_import_reports_the_package_stack_and_positions() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let registry = MockRegistry::start();
    let host = format!("{}+insecure", registry.host());
    module(
        &root,
        "app",
        "deps: \"example.com/dep@v0\": v: \"v0.1.0\"\n",
    );
    write(
        &root,
        "main.cue",
        "package main\nimport \"example.com/dep\"\nresult: dep.value\n",
    );
    push(PushArgs {
        registry: &registry,
        path: "example.com/dep",
        version: "v0.1.0",
        deps: "",
        source: "package dep\nimport \"example.com/missing:lib\"\nvalue: lib.value\n",
    });
    let expected = concat!(
        "example.com/app@v0.example.com/dep@v0: import failed: import failed: ",
        "cannot find package \"example.com/missing\": cannot find module providing package example.com/missing:lib:\n",
        "    ./main.cue:2:8\n",
        "    ./cache/mod/extract/example.com/dep@v0.1.0/pkg.cue:2:8\n",
    );
    let output = run_with_cache(RunWithCacheArgs {
        root: &root,
        registry: &host,
        cache: &root.join("cache"),
        args: &["export", "."],
    });
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, [] as [u8; 0]);
    assert_eq!(String::from_utf8_lossy(&output.stderr), expected);
}

#[test]
fn import_diagnostics_use_the_import_paths_of_the_package_instances() {
    let missing = "import \"example.com/missing\"\nx: missing.y\n";
    for (target, import, package, stack, suffix, file) in [
        (
            ".",
            "example.com/dep:other",
            "other",
            "example.com/main@v0.example.com/dep@v0:other",
            "import failed: ",
            "../cache/mod/extract/example.com/dep@v0.1.0/dep.cue",
        ),
        (
            ".",
            "example.com/main/a",
            "a",
            "example.com/main@v0.example.com/main/a",
            "import failed: ",
            "./a/a.cue",
        ),
        (
            ".",
            "example.com/main/a:foo",
            "foo",
            "example.com/main@v0.example.com/main/a:foo",
            "import failed: ",
            "./a/a.cue",
        ),
        (
            "example.com/dep",
            "example.com/dep",
            "dep",
            "example.com/dep",
            "",
            "../cache/mod/extract/example.com/dep@v0.1.0/dep.cue",
        ),
        (
            "example.com/dep:dep",
            "example.com/dep",
            "dep",
            "example.com/dep:dep",
            "",
            "../cache/mod/extract/example.com/dep@v0.1.0/dep.cue",
        ),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let work = root.join("work");
        module(
            &work,
            "main",
            "deps: \"example.com/dep@v0\": v: \"v0.1.0\"\n",
        );
        let cache = root.join("cache");
        let dep = cache.join("mod/extract/example.com/dep@v0.1.0");
        module(&dep, "dep", "");
        let modfile = fs::read_to_string(dep.join("cue.mod/module.cue")).unwrap();
        write(
            &cache,
            "mod/download/example.com/dep/@v/v0.1.0.mod",
            &modfile,
        );
        let source = format!("package {package}\n{missing}");
        write(&dep, "dep.cue", &source);
        write(&work, "a/a.cue", &source);
        write(
            &work,
            "main.cue",
            &format!("package main\nimport \"{import}\"\nx: {package}.x\n"),
        );
        let output = run_with_cache(RunWithCacheArgs {
            root: &work,
            registry: "none",
            cache: &cache,
            args: &["export", target],
        });
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(output.stdout, [] as [u8; 0]);
        let root_position = if target == "." {
            "    ./main.cue:2:8\n"
        } else {
            ""
        };
        let expected = format!(
            "{stack}: import failed: {suffix}cannot find package \"example.com/missing\": \
             cannot find module providing package example.com/missing:\n{root_position}    {file}:2:8\n"
        );
        assert_eq!(String::from_utf8_lossy(&output.stderr), expected);
    }
}

#[test]
fn module_package_lookup_reports_a_missing_package_name_match() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let registry = MockRegistry::start();
    let host = format!("{}+insecure", registry.host());
    registry.push_module(
        "example.com/dep-foo",
        "v0.1.0",
        &[
            (
                "cue.mod/module.cue",
                "module: \"example.com/dep-foo@v0\"\nlanguage: version: \"v0.18.0\"\n",
            ),
            ("sub/other.cue", "package other\nx: 1\n"),
        ],
    );
    module(
        root,
        "main",
        "deps: \"example.com/dep-foo@v0\": v: \"v0.1.0\"\n",
    );
    write(
        root,
        "a.cue",
        "package main\nimport \"example.com/dep-foo/sub\"\nx: sub.x\n",
    );

    for (target, expected) in [
        (
            ".",
            "example.com/main@v0: import failed: cannot find package \"example.com/dep-foo/sub\": no files in package directory with package name \"sub\":\n    ./a.cue:2:8\n",
        ),
        (
            "example.com/dep-foo/sub",
            "cannot find package \"example.com/dep-foo/sub\": no files in package directory with package name \"sub\"\n",
        ),
    ] {
        let output = run(root, &host, &["export", target]);
        assert_eq!(output.status.code(), Some(1), "{target}: {output:?}");
        assert!(output.stdout.is_empty(), "{target}");
        assert_eq!(
            output.stderr,
            expected.as_bytes(),
            "{target}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn module_package_qualifiers_follow_cue_lookup_rules() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let root = base.join("main");
    let registry = MockRegistry::start();
    let host = format!("{}+insecure", registry.host());
    push(PushArgs {
        registry: &registry,
        path: "example.com/dep-foo",
        version: "v0.1.0",
        deps: "",
        source: "package depfoo\nx: 1\n",
    });
    push(PushArgs {
        registry: &registry,
        path: "example.com/dep",
        version: "v0.1.0",
        deps: "",
        source: "package dep\nx: 1\n",
    });
    module(
        &root,
        "main",
        "deps: \"example.com/dep-foo@v0\": v: \"v0.1.0\"\ndeps: \"example.com/dep@v0\": v: \"v0.1.0\"\n",
    );
    for (dir, target, expected) in [
        (
            root.as_path(),
            "example.com/dep-foo",
            "cannot determine package name for \"example.com/dep-foo\"; set it explicitly with ':'\n",
        ),
        (
            tmp.path(),
            "example.com/dep-foo",
            concat!(
                "cannot determine package name for \"example.com/dep-foo\"; set it explicitly with ':'\n",
                "imports are unavailable because there is no cue.mod/module.cue file\n",
            ),
        ),
        (
            tmp.path(),
            "example.com/dep-foo@v0",
            "package example.com/dep-foo@v0: v0 is not a valid version to use as an argument; use a fully qualified version like v0.0.0, v0.latest, or @latest\n",
        ),
        (
            root.as_path(),
            "example.com/dep@v0:_",
            "invalid import path qualifier _ in \"example.com/dep@v0:_\"\n",
        ),
        (
            tmp.path(),
            "example.com/dep:_",
            "invalid import path qualifier _ in \"example.com/dep:_\"\n",
        ),
        (
            root.as_path(),
            "example.com/dep@v0:123",
            "cannot find package \"example.com/dep@v0\": no files in package directory with package name \"123\"\n",
        ),
        (
            root.as_path(),
            "example.com/dep@v0:",
            "scoped qualifier \"example.com/dep@v0:\" without file\n",
        ),
    ] {
        let output = run(dir, &host, &["export", target]);
        assert_eq!(output.status.code(), Some(1), "{target}: {output:?}");
        assert!(output.stdout.is_empty(), "{target}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            expected,
            "{target}"
        );
    }

    for (path, expected) in [
        (
            "example.com/dep-foo",
            concat!(
                "example.com/main@v0: import failed: cannot determine package name for \"example.com/dep-foo@v0\"; set it explicitly with ':':\n",
                "    ./a.cue:2:8\n",
            ),
        ),
        (
            "example.com/dep:123",
            concat!(
                "example.com/main@v0: import failed: cannot find package \"example.com/dep\": no files in package directory with package name \"123\":\n",
                "    ./a.cue:2:8\n",
            ),
        ),
        (
            "example.com/dep:_",
            concat!(
                "example.com/main@v0: import failed: _ is not a valid import path qualifier in \"example.com/dep:_\":\n",
                "    ./a.cue:2:8\n",
                "example.com/main@v0: import failed: cannot find package \"example.com/dep\": _ is not a valid import path qualifier in \"example.com/dep:_\":\n",
                "    ./a.cue:2:8\n",
            ),
        ),
    ] {
        write(
            &root,
            "a.cue",
            &format!("package main\nimport \"{path}\"\nx: 1\n"),
        );
        let output = run(&root, &host, &["export", "."]);
        assert_eq!(output.status.code(), Some(1), "{path}: {output:?}");
        assert!(output.stdout.is_empty(), "{path}");
        assert_eq!(String::from_utf8_lossy(&output.stderr), expected, "{path}");
    }

    let cache = base.join("cache");
    let output = run_with_cache(RunWithCacheArgs {
        root: &root,
        registry: &host,
        cache: &cache,
        args: &["export", "example.com/dep:*"],
    });
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(output.stdout, [] as [u8; 0]);
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        concat!(
            "build constraints exclude all CUE files in example.com/dep:*:\n",
            "    ../cache/mod/extract/example.com/dep@v0.1.0/pkg.cue: package is dep, want *\n",
        ),
    );
}

#[test]
fn registry_lookup_errors_on_package_arguments_use_the_unqualified_path() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    module(root, "app", "deps: \"example.com/dep@v0\": v: \"v0.1.0\"\n");
    for (package, expected) in [
        (
            "example.com/dep@v0:lib",
            "cannot find package \"example.com/dep@v0\": module example.com/dep@v0.1.0 not found\n",
        ),
        (
            "example.com/missing:lib",
            "cannot find package \"example.com/missing\": cannot expand module graph: module example.com/dep@v0.1.0 not found\n",
        ),
    ] {
        let output = run(root, "none", &["export", package]);
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(output.stdout, [] as [u8; 0]);
        assert_eq!(String::from_utf8_lossy(&output.stderr), expected);
    }
}

#[test]
fn registry_rate_limit_on_import_keeps_the_registry_message() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let registry = MockRegistry::start();
    registry.fail_oci_requests("TOOMANYREQUESTS", "retry in 10 minutes");
    let host = format!("{}+insecure", registry.host());
    module(root, "app", "deps: \"example.com/dep@v0\": v: \"v0.1.0\"\n");
    write(
        root,
        "a.cue",
        "package app\nimport lib \"example.com/dep\"\nvalue: lib.value\n",
    );
    write(
        root,
        "b.cue",
        "package app\nimport \"example.com/dep:dep\"\nother: dep.value\n",
    );
    let expected = format!(
        "example.com/app@v0: import failed: cannot find package \"example.com/dep\": module example.com/dep@v0.1.0 in registry \"{}\": 429 Too Many Requests: retry in 10 minutes:\n    ./a.cue:2:8\n",
        registry.host(),
    );
    let output = run(root, &host, &["export", "."]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, [] as [u8; 0]);
    assert_eq!(String::from_utf8_lossy(&output.stderr), expected);
}

#[test]
fn malformed_registry_is_checked_only_when_a_dependency_is_loaded() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let registry = MockRegistry::start();
    let host = format!("{}+insecure", registry.host());
    let bad_registry = "malformed!registry@url";
    module(root, "app", "deps: \"example.com/dep@v0\": v: \"v0.1.0\"\n");
    write(root, "main.cue", "package app\nresult: 1\n");
    assert_result(root, bad_registry, "1\n");
    push(PushArgs {
        registry: &registry,
        path: "example.com/dep",
        version: "v0.1.0",
        deps: "",
        source: "package dep\nvalue: 2\n",
    });
    write(
        root,
        "main.cue",
        "package app\nimport \"example.com/dep\"\nresult: dep.value\n",
    );

    let cache = tempfile::tempdir_in(root).unwrap();
    let cached = run_with_cache(RunWithCacheArgs {
        root,
        registry: &host,
        cache: cache.path(),
        args: &["export", "-e", "result"],
    });
    assert_eq!(cached.status.code(), Some(0));
    assert_eq!(cached.stderr, [] as [u8; 0]);
    assert_eq!(cached.stdout, b"2\n");
    let output = run_with_cache(RunWithCacheArgs {
        root,
        registry: bad_registry,
        cache: cache.path(),
        args: &["export", "-e", "result"],
    });
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, [] as [u8; 0]);
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        concat!(
            "example.com/app@v0: import failed: cannot find package \"example.com/dep\": ",
            "cannot fetch example.com/dep@v0.1.0: bad value for registry: ",
            "invalid registry \"malformed!registry@url\": invalid host name \"malformed!registry@url\" in registry:\n",
            "    ./main.cue:2:8\n",
        )
    );
}

#[test]
fn transitive_import_uses_main_version_and_dependency_default_major() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let registry = MockRegistry::start();
    let host = format!("{}+insecure", registry.host());
    for (root_version, expected) in [("v0.2.0", "2\n"), ("v0.0.1", "0\n")] {
        module(
            root,
            "main",
            &format!(
                r#"deps: {{
        "example.com/a@v0": v: "v0.1.0"
        "example.com/b@v0": v: "{root_version}"
        "example.com/b@v1": {{v: "v1.0.0", default: true}}
        }}
        "#
            ),
        );
        write(
            root,
            "main.cue",
            "package main\nimport \"example.com/a\"\nresult: a.value\n",
        );
        push(PushArgs {
            registry: &registry,
            path: "example.com/a",
            version: "v0.1.0",
            deps: "deps: \"example.com/b@v0\": v: \"v0.1.0\"\n",
            source: "package a\nimport \"example.com/b\"\nvalue: b.value\n",
        });
        push(PushArgs {
            registry: &registry,
            path: "example.com/b",
            version: "v0.1.0",
            deps: "",
            source: "package b\nvalue: 1\n",
        });
        push(PushArgs {
            registry: &registry,
            path: "example.com/b",
            version: "v0.2.0",
            deps: "",
            source: "package b\nvalue: 2\n",
        });
        push(PushArgs {
            registry: &registry,
            path: "example.com/b",
            version: "v1.0.0",
            deps: "",
            source: "package b\nvalue: 3\n",
        });
        push(PushArgs {
            registry: &registry,
            path: "example.com/b",
            version: "v0.0.1",
            deps: "",
            source: "package b\nvalue: 0\n",
        });
        assert_result(root, &host, expected);
    }
}

#[test]
fn transitive_import_expands_build_list_when_absent_from_roots() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let registry = MockRegistry::start();
    let host = format!("{}+insecure", registry.host());
    module(
        root,
        "main",
        r#"deps: {
        "example.com/a@v0": v: "v0.1.0"
        "example.com/c@v0": v: "v0.1.0"
    }
    "#,
    );
    write(
        root,
        "main.cue",
        "package main\nimport \"example.com/a\"\nresult: a.value\n",
    );
    push(PushArgs {
        registry: &registry,
        path: "example.com/a",
        version: "v0.1.0",
        deps: "deps: \"example.com/b@v0\": v: \"v0.1.0\"\n",
        source: "package a\nimport \"example.com/b\"\nvalue: b.value\n",
    });
    push(PushArgs {
        registry: &registry,
        path: "example.com/c",
        version: "v0.1.0",
        deps: "deps: \"example.com/b@v0\": v: \"v0.2.0\"\n",
        source: "package c\n",
    });
    push(PushArgs {
        registry: &registry,
        path: "example.com/b",
        version: "v0.1.0",
        deps: "",
        source: "package b\nvalue: 1\n",
    });
    push(PushArgs {
        registry: &registry,
        path: "example.com/b",
        version: "v0.2.0",
        deps: "",
        source: "package b\nvalue: 2\n",
    });
    assert_result(root, &host, "2\n");
}

fn push_versioned_package(registry: &MockRegistry, version: &str, value: i32) {
    let major = version.split('.').next().unwrap();
    let modfile =
        format!("module: \"example.com/versioned@{major}\"\nlanguage: version: \"v0.18.0\"\n");
    let source = format!("package lib\nvalue: {value}\n");
    let default_source = format!("package plain\nvalue: {value}\n");
    registry.push_module(
        "example.com/versioned",
        version,
        &[
            ("cue.mod/module.cue", modfile.as_str()),
            ("sub/pkg.cue", source.as_str()),
            ("plain/pkg.cue", default_source.as_str()),
        ],
    );
}

#[test]
fn absolute_package_resolves_exact_version_in_subdirectory() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let registry = MockRegistry::start();
    let host = format!("{}+insecure", registry.host());
    push_versioned_package(&registry, "v0.1.0", 1);
    push_versioned_package(&registry, "v0.1.2", 2);
    let args = [
        "export",
        "-e",
        "value",
        "example.com/versioned/sub@v0.1.0:lib",
    ];
    for registry in [host.as_str(), "none"] {
        let output = run_with_cache(RunWithCacheArgs {
            root: tmp.path(),
            registry,
            cache: cache.path(),
            args: &args,
        });
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert_eq!(output.stdout, b"1\n");
        assert_eq!(output.stderr, [] as [u8; 0]);
    }
}

#[test]
fn package_major_only_requires_working_module() {
    let tmp = tempfile::tempdir().unwrap();
    let output = run(
        tmp.path(),
        "none",
        &["export", "example.com/versioned/sub@v0:lib"],
    );
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, [] as [u8; 0]);
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "package example.com/versioned/sub@v0:lib: v0 is not a valid version to use as an argument; use a fully qualified version like v0.0.0, v0.latest, or @latest\n"
    );
}

#[test]
fn absolute_package_cannot_be_combined_with_another_package() {
    let tmp = tempfile::tempdir().unwrap();
    let output = run(
        tmp.path(),
        "none",
        &["export", "example.com/versioned/sub@v0.1.0:lib", "."],
    );
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, [] as [u8; 0]);
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "only a single package with absolute version may be specified\n"
    );
}

#[test]
fn absolute_package_reports_a_missing_qualifier_match() {
    let tmp = tempfile::tempdir().unwrap();
    let registry = MockRegistry::start();
    let host = format!("{}+insecure", registry.host());
    push_versioned_package(&registry, "v0.1.0", 1);
    let output = run(
        tmp.path(),
        &host,
        &["export", "example.com/versioned/sub@v0.1.0:bad"],
    );
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, [] as [u8; 0]);
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "cannot find package \"example.com/versioned/sub@v0\": no files in package directory with package name \"bad\"\n"
    );
}

#[test]
fn absolute_package_counts_only_excluded_files_with_the_requested_package_name() {
    let tmp = tempfile::tempdir().unwrap();
    let registry = MockRegistry::start();
    let host = format!("{}+insecure", registry.host());
    registry.push_module(
        "example.com/dep",
        "v0.1.0",
        &[
            (
                "cue.mod/module.cue",
                "module: \"example.com/dep@v0\"\nlanguage: version: \"v0.18.0\"\n",
            ),
            ("onlytest/a_test.cue", "package onlytest\nx: 1\n"),
            ("onlytest/wrong_tool.cue", "package other\nx: 1\n"),
            ("onlytool/a_tool.cue", "package onlytool\nx: 1\n"),
            ("onlytool/wrong_test.cue", "package other\nx: 1\n"),
        ],
    );
    for package in ["onlytest", "onlytool"] {
        let target = format!("example.com/dep/{package}@v0.1.0");
        let output = run(tmp.path(), &host, &["export", &target]);
        assert_eq!(output.status.code(), Some(1), "{target}: {output:?}");
        assert!(output.stdout.is_empty(), "{target}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            format!(
                "cannot find package \"example.com/dep/{package}@v0\": no files in package directory with package name \"{package}\" (1 files were excluded)\n"
            ),
        );
    }
}

#[test]
fn absolute_package_version_queries_report_exact_errors() {
    let tmp = tempfile::tempdir().unwrap();
    for (target, expected) in [
        (
            "example.com/versioned/sub@v0.1.99:lib",
            "cannot find module providing package example.com/versioned/sub@v0.1.99:lib\n",
        ),
        (
            "example.com/versioned/sub@v9.latest:lib",
            "cannot find module providing package example.com/versioned/sub@v9.latest:lib\n",
        ),
        (
            "example.com/versioned/sub@v0.1.0+build:lib",
            "build version suffixes not supported (example.com/versioned/sub@v0.1.0+build)\n",
        ),
        (
            "example.com/versioned/sub@v0.1.0.latest:lib",
            "cannot use .latest on canonical version \"v0.1.0.latest\"\n",
        ),
        (
            "example.com/versioned/sub@bad.latest:lib",
            "invalid version specified \"bad.latest\"\n",
        ),
        (
            "example.com/versioned/sub@bogus:lib",
            "\"example.com/versioned/sub@bogus\" does not specify a valid semantic version\n",
        ),
        (
            "example.com/versioned/sub/@latest:lib",
            "malformed import path \"example.com/versioned/sub/:lib\": trailing slash\n",
        ),
        (
            "example.com/versioned/sub:lib@v0.1.0",
            "malformed import path \"example.com/versioned/sub:lib@v0.1.0\": package qualifier must not contain a version; use path@version:qualifier syntax\n",
        ),
    ] {
        let output = run(tmp.path(), "none", &["export", target]);
        assert_eq!(output.status.code(), Some(1), "{target}");
        assert!(output.stdout.is_empty(), "{target}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            expected,
            "{target}"
        );
    }
}

#[test]
fn absolute_package_reports_cache_setup_on_first_registry_use() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join("notdir");
    fs::write(&cache, "").unwrap();
    let cache_error = format!("\"{}\" is not a directory\n", cache.display());
    for (target, expected) in [
        (
            "example.com/thing@v0.1.0",
            format!("cannot fetch example.com/thing@v0.1.0: {cache_error}"),
        ),
        ("example.com/thing@latest", cache_error),
        (
            "example.com/thing@bad",
            "\"example.com/thing@bad\" does not specify a valid semantic version\n".to_owned(),
        ),
    ] {
        let output = run_with_cache(RunWithCacheArgs {
            root: tmp.path(),
            registry: "none",
            cache: &cache,
            args: &["export", target],
        });
        assert_eq!(output.status.code(), Some(1), "{target}");
        assert!(output.stdout.is_empty(), "{target}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            expected,
            "{target}"
        );
    }
}

#[test]
fn absolute_package_validates_the_published_module_file() {
    let tmp = tempfile::tempdir().unwrap();
    let registry = MockRegistry::start();
    let host = format!("{}+insecure", registry.host());
    registry.push_module(
        "example.com/broken",
        "v0.1.0",
        &[
            (
                "cue.mod/module.cue",
                "module: \"\"\nlanguage: version: \"v0.18.0\"\n",
            ),
            ("pkg.cue", "package broken\nvalue: 10\n"),
        ],
    );
    let output = run(tmp.path(), &host, &["export", "example.com/broken@v0.1.0"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, [] as [u8; 0]);
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "invalid module file cue.mod/module.cue: empty module path\n"
    );
}

#[test]
fn absolute_package_suggests_mod_fix_for_a_missing_language_version() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path().join("work");
    let cache = tmp.path().join("cache");
    module(&work, "main", "");
    let dep = cache.join("mod/extract/example.com/badmod@v0.1.0");
    write(
        &dep,
        "cue.mod/module.cue",
        "module: \"example.com/badmod@v0\"\n",
    );
    write(&dep, "b.cue", "package badmod\nx: 1\n");

    let output = run_with_cache(RunWithCacheArgs {
        root: &work,
        registry: "none",
        cache: &cache,
        args: &["export", "example.com/badmod@v0.1.0"],
    });
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, [] as [u8; 0]);
    assert_eq!(
        output.stderr,
        b"no language version declared in module.cue; run 'cue mod fix'\n"
    );
}

#[test]
fn absolute_package_reports_an_invalid_working_module_file_before_fetching() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let module_file = "cue.mod/module.cue";
    write(
        &root,
        module_file,
        "module: \"\"\nlanguage: version: \"v0.18.0\"\n",
    );
    let output = run(&root, "none", &["export", "example.com/dep@v0.1.0:lib"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, [] as [u8; 0]);
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        format!(
            "invalid module file {}: empty module path\n",
            root.join(module_file).display()
        ),
    );
}

#[test]
fn absolute_package_rejects_empty_and_underscore_qualifiers() {
    let tmp = tempfile::tempdir().unwrap();
    let registry = MockRegistry::start();
    let host = format!("{}+insecure", registry.host());
    push_versioned_package(&registry, "v0.1.0", 1);
    for (target, expected) in [
        (
            "example.com/versioned/sub@v0.1.0:",
            "scoped qualifier \"example.com/versioned/sub@v0.1.0:\" without file\n",
        ),
        (
            "example.com/versioned/sub@v0.1.0:_",
            concat!(
                "_ is not a valid import path qualifier in \"example.com/versioned/sub@v0:_\"\n",
                "cannot find package \"example.com/versioned/sub@v0\": _ is not a valid import path qualifier in \"example.com/versioned/sub@v0:_\"\n"
            ),
        ),
    ] {
        let output = run(tmp.path(), &host, &["export", target]);
        assert_eq!(output.status.code(), Some(1), "{target}");
        assert!(output.stdout.is_empty(), "{target}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            expected,
            "{target}"
        );
    }
}

#[test]
fn absolute_package_rejects_a_wildcard_as_a_package_name() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let work = root.join("work");
    fs::create_dir(&work).unwrap();
    let cache = root.join("cache");
    let registry = MockRegistry::start();
    let host = format!("{}+insecure", registry.host());
    push_versioned_package(&registry, "v0.1.0", 1);
    let args = ["export", "example.com/versioned/sub@v0.1.0:*"];
    let output = run_with_cache(RunWithCacheArgs {
        root: &work,
        registry: &host,
        cache: &cache,
        args: &args,
    });
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, [] as [u8; 0]);
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        concat!(
            "build constraints exclude all CUE files in example.com/versioned/sub@v0:*:\n",
            "    ../cache/mod/extract/example.com/versioned@v0.1.0/sub/pkg.cue: package is lib, want *\n"
        )
    );
}

#[test]
fn absolute_wildcard_reports_each_excluded_file_in_filename_order() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let work = root.join("work");
    module(&work, "main", "");
    for (files, reasons) in [
        (
            &[("b.cue", "y: 2\n")][..],
            &[("b.cue", "no package name")][..],
        ),
        (
            &[
                (".hidden.cue", "package ign2\n"),
                ("_hidden.cue", "package ign2\n"),
                ("a.cue", "@if(foo)\npackage ign2\nx: 1\n"),
                ("b.cue", "y: 2\n"),
                ("c.cue", "@ignore()\npackage ign2\n"),
                ("d_test.cue", "package ign2\n"),
                ("e_tool.cue", "package ign2\n"),
                ("f.cue", "package ign2\n"),
                ("g.cue", "@ignore()\ny: 3\n"),
                ("h.json", "{}"),
            ][..],
            &[
                (".hidden.cue", "filename starts with a '.'"),
                ("_hidden.cue", "filename starts with a '_'"),
                ("a.cue", "@if(foo) did not match"),
                ("b.cue", "no package name"),
                ("c.cue", "@ignore() attribute found"),
                ("d_test.cue", "package is ign2, want *"),
                ("e_tool.cue", "package is ign2, want *"),
                ("f.cue", "package is ign2, want *"),
                ("g.cue", "no package name"),
            ][..],
        ),
    ] {
        let cache = tempfile::tempdir_in(&root).unwrap();
        let dep = cache.path().join("mod/extract/example.com/ign2@v0.1.0");
        module(&dep, "ign2", "");
        for (path, source) in files {
            write(&dep, path, source);
        }
        let output = run_with_cache(RunWithCacheArgs {
            root: &work,
            registry: "none",
            cache: cache.path(),
            args: &["export", "-t", "foo", "example.com/ign2@v0.1.0:*"],
        });
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(output.stdout, [] as [u8; 0]);
        let prefix = dep.strip_prefix(&root).unwrap().display();
        let mut expected =
            "build constraints exclude all CUE files in example.com/ign2@v0:*:\n".to_owned();
        for (path, reason) in reasons {
            let _ = writeln!(expected, "    ../{prefix}/{path}: {reason}");
        }
        assert_eq!(String::from_utf8_lossy(&output.stderr), expected);
    }
}

#[test]
fn absolute_package_does_not_treat_prereleases_as_file_extensions() {
    let tmp = tempfile::tempdir().unwrap();
    let registry = MockRegistry::start();
    let host = format!("{}+insecure", registry.host());
    push_versioned_package(&registry, "v0.1.0-rc.cue", 1);
    push_versioned_package(&registry, "v0.1.0-rc.json", 2);
    for (target, expected) in [
        ("example.com/versioned/plain@v0.1.0-rc.cue", "1\n"),
        ("example.com/versioned/plain@v0.1.0-rc.json", "2\n"),
    ] {
        let output = run(tmp.path(), &host, &["export", "-e", "value", target]);
        assert_eq!(output.status.code(), Some(0), "{target}: {output:?}");
        assert_eq!(output.stdout, expected.as_bytes(), "{target}");
        assert!(output.stderr.is_empty(), "{target}");
    }
}

#[test]
fn absolute_package_resolves_version_queries() {
    let tmp = tempfile::tempdir().unwrap();
    let registry = MockRegistry::start();
    let host = format!("{}+insecure", registry.host());
    for (version, value) in [
        ("v0.1.0", 1),
        ("v0.1.2", 2),
        ("v0.2.0", 3),
        ("v1.0.0", 4),
        ("v2.0.0-pre", 5),
    ] {
        push_versioned_package(&registry, version, value);
    }
    for (target, expected) in [
        ("example.com/versioned/sub@v0.1:lib", "2\n"),
        ("example.com/versioned/sub@v0.1.latest:lib", "2\n"),
        ("example.com/versioned/sub@v1.latest:lib", "4\n"),
        ("example.com/versioned/sub@v2.latest:lib", "5\n"),
        ("example.com/versioned/plain@latest", "4\n"),
    ] {
        let output = run(tmp.path(), &host, &["export", "-e", "value", target]);
        assert_eq!(output.status.code(), Some(0), "{target}: {output:?}");
        assert_eq!(output.stdout, expected.as_bytes(), "{target}");
        assert!(output.stderr.is_empty(), "{target}");
    }
}

#[test]
fn absolute_package_reports_ambiguity_between_modules() {
    let tmp = tempfile::tempdir().unwrap();
    let registry = MockRegistry::start();
    let host = format!("{}+insecure", registry.host());
    push_versioned_package(&registry, "v0.2.0", 3);
    push_versioned_package(&registry, "v1.0.0", 4);
    push(PushArgs {
        registry: &registry,
        path: "example.com/versioned/sub",
        version: "v0.2.0",
        deps: "",
        source: "package lib\nvalue: 10\n",
    });
    for (target, candidate) in [
        (
            "example.com/versioned/sub@v0.2.0:lib",
            "example.com/versioned@v0 v0.2.0 (sub)",
        ),
        (
            "example.com/versioned/sub@latest:lib",
            "example.com/versioned@v1 v1.0.0 (sub)",
        ),
    ] {
        let output = run(tmp.path(), &host, &["export", target]);
        assert_eq!(output.status.code(), Some(1), "{target}");
        assert!(output.stdout.is_empty(), "{target}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            format!(
                "ambiguous import: found package {target} in multiple locations:\n\texample.com/versioned/sub@v0 v0.2.0 (.)\n\t{candidate}\n"
            ),
            "{target}"
        );
    }
}

#[test]
fn main_module_requires_a_language_version() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "main.cue", "package main\nresult: 42\n");
    write(
        root,
        "cue.mod/module.cue",
        "module: \"example.com/main@v0\"\n",
    );

    assert_load_error(
        root,
        "no language version declared in module.cue; run 'cue mod fix'\n",
    );
    let output = run(root, "none", &["vet"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, [] as [u8; 0]);
    assert_eq!(
        output.stderr,
        b"no language version declared in module.cue; run 'cue mod fix'\n"
    );
}

#[test]
fn main_module_schema_and_default_majors_are_validated() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "main.cue", "package main\nresult: 42\n");

    for (source, expected) in [
        (
            "language: version: \"v0.18.0\"\nfoo: 1\n",
            "foo: field not allowed:\n    ./cue.mod/module.cue:3:1\n".to_owned(),
        ),
        (
            "language: version: \"v0.99.0\"\n",
            "language version \"v0.99.0\" declared in module.cue is too new for current language version \"v0.18.0\"\n".to_owned(),
        ),
        (
            concat!(
                "language: version: \"v0.18.0\"\n",
                "deps: \"example.com/dep@v0\": {v: \"v0.1.0\", default: true}\n",
                "deps: \"example.com/dep@v1\": {v: \"v1.0.0\", default: true}\n",
            ),
            format!(
                "invalid module file {}: multiple default major versions found for example.com/dep\n",
                root.join("cue.mod/module.cue").display()
            ),
        ),
    ] {
        write(
            &root,
            "cue.mod/module.cue",
            &format!("module: \"example.com/main@v0\"\n{source}"),
        );
        for command in ["eval", "export", "vet"] {
            let output = run(&root, "none", &[command]);
            assert_eq!(output.status.code(), Some(1), "{command}: {output:?}");
            assert!(output.stdout.is_empty(), "{command}: {output:?}");
            assert_eq!(String::from_utf8_lossy(&output.stderr), expected, "{command}");
        }
    }
}

#[test]
fn a_misplaced_package_version_reports_module_lookup_context() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    module(root, "main", "");
    let output = run(root, "none", &["export", "example.com/dep/lib:lib@v0.1.0"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, [] as [u8; 0]);
    assert_eq!(
        output.stderr,
        b"cannot find package \"example.com/dep/lib\": malformed import path \"example.com/dep/lib:lib@v0.1.0\": package qualifier must not contain a version; use path@version:qualifier syntax\n"
    );
}

#[test]
fn an_empty_version_reports_the_missing_package_name_first() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let target = "example.com/dep/lib@";
    let name_error =
        "cannot determine package name for \"example.com/dep/lib@\"; set it explicitly with ':'";
    let path_error = "malformed import path \"example.com/dep/lib@\": invalid char '@'";
    let standalone = format!("{name_error}\n{path_error}\n");
    let in_module = format!("{name_error}\ncannot find package \"{target}\": {path_error}\n");

    for expected in [standalone, in_module] {
        let output = run(root, "none", &["export", target]);
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(output.stdout, [] as [u8; 0]);
        assert_eq!(String::from_utf8_lossy(&output.stderr), expected);
        module(root, "main", "");
    }
}

#[test]
fn an_absolute_filesystem_path_is_normalized_before_version_resolution() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let parent_steps = std::iter::repeat_n("../", root.ancestors().count() - 1).collect::<String>();
    let expected =
        format!("malformed import path \"./{parent_steps}abs/path\": invalid path element \".\"\n");
    let output = run(&root, "none", &["export", "/abs/path@v0.1.0"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, [] as [u8; 0]);
    assert_eq!(String::from_utf8_lossy(&output.stderr), expected);
}

#[test]
fn a_slash_after_a_version_is_a_file_argument() {
    let dir = tempfile::tempdir().unwrap();
    let target = "example.com/dep/lib@v0.1.0/x";
    for source in [None, Some("x: 1\n")] {
        if let Some(source) = source {
            write(dir.path(), target, source);
        }
        let output = run(dir.path(), "none", &["export", target]);
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(output.stdout, [] as [u8; 0]);
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            format!("no encoding specified for file \"{target}\"\n")
        );
    }
}

#[test]
fn a_wildcard_after_a_version_is_a_file_argument() {
    let dir = tempfile::tempdir().unwrap();
    module(dir.path(), "main", "");
    for (target, expected) in [
        ("example.com/dep@v0.1.0/...", "unknown file extension .\n"),
        (
            "example.com/dep@v0.1.0/file.bad",
            "unknown file extension .bad\n",
        ),
    ] {
        let output = run(dir.path(), "none", &["export", target]);
        assert_eq!(output.status.code(), Some(1), "{target}: {output:?}");
        assert!(output.stdout.is_empty(), "{target}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            expected,
            "{target}"
        );
    }

    let target = "example.com/dep@v0.1.0/file.cue";
    write(dir.path(), target, "package data\nx: 3\n");
    let output = run(dir.path(), "none", &["export", target]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, b"{\n    \"x\": 3\n}\n");
    assert_eq!(output.stderr, [] as [u8; 0]);
}

#[test]
fn loading_from_inside_cue_mod_reports_the_working_directory_error() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    module(root, "main", "");
    write(root, "main.cue", "package main\nresult: 42\n");

    for target in [".", "..", "../main.cue"] {
        let output = run(&root.join("cue.mod"), "none", &["export", target]);
        assert_eq!(output.status.code(), Some(1), "{target}: {output:?}");
        assert!(output.stdout.is_empty(), "{target}: {output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            "cannot load packages inside the cue.mod directory\n",
            "{target}"
        );
    }
}

#[test]
fn an_explicit_default_qualifier_has_no_absolute_package_dependency() {
    let dir = tempfile::tempdir().unwrap();
    let registry = MockRegistry::start();
    let host = format!("{}+insecure", registry.host());
    registry.push_module(
        "example.com/dep",
        "v0.1.0",
        &[
            (
                "cue.mod/module.cue",
                "module: \"example.com/dep@v0\"\nlanguage: version: \"v0.18.0\"\n",
            ),
            ("root.cue", "package dep\nvalue: 1\n"),
        ],
    );
    registry.push_module(
        "example.com/q",
        "v0.1.0",
        &[
            (
                "cue.mod/module.cue",
                "module: \"example.com/q@v0\"\nlanguage: version: \"v0.18.0\"\n",
            ),
            ("lib/lib.cue", "package lib\nvalue: 2\n"),
        ],
    );
    for (target, path) in [
        ("example.com/dep@v0.1.0:dep", "example.com/dep@v0"),
        ("example.com/q/lib@v0.1.0:lib", "example.com/q/lib@v0"),
        ("example.com/dep@latest:dep", "example.com/dep@v0"),
    ] {
        let output = run(dir.path(), &host, &["export", target]);
        assert_eq!(output.status.code(), Some(1), "{target}: {output:?}");
        assert!(output.stdout.is_empty(), "{target}: {output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            format!("no dependency found for package \"{path}\"\n")
        );
    }
}

#[test]
fn invalid_working_module_is_reported_for_nested_packages_and_data_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "cue.mod/module.cue",
        "module: \"example.com/main@v0\"\n",
    );
    module(&root.join("sub"), "sub", "");
    write(root, "sub/main.cue", "package sub\nresult: 42\n");
    write(root, "data.json", "{\"result\": 42}\n");

    for target in ["./sub", "sub/main.cue", "data.json"] {
        let output = run(root, "none", &["export", target]);
        assert_eq!(output.status.code(), Some(1), "{target}: {output:?}");
        assert_eq!(output.stdout, [] as [u8; 0]);
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            "no language version declared in module.cue; run 'cue mod fix'\n",
            "{target}"
        );
    }
}
