//! `cuenv query` lists the projects and tasks of a module as JSON.

#[path = "../src/test_git.rs"]
mod test_git;

use serde_json::{Value, json};
use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const WORKSPACE: &str = r#"package cuenv

name:        "workspace"
displayName: "The workspace"
group:       "platform"
let _t = tasks
tasks: {
	codegen: {command: "echo", args: ["generate"], hermetic: false, inputs: ["schema/**"]}
	build: {
		command:     "echo"
		args:        ["build"]
		dependsOn:   [_t.codegen]
		inputs:      ["src/**", {cuenvFiles: "module", paths: ["Cargo.toml"]}]
		outputs:     ["dist/app"]
		labels:      ["ci", "rust"]
		description: "Build the app"
		cache: mode: "read-write"
	}
	test: {command: "echo", args: ["test"], dependsOn: [_t.build], inputs: ["tests/**"], labels: ["ci"], hermetic: false}
	deploy: {
		command: "echo"
		hermetic: false
		params: positional: [{description: "Where to deploy", required: true}]
	}
	checks: {
		type:        "group"
		description: "Cheap checks"
		fmt:  {command: "echo", args: ["fmt"], hermetic: false, labels: ["ci"]}
		docs: {command: "echo", args: ["docs"], hermetic: false}
	}
	release: [
		{command: "echo", args: ["one"], hermetic: false},
		{command: "echo", args: ["two"], hermetic: false},
	]
}
"#;

const APP: &str = r#"package cuenv

name: "app"
tasks: serve: {command: "echo", args: ["serve"], hermetic: false, inputs: ["src/**"], labels: ["ci"]}
"#;

fn module() -> TestResult<tempfile::TempDir> {
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    fs::create_dir(root.join("cue.mod"))?;
    fs::write(
        root.join("cue.mod/module.cue"),
        "module: \"example.com/query\"\nlanguage: version: \"v0.18.0\"\n",
    )?;
    fs::create_dir(root.join("workspace"))?;
    fs::write(root.join("workspace/env.cue"), WORKSPACE)?;
    fs::create_dir(root.join("app"))?;
    fs::write(root.join("app/env.cue"), APP)?;
    Ok(directory)
}

fn query(directory: &Path, arguments: &[&str]) -> TestResult<Output> {
    Ok(Command::new(env!("CARGO_BIN_EXE_cuenv"))
        .arg("query")
        .args(arguments)
        .current_dir(directory)
        .env("HOME", directory.join(".test-home"))
        .env("CUENV_CACHE_DIR", directory.join(".test-home/cache"))
        .output()?)
}

fn json_of(directory: &Path, arguments: &[&str]) -> TestResult<Value> {
    let output = query(directory, arguments)?;
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn names(value: &Value, list: &str) -> Vec<String> {
    let entries = value[list].as_array().map_or(&[][..], Vec::as_slice);
    entries
        .iter()
        .map(|entry| {
            let name = entry["name"].as_str().unwrap_or_default();
            entry["project"]
                .as_str()
                .map_or_else(|| name.to_owned(), |project| format!("{project}:{name}"))
        })
        .collect()
}

#[test]
fn projects_are_listed_with_where_they_live() -> TestResult {
    let directory = module()?;
    assert_eq!(
        json_of(directory.path(), &["projects"])?,
        json!({
            "version": 1,
            "projects": [
                {"name": "app", "path": "app", "displayName": null, "group": null},
                {"name": "workspace", "path": "workspace", "displayName": "The workspace", "group": "platform"},
            ]
        })
    );
    assert_eq!(
        names(
            &json_of(directory.path(), &["projects", "--name", "work*"])?,
            "projects"
        ),
        ["workspace"]
    );
    Ok(())
}

#[test]
fn a_task_is_described_with_every_field() -> TestResult {
    let directory = module()?;
    let tasks = json_of(directory.path(), &["tasks", "--name", "build"])?;
    assert_eq!(
        tasks,
        json!({
            "version": 1,
            "tasks": [{
                "project": "workspace",
                "name": "build",
                "path": "workspace",
                "kind": "task",
                "labels": ["ci", "rust"],
                "dependsOn": ["codegen"],
                "inputs": [
                    {"kind": "path", "path": "src/**"},
                    {"kind": "files", "project": null, "paths": ["Cargo.toml"]},
                ],
                "outputs": ["dist/app"],
                "cacheMode": "read-write",
                "hermetic": true,
                "requiresArguments": false,
                "description": "Build the app",
            }]
        })
    );
    Ok(())
}

#[test]
fn groups_sequences_and_arguments_are_told_apart() -> TestResult {
    let directory = module()?;
    let tasks = json_of(directory.path(), &["tasks", "--project", "workspace"])?;
    let by_name = |name: &str| -> TestResult<&Value> {
        tasks["tasks"]
            .as_array()
            .and_then(|all| all.iter().find(|task| task["name"] == name))
            .ok_or_else(|| format!("no task {name}").into())
    };
    assert_eq!(by_name("checks")?["kind"], "group");
    assert_eq!(by_name("checks")?["description"], "Cheap checks");
    assert_eq!(by_name("checks")?["cacheMode"], Value::Null);
    assert_eq!(by_name("checks.fmt")?["kind"], "task");
    assert_eq!(by_name("release")?["kind"], "sequence");
    assert_eq!(by_name("deploy")?["requiresArguments"], true);
    assert_eq!(by_name("build")?["requiresArguments"], false);
    Ok(())
}

#[test]
fn filters_narrow_together_and_the_order_is_stable() -> TestResult {
    let directory = module()?;
    let all = json_of(directory.path(), &["tasks"])?;
    assert_eq!(
        names(&all, "tasks"),
        [
            "app:serve",
            "workspace:build",
            "workspace:checks",
            "workspace:checks.docs",
            "workspace:checks.fmt",
            "workspace:codegen",
            "workspace:deploy",
            "workspace:release",
            "workspace:test",
        ]
    );
    assert_eq!(
        names(
            &json_of(directory.path(), &["tasks", "--label", "ci"])?,
            "tasks"
        ),
        [
            "app:serve",
            "workspace:build",
            "workspace:checks.fmt",
            "workspace:test"
        ]
    );
    assert_eq!(
        names(
            &json_of(
                directory.path(),
                &["tasks", "--label", "ci", "--label", "rust"]
            )?,
            "tasks"
        ),
        ["workspace:build"]
    );
    assert_eq!(
        names(
            &json_of(
                directory.path(),
                &[
                    "tasks",
                    "--label",
                    "ci",
                    "--project",
                    "work*",
                    "--name",
                    "t*"
                ]
            )?,
            "tasks"
        ),
        ["workspace:test"]
    );
    assert_eq!(all, json_of(directory.path(), &["tasks"])?);
    let first = query(directory.path(), &["tasks"])?.stdout;
    assert_eq!(first, query(directory.path(), &["tasks"])?.stdout);
    Ok(())
}

#[test]
fn nothing_in_the_module_changes() -> TestResult {
    let directory = module()?;
    let before = snapshot(directory.path())?;
    query(directory.path(), &["tasks"])?;
    query(directory.path(), &["projects"])?;
    assert_eq!(before, snapshot(directory.path())?);
    Ok(())
}

fn snapshot(root: &Path) -> TestResult<Vec<String>> {
    let mut files = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory)? {
            let path = entry?.path();
            if path.is_dir() {
                pending.push(path);
            } else {
                files.push(path.strip_prefix(root)?.display().to_string());
            }
        }
    }
    files.sort();
    Ok(files)
}

#[test]
fn bad_input_fails_with_a_message_and_prints_no_json() -> TestResult {
    let directory = module()?;
    let glob = query(directory.path(), &["tasks", "--name", "[a"])?;
    assert!(!glob.status.success());
    assert_eq!(glob.stdout.len(), 0);
    assert!(String::from_utf8_lossy(&glob.stderr).contains("--name"));

    let outside = tempfile::tempdir()?;
    let nowhere = query(outside.path(), &["tasks"])?;
    assert!(!nowhere.status.success());
    assert_eq!(nowhere.stdout.len(), 0);

    let from = query(directory.path(), &["tasks", "--from", "main"])?;
    assert!(!from.status.success(), "--from needs --affected");
    Ok(())
}

/// A repository of two commits; the second changes only `app/src/main.rs`.
fn repository() -> TestResult<(tempfile::TempDir, String)> {
    let directory = module()?;
    let root = directory.path();
    fs::create_dir_all(root.join("app/src"))?;
    fs::create_dir_all(root.join("workspace/src"))?;
    fs::write(root.join("app/src/main.rs"), "one\n")?;
    fs::write(root.join("workspace/src/lib.rs"), "one\n")?;
    test_git::init_repository(root)?;
    let base = test_git::commit_all(root, "base")?;
    fs::write(root.join("app/src/main.rs"), "two\n")?;
    test_git::commit_all(root, "the app changes")?;
    Ok((directory, base))
}

#[test]
fn affected_follows_the_changed_files_across_projects() -> TestResult {
    let (directory, base) = repository()?;
    let projects = json_of(
        directory.path(),
        &["projects", "--affected", "--from", &base],
    )?;
    assert_eq!(names(&projects, "projects"), ["app", "workspace"]);

    // A task that declares no inputs cannot be shown to be unaffected, so it
    // is always selected, as `cuenv task --affected` selects it.
    let tasks = json_of(directory.path(), &["tasks", "--affected", "--from", &base])?;
    assert_eq!(
        names(&tasks, "tasks"),
        [
            "app:serve",
            "workspace:checks",
            "workspace:checks.docs",
            "workspace:checks.fmt",
            "workspace:deploy",
            "workspace:release",
        ]
    );

    let unchanged = json_of(directory.path(), &["tasks", "--affected", "--from", "HEAD"])?;
    assert!(
        !names(&unchanged, "tasks").contains(&"app:serve".to_owned()),
        "nothing changed since HEAD"
    );
    Ok(())
}
