//! A secret resolved for `exec.<command>.env` must never reach a log line
//! in clear text, however it is logged: not in the message text, and not in
//! a `tracing` span's recorded fields, which are reprinted on every later
//! event inside that span regardless of when the secret was registered.
//!
//! `execute_exec` used to log "Running command with CUE environment..."
//! (including the literal command arguments) before `ProjectEnvironment`
//! resolved and registered the command's secrets, and its `#[instrument]`
//! span captured the whole request (arguments included) as a field at the
//! same, too-early point. A secret that reached the process as a literal
//! argument — not an environment variable — leaked in cleartext in every
//! debug-level log line for the rest of that command.

use std::error::Error;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const CUENV_BIN: &str = env!("CARGO_BIN_EXE_cuenv");
const SECRET: &str = "ZZZZ-exec-redaction-secret-ZZZZ";

fn repo_root() -> TestResult<PathBuf> {
    Ok(PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?)
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> TestResult {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if path.is_dir() {
            copy_dir_recursive(&path, &dst_path)?;
        } else {
            fs::copy(&path, &dst_path)?;
        }
    }
    Ok(())
}

/// A module with one project whose `exec.echo` resolves `TOKEN` to [`SECRET`]
/// through an `#ExecSecret`, and passes `echo` as the exec'd command itself
/// so the secret can also be supplied as a literal argument.
struct TestRepo {
    dir: TempDir,
}

impl TestRepo {
    fn new() -> TestResult<Self> {
        let dir = TempDir::new()?;
        let root = repo_root()?;
        copy_dir_recursive(&root.join("cue.mod"), &dir.path().join("cue.mod"))?;
        copy_dir_recursive(&root.join("schema"), &dir.path().join("schema"))?;

        let project_dir = dir.path().join("examples/redaction-repro");
        fs::create_dir_all(&project_dir)?;
        fs::write(
            project_dir.join("env.cue"),
            format!(
                r#"package examples

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "redaction-repro"

exec: echo: env: {{
	TOKEN: schema.#ExecSecret & {{
		resolver: "exec"
		command:  "sh"
		args: ["-c", "echo -n {SECRET}"]
	}}
}}
"#
            ),
        )?;

        Ok(Self { dir })
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }
}

fn clean_environment_command(bin: impl AsRef<OsStr>) -> Command {
    let mut cmd = Command::new(bin);
    cmd.env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", std::env::var("HOME").unwrap_or_default())
        .env("USER", std::env::var("USER").unwrap_or_default());
    cmd
}

#[test]
fn exec_never_logs_a_resolved_secret_in_clear_text() -> TestResult {
    let repo = TestRepo::new()?;
    let output = clean_environment_command(CUENV_BIN)
        .args([
            "exec",
            "-L",
            "debug",
            "--path",
            "examples/redaction-repro",
            "--package",
            "examples",
            "echo",
            SECRET,
        ])
        .current_dir(repo.root())
        .output()?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stdout={stdout}\nstderr={stderr}");

    assert!(
        !stdout.contains(SECRET),
        "the resolved secret must never appear in clear text on stdout: {stdout}"
    );
    assert!(
        !stderr.contains(SECRET),
        "the resolved secret must never appear in clear text in any log line, \
         including one emitted before the secret was registered, or in a \
         tracing span's reprinted fields: {stderr}"
    );
    Ok(())
}
