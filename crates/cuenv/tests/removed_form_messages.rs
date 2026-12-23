//! A project that still uses a form 1.0 removed fails to evaluate, and the
//! failure says what replaced the form and names `cuenv migrate env`.
//!
//! The schema rejects each form, so CUE reports a conflict that does not say
//! what to write instead. These run the real binary on a module that holds
//! the schema, so what is checked is what a person sees.

#![allow(missing_docs)]

use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const MODULE: &str = "module: \"github.com/cuenv/cuenv\"\nlanguage: version: \"v0.18.0\"\n";

/// A module with the schema and a project whose body is `declarations`.
fn project(declarations: &str) -> TestResult<TempDir> {
    let directory = tempfile::Builder::new().prefix("cuenv_test_").tempdir()?;
    let root = directory.path();
    fs::create_dir_all(root.join("cue.mod"))?;
    fs::write(root.join("cue.mod/module.cue"), MODULE)?;
    copy_cue_files(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schema"),
        &root.join("schema"),
    )?;
    fs::write(
        root.join("env.cue"),
        format!(
            "package cuenv\n\nimport \"github.com/cuenv/cuenv/schema\"\n\nschema.#Project\nname: \
             \"app\"\n{declarations}\n"
        ),
    )?;
    Ok(directory)
}

fn copy_cue_files(source: &Path, destination: &Path) -> TestResult {
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let path = entry?.path();
        let Some(name) = path.file_name() else {
            continue;
        };
        if path.is_dir() {
            copy_cue_files(&path, &destination.join(name))?;
        } else if path.extension().and_then(|extension| extension.to_str()) == Some("cue") {
            fs::copy(&path, destination.join(name))?;
        }
    }
    Ok(())
}

/// What `cuenv env print` writes when it fails on `declarations`.
fn failure_of(declarations: &str) -> TestResult<String> {
    let module = project(declarations)?;
    let output = Command::new(env!("CARGO_BIN_EXE_cuenv"))
        .current_dir(module.path())
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", std::env::var("HOME").unwrap_or_default())
        .env("CUENV_STATE_DIR", module.path().join("state"))
        .args(["env", "print"])
        .output()?;
    assert!(!output.status.success(), "the removed form evaluated");
    // miette wraps long lines, so compare the words.
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(text
        .lines()
        .map(|line| line.trim_start_matches(['│', ' ', '×']))
        .collect::<Vec<_>>()
        .join(" "))
}

fn assert_names_the_rewrite(declarations: &str, rewrite: &str) -> TestResult {
    let failure = failure_of(declarations)?;
    assert!(failure.contains(rewrite), "{rewrite:?} not in: {failure}");
    assert!(failure.contains("cuenv migrate env"), "{failure}");
    Ok(())
}

#[test]
fn the_top_level_env_names_its_rewrite() -> TestResult {
    assert_names_the_rewrite("env: FOO: \"bar\"", "`env` was removed in 1.0")
}

#[test]
fn a_variable_with_policies_names_its_rewrite() -> TestResult {
    assert_names_the_rewrite(
        "vars: FOO: {value: \"x\", policies: [{allowTasks: [\"build\"]}]}",
        "`{ value, policies }`",
    )
}

#[test]
fn a_task_env_with_policies_names_its_rewrite() -> TestResult {
    assert_names_the_rewrite(
        "tasks: build: {command: \"true\", env: FOO: {value: \"x\", policies: [{allowExec: [\"a\"]}]}}",
        "`{ value, policies }`",
    )
}

#[test]
fn a_list_of_script_dirs_names_its_rewrite() -> TestResult {
    assert_names_the_rewrite(
        "scriptDirs: [{path: \"scripts\"}]",
        "`scriptDirs` is a map keyed by directory",
    )
}

#[test]
fn a_task_filter_context_names_its_rewrite() -> TestResult {
    assert_names_the_rewrite(
        "contexts: plan: schema.#TaskFilter & {name: \"deploy.*\"}\nvars: FOO: \"x\"",
        "`#TaskFilter`",
    )?;
    assert_names_the_rewrite(
        "contexts: plan: {name: \"deploy.*\"}\nvars: FOO: \"x\"",
        "`#TaskFilter`",
    )
}

#[test]
fn an_s3_state_context_names_its_rewrite() -> TestResult {
    assert_names_the_rewrite(
        "infrastructure: state: s3: {bucket: \"bucket-name\", context: \"plan\"}",
        "`infrastructure.state.s3.context` was removed in 1.0",
    )
}

#[test]
fn an_unrelated_failure_gets_no_migration_hint() -> TestResult {
    let failure = failure_of("name: 5")?;
    assert!(!failure.contains("cuenv migrate env"), "{failure}");
    Ok(())
}
