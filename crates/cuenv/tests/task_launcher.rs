//! What a program that starts `cuenv task` for someone relies on: errors it
//! can tell apart when it lists tasks, and the events of a run it cannot wait for.
#![cfg(unix)]

use std::error::Error;
use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const PROJECT: &str = r#"package cuenv

name: "launcher"
tasks: {
	pass: {command: "true", hermetic: false}
	fail: {command: "false", hermetic: false}
	wait: {command: "sleep", args: ["60"], hermetic: false}
}
"#;

fn module() -> TestResult<tempfile::TempDir> {
    let directory = tempfile::tempdir()?;
    fs::create_dir(directory.path().join("cue.mod"))?;
    fs::write(
        directory.path().join("cue.mod/module.cue"),
        "module: \"example.com/launcher\"\nlanguage: version: \"v0.18.0\"\n",
    )?;
    Ok(directory)
}

fn cuenv(directory: &Path, args: &[&str]) -> TestResult<Output> {
    Ok(Command::new(env!("CARGO_BIN_EXE_cuenv"))
        .args(args)
        .current_dir(directory)
        .env("HOME", directory.join(".test-home"))
        .env("CUENV_CACHE_DIR", directory.join(".test-home/cache"))
        .output()?)
}

fn listing_error(directory: &Path, field: &str) -> TestResult<String> {
    let output = cuenv(directory, &["task", "--output", "json"])?;
    assert!(!output.status.success());
    let envelope: Value = serde_json::from_slice(&output.stdout)?;
    Ok(envelope["error"][field]
        .as_str()
        .ok_or("the envelope lacks the field")?
        .to_string())
}

#[test]
fn a_json_listing_tells_a_missing_project_from_a_broken_one() -> TestResult {
    let outside = tempfile::tempdir()?;
    assert_eq!(listing_error(outside.path(), "code")?, "no_project");

    assert!(listing_error(outside.path(), "help")?.contains("env.cue"));

    let module = module()?;
    assert_eq!(listing_error(module.path(), "code")?, "no_project");

    fs::write(module.path().join("env.cue"), "package cuenv\n\nname: {\n")?;
    assert_ne!(listing_error(module.path(), "code")?, "no_project");
    Ok(())
}

/// Runs a task that reports to a socket, and returns every event it sent.
fn events_of(task: &str) -> TestResult<(Output, Vec<Value>)> {
    let module = module()?;
    fs::write(module.path().join("env.cue"), PROJECT)?;
    let listener = UnixListener::bind(module.path().join("events.sock"))?;
    let output = cuenv(
        module.path(),
        &[
            "task",
            "--events-socket",
            "events.sock",
            "--run-id",
            "7",
            task,
        ],
    )?;
    let (stream, _) = listener.accept()?;
    let events = BufReader::new(stream)
        .lines()
        .map(|line| Ok(serde_json::from_str(&line?)?))
        .collect::<TestResult<_>>()?;
    Ok((output, events))
}

#[test]
fn a_socket_gets_the_events_of_a_run() -> TestResult {
    let (output, mut events) = events_of("pass")?;
    assert!(output.status.success(), "{output:?}");
    // The only value that differs between runs.
    assert!(events[2]["durationMs"].take().is_u64());
    assert_eq!(
        events,
        [
            json!({"event": "run_started", "runId": "7"}),
            json!({"event": "task_started", "task": "pass"}),
            json!({"event": "task_finished", "task": "pass", "success": true, "exitCode": 0, "durationMs": null}),
            json!({"event": "run_finished", "status": "succeeded", "exitCode": 0}),
        ]
    );

    let (output, events) = events_of("fail")?;
    let last = events.last().ok_or("no events")?;
    assert_eq!(last["status"], "failed");
    assert_eq!(last["exitCode"], json!(output.status.code()));

    // A run that never gets as far as a task still says how it ended.
    let (_, events) = events_of("absent")?;
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[1]["status"], "failed");
    Ok(())
}

#[test]
fn a_killed_run_ends_its_events_without_a_result() -> TestResult {
    let module = module()?;
    fs::write(module.path().join("env.cue"), PROJECT)?;
    let listener = UnixListener::bind(module.path().join("events.sock"))?;
    let mut child = Command::new(env!("CARGO_BIN_EXE_cuenv"))
        .args(["task", "--events-socket", "events.sock", "wait"])
        .current_dir(module.path())
        .env("HOME", module.path().join(".test-home"))
        .env("CUENV_CACHE_DIR", module.path().join(".test-home/cache"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let mut lines = BufReader::new(listener.accept()?.0).lines();
    for event in ["run_started", "task_started"] {
        let line = lines.next().ok_or("the events ended early")??;
        assert!(line.contains(event), "{line}");
    }
    child.kill()?;
    child.wait()?;
    assert!(lines.next().is_none());
    Ok(())
}

#[test]
fn a_missing_socket_does_not_change_the_run() -> TestResult {
    let module = module()?;
    fs::write(module.path().join("env.cue"), PROJECT)?;
    let output = cuenv(
        module.path(),
        &["task", "--events-socket", "missing.sock", "pass"],
    )?;
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("--events-socket"));
    Ok(())
}
