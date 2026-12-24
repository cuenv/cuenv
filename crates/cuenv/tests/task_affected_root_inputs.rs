//! `cuenv task --affected` reads inputs the way `cuenv ci` does: relative to
//! the project. An input that selects nothing under the project and matches a
//! changed file only from the root of the checkout is an error, not a task
//! quietly left out.

#[path = "../src/test_git.rs"]
mod test_git;

use std::error::Error;
use std::fs;
use std::process::{Command, Output};
use tempfile::TempDir;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

fn checkout() -> TestResult<TempDir> {
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    fs::create_dir_all(root.join("cue.mod"))?;
    fs::write(
        root.join("cue.mod/module.cue"),
        "module: \"test.example/root-inputs\"\nlanguage: version: \"v0.18.0\"\n",
    )?;
    fs::create_dir_all(root.join("app/src"))?;
    fs::create_dir_all(root.join("shared"))?;
    fs::write(root.join("shared/x.txt"), "one\n")?;
    fs::write(root.join("app/src/a.txt"), "one\n")?;
    fs::write(
        root.join("app/env.cue"),
        r#"package cuenv
name: "app"
tasks: check: {
	hermetic: false
	command: "sh"
	args: ["-c", "echo ran > ran"]
	inputs: ["src/**", "shared/**"]
}
"#,
    )?;
    test_git::init_repository(root)?;
    test_git::commit_all(root, "base")?;
    Ok(directory)
}

fn run(root: &std::path::Path, arguments: &[&str]) -> TestResult<Output> {
    Ok(Command::new(env!("CARGO_BIN_EXE_cuenv"))
        .current_dir(root.join("app"))
        .env("HOME", root.join(".test-home"))
        .env("CUENV_CACHE_DIR", root.join(".test-home/cache"))
        .args(arguments)
        .output()?)
}

#[test]
fn an_input_read_from_the_checkout_root_is_an_error_not_a_skipped_task() -> TestResult {
    let directory = checkout()?;
    let root = directory.path();
    fs::write(root.join("shared/x.txt"), "two\n")?;
    for arguments in [
        ["task", "check", "--affected"].as_slice(),
        ["task", "--affected"].as_slice(),
        ["task", "check", "--from", "HEAD"].as_slice(),
    ] {
        let output = run(root, arguments)?;
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!output.status.success(), "{arguments:?} succeeded:\n{text}");
        assert!(text.contains("ModuleFiles"), "{arguments:?}:\n{text}");
        assert!(!root.join("app/ran").exists(), "{arguments:?}");
    }
    Ok(())
}

#[test]
fn a_change_inside_the_project_selects_the_task() -> TestResult {
    let directory = checkout()?;
    let root = directory.path();
    fs::write(root.join("app/src/a.txt"), "two\n")?;
    let output = run(root, &["task", "check", "--affected"])?;
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(root.join("app/ran").exists());
    Ok(())
}

#[test]
fn a_project_of_only_a_sequence_and_a_group_is_selected_by_its_inputs() -> TestResult {
    let directory = checkout()?;
    let root = directory.path();
    fs::write(
        root.join("app/env.cue"),
        r#"package cuenv
name: "app"
tasks: {
	seq: [
		{hermetic: false, command: "sh", args: ["-c", "echo one >> seq.ran"], inputs: ["src/**"]},
		{hermetic: false, command: "sh", args: ["-c", "echo two >> seq.ran"], inputs: ["src/**"]},
	]
	grp: {
		type: "group"
		member: {hermetic: false, command: "sh", args: ["-c", "echo ran > grp.ran"], inputs: ["docs/**"]}
	}
}
"#,
    )?;
    test_git::commit_all(root, "sequence and group")?;
    fs::write(root.join("app/src/a.txt"), "two\n")?;
    let output = run(root, &["task", "--affected", "--from", "HEAD"])?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "{text}");
    assert_eq!(fs::read_to_string(root.join("app/seq.ran"))?, "one\ntwo\n");
    assert!(
        !root.join("app/grp.ran").exists(),
        "a group whose inputs did not change ran: {text}"
    );
    Ok(())
}
