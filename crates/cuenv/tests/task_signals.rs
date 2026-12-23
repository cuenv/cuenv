//! A run that is told to stop must take the processes its tasks started with
//! it. Tasks run in process groups of their own, so a signal that merely kills
//! cuenv leaves them behind.
#![cfg(target_os = "linux")]

use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

/// The task starts a grandchild, as a build tool starting a compiler does,
/// and records its process id.
const PROJECT: &str = r#"package cuenv

name: "signals"
tasks: hold: {
	command: "sh"
	args: ["-c", "sleep 600 & echo $! > grandchild.pid; wait"]
	hermetic: false
}
"#;

const LIMIT: Duration = Duration::from_secs(30);

fn module() -> TestResult<tempfile::TempDir> {
    let directory = tempfile::tempdir()?;
    fs::create_dir(directory.path().join("cue.mod"))?;
    fs::write(
        directory.path().join("cue.mod/module.cue"),
        "module: \"example.com/signals\"\nlanguage: version: \"v0.18.0\"\n",
    )?;
    fs::write(directory.path().join("env.cue"), PROJECT)?;
    Ok(directory)
}

fn pid_of(raw: u32) -> TestResult<Pid> {
    Ok(Pid::from_raw(i32::try_from(raw)?).ok_or("not a process id")?)
}

/// The grandchild's id, once the task has started it.
fn grandchild(directory: &Path) -> TestResult<u32> {
    let started = Instant::now();
    loop {
        if let Some(pid) = fs::read_to_string(directory.join("grandchild.pid"))
            .ok()
            .and_then(|text| text.trim().parse().ok())
        {
            return Ok(pid);
        }
        if started.elapsed() > LIMIT {
            return Err("the task never started its process".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Whether the process still runs. A zombie that nothing has reaped yet is
/// gone as far as this test is concerned.
fn running(pid: u32) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| stat.rsplit(')').next().map(str::to_owned))
        .is_some_and(|rest| !rest.trim_start().starts_with('Z'))
}

fn wait_for_exit(child: &mut Child) -> TestResult<Option<i32>> {
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status.code());
        }
        if started.elapsed() > LIMIT {
            child.kill()?;
            return Err("cuenv did not stop after the signal".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn stop_with(signal: Signal) -> TestResult {
    let module = module()?;
    let mut child = Command::new(env!("CARGO_BIN_EXE_cuenv"))
        .args(["task", "hold"])
        .current_dir(module.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let grandchild = grandchild(module.path())?;
    assert!(running(grandchild), "the task's process should be running");

    kill_process(pid_of(child.id())?, signal)?;
    let code = wait_for_exit(&mut child)?;

    let started = Instant::now();
    while running(grandchild) && started.elapsed() < LIMIT {
        std::thread::sleep(Duration::from_millis(50));
    }
    let survived = running(grandchild);
    if survived {
        // Do not leave it behind for the rest of the session.
        kill_process(pid_of(grandchild)?, Signal::KILL)?;
    }
    assert!(!survived, "the task's process outlived cuenv");
    assert_eq!(code, Some(130), "a stopped run exits as an interrupted one");
    Ok(())
}

#[test]
fn sigterm_takes_the_tasks_processes_with_it() -> TestResult {
    stop_with(Signal::TERM)
}

#[test]
fn sighup_takes_the_tasks_processes_with_it() -> TestResult {
    stop_with(Signal::HUP)
}

#[test]
fn sigint_takes_the_tasks_processes_with_it() -> TestResult {
    stop_with(Signal::INT)
}
