//! `cuenv cache inspect` and `cuenv cache diff` explain a cache key down to
//! the input that changed, for inputs in nested directories and for links.

use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

fn project() -> TestResult<TempDir> {
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    fs::create_dir_all(root.join("cue.mod"))?;
    fs::write(
        root.join("cue.mod/module.cue"),
        "module: \"test.example/inspect\"\nlanguage: version: \"v0.18.0\"\n",
    )?;
    fs::create_dir_all(root.join("src/nested"))?;
    fs::write(root.join("src/a.txt"), "one\n")?;
    fs::write(root.join("src/nested/b.txt"), "two\n")?;
    fs::write(
        root.join("env.cue"),
        r#"package cuenv
name: "inspect"
tasks: build: {
	command: "sh"
	args: ["-c", "echo ran > out.txt"]
	inputs: ["src/**"]
	outputs: ["out.txt"]
	cache: mode: "read-write"
}
"#,
    )?;
    Ok(directory)
}

fn cuenv(root: &Path, arguments: &[&str]) -> TestResult<Output> {
    Ok(Command::new(env!("CARGO_BIN_EXE_cuenv"))
        .current_dir(root)
        .env("HOME", root.join(".test-home"))
        .env("CUENV_CACHE_DIR", root.join(".test-home/cache"))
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

/// The digests of every action recorded so far, oldest first.
fn recorded_actions(root: &Path) -> TestResult<Vec<String>> {
    let mut entries = Vec::new();
    for prefix in fs::read_dir(root.join(".test-home/cache/ac/sha256"))? {
        let prefix = prefix?;
        for entry in fs::read_dir(prefix.path())? {
            let entry = entry?;
            let modified = entry.metadata()?.modified()?;
            let digest = format!(
                "{}{}",
                prefix.file_name().to_string_lossy(),
                entry.file_name().to_string_lossy()
            );
            entries.push((modified, digest));
        }
    }
    entries.sort();
    Ok(entries.into_iter().map(|(_, digest)| digest).collect())
}

fn build(root: &Path) -> TestResult {
    let output = cuenv(root, &["task", "build"])?;
    assert!(output.status.success(), "{}", text(&output));
    Ok(())
}

#[test]
fn a_recorded_action_can_be_inspected_and_diffed_down_to_a_nested_input() -> TestResult {
    let directory = project()?;
    let root = directory.path();
    build(root)?;
    let first = recorded_actions(root)?;
    assert_eq!(first.len(), 1, "{first:?}");

    let inspected = cuenv(root, &["cache", "inspect", &first[0]])?;
    assert!(inspected.status.success(), "{}", text(&inspected));
    assert!(text(&inspected).contains("2 files"), "{}", text(&inspected));

    fs::write(root.join("src/nested/b.txt"), "changed\n")?;
    build(root)?;
    let all = recorded_actions(root)?;
    assert_eq!(all.len(), 2, "{all:?}");

    let diff = cuenv(root, &["cache", "diff", &all[0], &all[1]])?;
    let report = text(&diff);
    assert!(diff.status.success(), "{report}");
    assert!(report.contains("~ src/nested/b.txt"), "{report}");
    assert!(report.contains("input root:"), "{report}");
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_link_that_points_somewhere_else_is_a_difference_not_an_identical_input() -> TestResult {
    let directory = project()?;
    let root = directory.path();
    std::os::unix::fs::symlink("a.txt", root.join("src/link"))?;
    build(root)?;
    fs::remove_file(root.join("src/link"))?;
    std::os::unix::fs::symlink("nested/b.txt", root.join("src/link"))?;
    build(root)?;
    let all = recorded_actions(root)?;
    assert_eq!(all.len(), 2, "{all:?}");

    let diff = cuenv(root, &["cache", "diff", &all[0], &all[1]])?;
    let report = text(&diff);
    assert!(diff.status.success(), "{report}");
    assert!(
        report.contains("~ src/link: a.txt -> nested/b.txt"),
        "{report}"
    );
    Ok(())
}
