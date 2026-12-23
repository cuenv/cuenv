//! A task that names a `cleanup` never has it silently skipped: `cuenv ci`
//! and `--skip-dependencies` run it, and a workflow with a job per task,
//! which cannot, is refused.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const CUENV_BIN: &str = env!("CARGO_BIN_EXE_cuenv");

fn repo_root() -> TestResult<PathBuf> {
    Ok(PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?)
}

fn copy_cue_files(src: &Path, dst: &Path) -> TestResult {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let path = entry?.path();
        let Some(name) = path.file_name() else {
            continue;
        };
        if path.is_dir() {
            copy_cue_files(&path, &dst.join(name))?;
        } else if path.extension().is_some_and(|extension| extension == "cue") {
            fs::copy(&path, dst.join(name))?;
        }
    }
    Ok(())
}

/// A scratch repository whose `env.cue` holds a project with a task `test`
/// that names the cleanup `down`, and the CI configuration `ci`.
fn project(ci: &str) -> TestResult<tempfile::TempDir> {
    let repo = repo_root()?;
    let temp = tempfile::Builder::new()
        .prefix("cuenv_cleanup_")
        .tempdir()?;
    let root = temp.path();
    fs::create_dir_all(root.join("cue.mod"))?;
    fs::write(
        root.join("cue.mod/module.cue"),
        "module: \"github.com/cuenv/cuenv\"\nlanguage: {\n\tversion: \"v0.18.0\"\n}\n",
    )?;
    copy_cue_files(&repo.join("schema"), &root.join("schema"))?;
    copy_cue_files(
        &repo.join("contrib/contributors"),
        &root.join("contrib/contributors"),
    )?;
    fs::write(
        root.join("env.cue"),
        format!(
            r#"package cuenv

import (
	"github.com/cuenv/cuenv/schema"
	c "github.com/cuenv/cuenv/contrib/contributors"
)

schema.#Project

let _t = tasks

name: "app"

{ci}

tasks: {{
	up: schema.#Task & {{command: "echo", args: ["up"], hermetic: false}}
	down: schema.#Task & {{command: "echo", args: ["down"], hermetic: false}}
	test: schema.#Task & {{
		command: "echo"
		args: ["test"]
		hermetic: false
		dependsOn: [_t.up]
		cleanup: [_t.down]
	}}
}}
"#
        ),
    )?;
    gix::init(root)?;
    Ok(temp)
}

fn cuenv(root: &Path, args: &[&str]) -> TestResult<Output> {
    Ok(std::process::Command::new(CUENV_BIN)
        .args(args)
        .current_dir(root)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", std::env::var("HOME").unwrap_or_default())
        .output()?)
}

fn pipeline(mode: &str) -> String {
    format!(
        "ci: {{\n\tproviders: [\"github\"]\n\tcontributors: [c.#Cuenv]\n\tpipelines: default: {{\n\t\tmode: \"{mode}\"\n\t\ttasks: [_t.test]\n\t}}\n}}"
    )
}

#[test]
fn a_thin_workflow_runs_cuenv_ci_and_so_accepts_a_cleanup() -> TestResult {
    let temp = project(&pipeline("thin"))?;
    let output = cuenv(temp.path(), &["sync", "ci"])?;
    assert!(
        output.status.success(),
        "sync ci failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let workflow = fs::read_to_string(temp.path().join(".github/workflows/app-default.yml"))?;
    assert!(workflow.contains("cuenv ci"), "{workflow}");
    Ok(())
}

#[test]
fn an_expanded_workflow_refuses_a_cleanup_and_says_how_to_keep_it() -> TestResult {
    let temp = project(&pipeline("expanded"))?;
    let output = cuenv(temp.path(), &["sync", "ci"])?;
    // The report wraps its lines, with a bar down the side.
    let stderr = String::from_utf8_lossy(&output.stderr)
        .replace('\u{2502}', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("task 'test' names cleanup 'down'"),
        "{stderr}"
    );
    assert!(stderr.contains("mode: \"thin\""), "{stderr}");
    assert!(
        !temp
            .path()
            .join(".github/workflows/app-default.yml")
            .exists()
    );
    Ok(())
}

#[test]
fn jobs_that_batch_tasks_refuse_a_cleanup_too() -> TestResult {
    let temp = project(
        "ci: {\n\tproviders: [\"github\"]\n\tcontributors: [c.#Cuenv]\n\tpipelines: default: {\n\t\tmode: \"expanded\"\n\t\tjobs: quick: tasks: [_t.up, _t.test]\n\t\ttasks: [jobs.quick]\n\t}\n}",
    )?;
    let output = cuenv(temp.path(), &["sync", "ci"])?;
    let stderr = String::from_utf8_lossy(&output.stderr)
        .replace('\u{2502}', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("task 'test' names cleanup 'down'"),
        "{stderr}"
    );
    Ok(())
}

#[test]
fn skipping_dependencies_still_runs_the_cleanup() -> TestResult {
    let temp = project("")?;
    let output = cuenv(temp.path(), &["task", "test", "--skip-dependencies"])?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    let all = format!("{stdout}\n{stderr}");
    assert!(all.contains("Task 'down' succeeded"), "{all}");
    assert!(
        !all.contains("Task 'up'"),
        "the dependency was skipped: {all}"
    );
    Ok(())
}
