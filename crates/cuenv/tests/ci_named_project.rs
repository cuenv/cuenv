//! A project named on the command line is run or the command fails: it never
//! succeeds without evaluating anything.

#[path = "../src/test_git.rs"]
mod test_git;

use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

fn module(member_header: &str) -> TestResult<TempDir> {
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    fs::create_dir_all(root.join("cue.mod"))?;
    fs::write(
        root.join("cue.mod/module.cue"),
        "module: \"test.example/named\"\nlanguage: version: \"v0.14.0\"\n",
    )?;
    fs::create_dir(root.join("control"))?;
    fs::write(
        root.join("control/env.cue"),
        "package cuenv\nname: \"control\"\nlet _tasks = tasks\n\
         ci: pipelines: verify: tasks: [_tasks.ok]\n\
         tasks: ok: {hermetic: false, command: \"true\"}\n",
    )?;
    fs::create_dir(root.join("member"))?;
    fs::write(
        root.join("member/env.cue"),
        format!(
            "{member_header}\nname: \"member\"\nlet _tasks = tasks\n\
             ci: pipelines: verify: tasks: [_tasks.fail]\n\
             tasks: fail: {{hermetic: false, command: \"sh\", args: [\"-c\", \"echo ran >> marker; exit 19\"]}}\n"
        ),
    )?;
    test_git::init_repository(root)?;
    test_git::commit_all(root, "base")?;
    Ok(directory)
}

fn run(root: &Path, arguments: &[&str]) -> TestResult<Output> {
    Ok(Command::new(env!("CARGO_BIN_EXE_cuenv"))
        .current_dir(root)
        .env("HOME", root.join(".test-home"))
        .env("CUENV_CACHE_DIR", root.join(".test-home/cache"))
        .env("CUENV_STATE_DIR", root.join("state"))
        .env_remove("GITHUB_ACTIONS")
        .env_remove("BUILDKITE")
        .args(arguments)
        .output()?)
}

#[test]
fn a_member_whose_package_clause_has_a_tab_runs_and_fails_like_any_other() -> TestResult {
    for header in [
        "package cuenv",
        "package\tcuenv",
        "package \tcuenv",
        "package cuenv,",
    ] {
        let directory = module(header)?;
        let root = directory.path();
        let named = run(root, &["ci", "--pipeline", "verify", "--path", "member"])?;
        assert_eq!(
            named.status.code(),
            Some(3),
            "{header:?}: a failing task is reported:\n{}{}",
            String::from_utf8_lossy(&named.stdout),
            String::from_utf8_lossy(&named.stderr)
        );
        assert!(root.join("member/marker").exists(), "{header:?}");
        fs::remove_file(root.join("member/marker"))?;
        let all = run(root, &["ci", "--pipeline", "verify", "--all"])?;
        assert!(!all.status.success(), "{header:?}: --all runs the member");
        assert!(root.join("member/marker").exists(), "{header:?}");
    }
    Ok(())
}

#[test]
fn a_named_path_that_selects_no_project_is_an_error() -> TestResult {
    let directory = module("package cuenv")?;
    let root = directory.path();
    fs::create_dir_all(root.join("docs"))?;
    fs::create_dir_all(root.join("member/sub"))?;
    fs::create_dir_all(root.join("foreign"))?;
    fs::write(
        root.join("foreign/env.cue"),
        "package other\nname: \"foreign\"\n",
    )?;
    for path in ["docs", "member/sub", "foreign"] {
        let output = run(root, &["ci", "--pipeline", "verify", "--path", path])?;
        assert!(
            !output.status.success(),
            "--path {path} must not succeed:\n{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("No CI project found"),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}

#[test]
fn another_package_is_refused_before_any_task_runs() -> TestResult {
    let directory = module("package cuenv")?;
    let root = directory.path();
    for arguments in [
        [
            "ci",
            "--pipeline",
            "verify",
            "--all",
            "--package",
            "examples",
        ],
        [
            "ci",
            "--pipeline",
            "verify",
            "--all",
            "--package",
            "missing",
        ],
    ] {
        let output = run(root, &arguments)?;
        assert!(!output.status.success(), "{arguments:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("--package"),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!root.join("member/marker").exists(), "{arguments:?}");
    }
    Ok(())
}
