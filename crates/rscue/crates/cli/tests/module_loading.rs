//! Package loading cases checked against Go cue v0.18.0.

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
    run_with_cache(root, registry, cache.path(), args)
}

fn run_with_cache(root: &Path, registry: &str, cache: &Path, args: &[&str]) -> Output {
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
        assert!(output.stderr.is_empty());
    }
}

fn assert_load_error(root: &Path, expected: &str) {
    for command in ["export", "eval"] {
        let output = run(root, "none", &[command, "-e", "result"]);
        assert_eq!(output.status.code(), Some(1), "{command}: {output:?}");
        assert!(output.stdout.is_empty());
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
    write(&root, "main.cue", "package main\nimport \"example.com/repl@v0\"\nresult: repl.v\n");
    let missing = format!(
        "open {}: no such file or directory",
        base.join("repl/cue.mod/module.cue").display()
    );
    assert_load_error(&root, &format!("import failed: {missing}:\n    ./main.cue:2:8\n"));

    write(&base, "repl/cue.mod/module.cue", "module: \"example.com/repl@v0\"\n");
    assert_load_error(
        &root,
        "import failed: example.com/repl@v0: no language version declared in module.cue:\n    ./main.cue:2:8\n",
    );

    module(&base.join("repl"), "repl", "deps: \"example.com/sub\": v: \"v0.1.0\"\n");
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
    write(&root, "main.cue", "package main\nimport \"example.com/missing@v0\"\nresult: missing.v\n");
    let prefix = "example.com/main@v0: import failed: cannot find package \"example.com/missing@v0\": cannot expand module graph: replacement directory \"../repl\"";
    assert_load_error(
        &root,
        &format!("{prefix}: open {}: no such file or directory:\n    ./main.cue:2:8\n", base.join("repl/cue.mod/module.cue").display()),
    );

    write(&base, "repl/cue.mod/module.cue", "module: \"example.com/repl@v0\"\n");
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
    assert_load_error(&root, &format!("read {}: is a directory\n", local.display()));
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
        assert!(output.stdout.is_empty());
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
    write(&target, "b.cue", "package b\nimport \"example.com/b/sub\"\nval: sub.v\n");
    write(&target, "sub/sub.cue", "package sub\nv: \"from-b-sub\"\n");
    module(&root, "main", "");
    write(
        &root,
        "cue.mod/local-module.cue",
        "deps: \"example.com/a@v0\": {v: \"v0.1.0\", replaceWith: \"example.com/b@v0.1.0\"}\n",
    );
    write(&root, "main.cue", "package main\nimport \"example.com/a@v0:b\"\nx: b.val\n");
    for (command, expected) in [
        ("export", "{\n    \"x\": \"from-b-sub\"\n}\n"),
        ("eval", "x: \"from-b-sub\"\n"),
    ] {
        let output = run_with_cache(&root, "none", &cache, &[command]);
        assert_eq!(output.status.code(), Some(0), "{command}: {output:?}");
        assert_eq!(output.stdout, expected.as_bytes());
        assert!(output.stderr.is_empty());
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

fn push(registry: &MockRegistry, path: &str, version: &str, deps: &str, source: &str) {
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
        push(
            &registry,
            "example.com/a",
            "v0.1.0",
            "deps: \"example.com/b@v0\": v: \"v0.1.0\"\n",
            "package a\nimport \"example.com/b\"\nvalue: b.value\n",
        );
        push(
            &registry,
            "example.com/b",
            "v0.1.0",
            "",
            "package b\nvalue: 1\n",
        );
        push(
            &registry,
            "example.com/b",
            "v0.2.0",
            "",
            "package b\nvalue: 2\n",
        );
        push(
            &registry,
            "example.com/b",
            "v1.0.0",
            "",
            "package b\nvalue: 3\n",
        );
        push(
            &registry,
            "example.com/b",
            "v0.0.1",
            "",
            "package b\nvalue: 0\n",
        );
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
    push(
        &registry,
        "example.com/a",
        "v0.1.0",
        "deps: \"example.com/b@v0\": v: \"v0.1.0\"\n",
        "package a\nimport \"example.com/b\"\nvalue: b.value\n",
    );
    push(
        &registry,
        "example.com/c",
        "v0.1.0",
        "deps: \"example.com/b@v0\": v: \"v0.2.0\"\n",
        "package c\n",
    );
    push(
        &registry,
        "example.com/b",
        "v0.1.0",
        "",
        "package b\nvalue: 1\n",
    );
    push(
        &registry,
        "example.com/b",
        "v0.2.0",
        "",
        "package b\nvalue: 2\n",
    );
    assert_result(root, &host, "2\n");
}
