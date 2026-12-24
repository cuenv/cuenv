//! A context filter is data. A CUE constraint written where a string belongs
//! (`exec: =~"^deploy"`) is not concrete: it must fail evaluation, not be
//! read as a filter that matches every invocation.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const CUENV_BIN: &str = env!("CARGO_BIN_EXE_cuenv");

fn copy_dir_recursive(src: &Path, dst: &Path) -> TestResult {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let target = dst.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

fn run_build(filter: &str) -> TestResult<(TempDir, Output)> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = TempDir::new()?;
    copy_dir_recursive(&root.join("cue.mod"), &dir.path().join("cue.mod"))?;
    copy_dir_recursive(&root.join("schema"), &dir.path().join("schema"))?;
    let project = dir.path().join("examples/filters");
    fs::create_dir_all(&project)?;
    fs::write(
        project.join("env.cue"),
        format!(
            r#"package examples

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "filters"

contexts: deploy: schema.#When & {{consumer: "task", exec: {filter}}}

vars: A: schema.#Scoped & {{
	default: "demo"
	deploy:  "deploy-value"
}}

tasks: build: {{
	command: "sh"
	args: ["-c", "echo A=$A"]
	env: A: vars.A
}}
"#
        ),
    )?;
    let output = Command::new(CUENV_BIN)
        .args([
            "task",
            "--path",
            "examples/filters",
            "--package",
            "examples",
            "build",
        ])
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .output()?;
    Ok((dir, output))
}

#[test]
fn a_constraint_in_place_of_a_filter_string_fails_evaluation() -> TestResult {
    let (_dir, output) = run_build(r#"=~"^deploy""#)?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "stdout={stdout}\nstderr={stderr}");
    assert!(
        stderr.contains("contexts.deploy.exec"),
        "the error must name the filter: {stderr}"
    );
    assert!(!stdout.contains("A=deploy-value"), "{stdout}");
    Ok(())
}

#[test]
fn a_filter_string_that_does_not_apply_leaves_the_default() -> TestResult {
    let (_dir, output) = run_build(r#""^deploy""#)?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stdout={stdout}\nstderr={stderr}");
    assert!(stdout.contains("A=demo"), "{stdout}");
    Ok(())
}
