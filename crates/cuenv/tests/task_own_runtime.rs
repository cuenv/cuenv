//! A runtime a task declares for itself is the runtime the task runs in: its
//! environment is that runtime's, and its result is not cached under the
//! project's lock. A runtime that cannot be chosen per task is an error, not
//! something quietly ignored.

#![cfg(unix)]

use std::error::Error;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

/// A project whose `nix` is a stub that prints a shell environment holding
/// one variable, so no Nix is needed.
fn project(task_runtime: &str) -> TestResult<TempDir> {
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    fs::create_dir_all(root.join("cue.mod"))?;
    fs::write(
        root.join("cue.mod/module.cue"),
        "module: \"test.example/own-runtime\"\nlanguage: version: \"v0.18.0\"\n",
    )?;
    fs::create_dir_all(root.join("bin"))?;
    let nix = root.join("bin/nix");
    fs::write(&nix, "#!/bin/sh\necho \"export FROM_TASK_RUNTIME=own\"\n")?;
    fs::set_permissions(&nix, fs::Permissions::from_mode(0o755))?;
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("src/a.txt"), "one\n")?;
    fs::write(
        root.join("env.cue"),
        format!(
            r#"package cuenv
name: "own-runtime"
tasks: show: {{
	command: "sh"
	args: ["-c", "echo $FROM_TASK_RUNTIME > mark.txt"]
	hermetic: false
	runtime: {task_runtime}
}}
tasks: cached: {{
	command: "sh"
	args: ["-c", "echo $FROM_TASK_RUNTIME > cached.txt"]
	inputs: ["src/**"]
	outputs: ["cached.txt"]
	cache: mode: "read-write"
	runtime: {task_runtime}
}}
"#
        ),
    )?;
    Ok(directory)
}

fn run(root: &Path, arguments: &[&str]) -> TestResult<Output> {
    let path = format!(
        "{}:{}",
        root.join("bin").display(),
        std::env::var("PATH").unwrap_or_default()
    );
    Ok(Command::new(env!("CARGO_BIN_EXE_cuenv"))
        .current_dir(root)
        .env("HOME", root.join(".test-home"))
        .env("CUENV_CACHE_DIR", root.join(".test-home/cache"))
        .env("PATH", path)
        .args(arguments)
        .output()?)
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn a_task_runs_in_the_runtime_it_declares() -> TestResult {
    let directory = project(r#"{type: "nix", flake: "path:/elsewhere"}"#)?;
    let root = directory.path();
    let output = run(root, &["task", "show"])?;
    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(fs::read_to_string(root.join("mark.txt"))?, "own\n");
    Ok(())
}

#[test]
fn a_task_with_a_runtime_of_its_own_is_not_cached_under_the_projects_lock() -> TestResult {
    let directory = project(r#"{type: "nix", flake: "path:/elsewhere"}"#)?;
    let root = directory.path();
    let first = run(root, &["task", "cached"])?;
    assert!(first.status.success(), "{}", text(&first));
    let recorded = root.join(".test-home/cache/ac/sha256");
    let entries = fs::read_dir(&recorded).map_or(0, Iterator::count);
    assert_eq!(entries, 0, "a result was recorded under the project's lock");
    Ok(())
}

#[test]
fn a_runtime_that_cannot_be_chosen_per_task_is_an_error() -> TestResult {
    let directory = project(r#"{type: "container", image: "alpine:3"}"#)?;
    let root = directory.path();
    let output = run(root, &["task", "show"])?;
    let report = text(&output);
    assert!(!output.status.success(), "{report}");
    let one_line = report.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        one_line.contains("container, OCI and tools runtimes are set for the whole project"),
        "{report}"
    );
    assert!(!root.join("mark.txt").exists());
    Ok(())
}
