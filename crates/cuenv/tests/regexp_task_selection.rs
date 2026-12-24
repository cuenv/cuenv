//! `regexp.Match(pattern, s)` decides which tasks a project defines, so it
//! has to answer as CUE does: pattern first, string second.
use std::error::Error;
use std::fs;
use std::process::{Command, Output};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const PROJECT: &str = r#"package cuenv

import q "regexp"

name: "regexp-selection"
_hit:  q.Match("^build-", "build-debug")
_miss: q.Match("build-debug", "^build-")
env: {
	HIT:  "\(_hit)"
	MISS: "\(_miss)"
}
if _hit {
	tasks: first: {command: "echo", args: ["first"], hermetic: false}
}
if !_hit {
	tasks: second: {command: "echo", args: ["second"], hermetic: false}
}
if _miss {
	tasks: third: {command: "echo", args: ["third"], hermetic: false}
}
"#;

fn run(arguments: &[&str]) -> TestResult<Output> {
    let directory = tempfile::tempdir()?;
    fs::create_dir(directory.path().join("cue.mod"))?;
    fs::write(
        directory.path().join("cue.mod/module.cue"),
        "module: \"example.com/regexp-selection\"\nlanguage: version: \"v0.18.0\"\n",
    )?;
    fs::write(directory.path().join("env.cue"), PROJECT)?;
    Ok(Command::new(env!("CARGO_BIN_EXE_cuenv"))
        .args(arguments)
        .current_dir(directory.path())
        .env("HOME", directory.path().join(".test-home"))
        .env("CUENV_CACHE_DIR", directory.path().join(".test-home/cache"))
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
fn a_match_selects_the_task_it_names() -> TestResult {
    let first = run(&["task", "first"])?;
    assert!(first.status.success(), "{}", text(&first));
    assert!(text(&first).contains("first"), "{}", text(&first));
    Ok(())
}

#[test]
fn a_miss_does_not_define_the_other_tasks() -> TestResult {
    for task in ["second", "third"] {
        let output = run(&["task", task])?;
        assert!(
            !output.status.success(),
            "`{task}` must not exist: {}",
            text(&output)
        );
    }
    Ok(())
}
