//! `cuenv task --graph` draws the task graph and runs nothing.

#[path = "../src/test_git.rs"]
mod test_git;

use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

/// `ship` needs `build` and `test`, which both need `codegen`. Every task
/// writes a file when it runs, so the tests can see that none did.
const PROJECT: &str = r#"package cuenv

name: "graph"
let _t = tasks
tasks: {
	codegen: {command: "touch", args: ["ran-codegen"], hermetic: false, inputs: ["schema/**"]}
	build: {command: "touch", args: ["ran-build"], hermetic: false, dependsOn: [_t.codegen], inputs: ["src/**"], labels: ["ci"]}
	test: {command: "touch", args: ["ran-test"], hermetic: false, dependsOn: [_t.codegen], inputs: ["src/**"], labels: ["ci"]}
	ship: {command: "touch", args: ["ran-ship"], hermetic: false, dependsOn: [_t.build, _t.test], inputs: ["deploy/**"]}
	lint: {command: "touch", args: ["ran-lint"], hermetic: false, inputs: ["lint/**"]}
	checks: {
		type: "group"
		fmt: {command: "touch", args: ["ran-fmt"], hermetic: false}
		docs: {command: "touch", args: ["ran-docs"], hermetic: false}
	}
	release: [
		{command: "touch", args: ["ran-step-0"], hermetic: false},
		{command: "touch", args: ["ran-step-1"], hermetic: false},
	]
}
"#;

fn module() -> TestResult<tempfile::TempDir> {
    let directory = tempfile::tempdir()?;
    fs::create_dir(directory.path().join("cue.mod"))?;
    fs::write(
        directory.path().join("cue.mod/module.cue"),
        "module: \"example.com/graph\"\nlanguage: version: \"v0.18.0\"\n",
    )?;
    fs::write(directory.path().join("env.cue"), PROJECT)?;
    Ok(directory)
}

fn run(directory: &Path, arguments: &[&str]) -> TestResult<Output> {
    Ok(Command::new(env!("CARGO_BIN_EXE_cuenv"))
        .arg("task")
        .args(arguments)
        .current_dir(directory)
        .env("HOME", directory.join(".test-home"))
        .env("CUENV_CACHE_DIR", directory.join(".test-home/cache"))
        .output()?)
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn drawn(arguments: &[&str]) -> TestResult<String> {
    let directory = module()?;
    let output = run(directory.path(), arguments)?;
    assert!(
        output.status.success(),
        "{}{}",
        stdout(&output),
        String::from_utf8_lossy(&output.stderr)
    );
    let ran: Vec<_> = fs::read_dir(directory.path())?
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("ran-"))
        .collect();
    assert!(ran.is_empty(), "--graph ran a task: {ran:?}");
    Ok(stdout(&output))
}

#[test]
fn the_tree_shows_what_a_task_needs_and_runs_nothing() -> TestResult {
    assert_eq!(
        drawn(&["ship", "--graph"])?,
        "\
ship
├── build
│   └── codegen
└── test
    └── codegen (*)
"
    );
    Ok(())
}

#[test]
fn dot_and_mermaid_are_byte_stable() -> TestResult {
    let dot = drawn(&["ship", "--graph", "--format", "dot"])?;
    assert_eq!(
        dot,
        "\
digraph tasks {
  rankdir=LR;
  node [shape=box];
  \"build\";
  \"codegen\";
  \"ship\";
  \"test\";
  \"build\" -> \"ship\";
  \"codegen\" -> \"build\";
  \"codegen\" -> \"test\";
  \"test\" -> \"ship\";
}
"
    );
    assert_eq!(dot, drawn(&["ship", "--graph", "--format", "dot"])?);

    assert_eq!(
        drawn(&["ship", "--graph", "--format", "mermaid"])?,
        "\
flowchart LR
  n0[\"build\"]
  n1[\"codegen\"]
  n2[\"ship\"]
  n3[\"test\"]
  n0 --> n2
  n1 --> n0
  n1 --> n3
  n3 --> n2
"
    );
    Ok(())
}

#[test]
fn groups_and_sequences_appear_as_the_tasks_that_run() -> TestResult {
    assert_eq!(drawn(&["checks", "--graph"])?, "checks.docs\nchecks.fmt\n");
    assert_eq!(
        drawn(&["release", "--graph"])?,
        "\
release[1]
└── release[0]
"
    );
    Ok(())
}

#[test]
fn a_label_draws_the_tasks_that_carry_it_without_a_stand_in_root() -> TestResult {
    assert_eq!(
        drawn(&["--label", "ci", "--graph"])?,
        "\
build
└── codegen
test
└── codegen (*)
"
    );
    Ok(())
}

#[test]
fn dependents_show_what_changing_a_task_can_break() -> TestResult {
    assert_eq!(
        drawn(&["codegen", "--graph", "--dependents"])?,
        "\
codegen
├── build
│   └── ship
└── test
    └── ship (*)
"
    );
    Ok(())
}

#[test]
fn a_graph_needs_a_selection_and_a_task_that_exists() -> TestResult {
    let directory = module()?;
    let none = run(directory.path(), &["--graph"])?;
    assert!(!none.status.success());
    assert!(String::from_utf8_lossy(&none.stderr).contains("--graph needs a task name"));

    let unknown = run(directory.path(), &["nope", "--graph", "--dependents"])?;
    assert!(!unknown.status.success());

    let flags = run(directory.path(), &["ship", "--format", "dot"])?;
    assert!(!flags.status.success(), "--format needs --graph");
    let dry = run(directory.path(), &["ship", "--graph", "--dry-run"])?;
    assert!(!dry.status.success(), "--graph and --dry-run conflict");
    Ok(())
}

/// A repository of two commits; the second changes only `src/lib.rs`.
fn repository() -> TestResult<tempfile::TempDir> {
    let directory = module()?;
    let root = directory.path();
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("src/lib.rs"), "one\n")?;
    test_git::init_repository(root)?;
    let base = test_git::commit_all(root, "base")?;
    fs::write(root.join("src/lib.rs"), "two\n")?;
    test_git::commit_all(root, "a source changes")?;
    fs::write(root.join("base.txt"), base)?;
    Ok(directory)
}

#[test]
fn affected_tasks_are_marked_as_the_flag_would_select_them() -> TestResult {
    let directory = repository()?;
    let base = fs::read_to_string(directory.path().join("base.txt"))?;
    let output = run(
        directory.path(),
        &["ship", "--graph", "--mark-affected", "--from", base.trim()],
    )?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // `build` and `test` read `src/**`, which changed, and `ship` waits for
    // them. `codegen` reads files that did not change.
    assert_eq!(
        stdout(&output),
        "\
ship [affected]
├── build [affected]
│   └── codegen
└── test [affected]
    └── codegen (*)
"
    );
    Ok(())
}
