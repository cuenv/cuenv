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

/// Run `cuenv exec` for a command the project gives no secrets, with
/// `environment` in the caller's environment.
fn exec_printf(
    repo: &TestRepo,
    environment: &[(&str, &str)],
    text: &str,
) -> TestResult<(String, String, bool)> {
    let mut command = clean_environment_command(CUENV_BIN);
    command
        .args([
            "exec",
            "--path",
            "examples/redaction-repro",
            "--package",
            "examples",
            "printf",
            text,
        ])
        .current_dir(repo.root());
    for (name, value) in environment {
        command.env(name, value);
    }
    let output = command.output()?;
    Ok((
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        output.status.success(),
    ))
}

#[test]
fn exec_redacts_every_resolver_credential_of_the_caller_from_output() -> TestResult {
    let repo = TestRepo::new()?;
    // None of these is one of the four names `exec` once checked for itself.
    for name in [
        "OP_CONNECT_TOKEN",
        "INFISICAL_CLIENT_ID",
        "INFISICAL_MACHINE_IDENTITY_ID",
        "VAULT_TOKEN",
        "CUENV_SECRET_SALT",
    ] {
        let marker = format!("exec-credential-marker-{name}");
        let (stdout, stderr, success) = exec_printf(&repo, &[(name, &marker)], &marker)?;
        assert!(success, "{name}: stdout={stdout}\nstderr={stderr}");
        assert!(
            !stdout.contains(&marker) && !stderr.contains(&marker),
            "{name} must be redacted from output: stdout={stdout}\nstderr={stderr}"
        );
    }
    Ok(())
}

#[test]
fn exec_leaves_an_ordinary_value_visible() -> TestResult {
    let repo = TestRepo::new()?;
    let (stdout, stderr, success) = exec_printf(&repo, &[], "ordinary-exec-output")?;
    assert!(success, "stdout={stdout}\nstderr={stderr}");
    assert!(stdout.contains("ordinary-exec-output"), "{stdout}");
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_non_text_environment_value_neither_aborts_exec_nor_reaches_output() -> TestResult {
    use std::os::unix::ffi::OsStrExt;

    let repo = TestRepo::new()?;
    let value = OsStr::from_bytes(b"not-a-real-value-489212\xff");
    let output = clean_environment_command(CUENV_BIN)
        .args([
            "exec",
            "--path",
            "examples/redaction-repro",
            "--package",
            "examples",
            "printf",
            "exec-ok",
        ])
        .env("UNRELATED_NON_TEXT", value)
        .current_dir(repo.root())
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stdout={stdout}\nstderr={stderr}");
    assert!(stdout.contains("exec-ok"), "{stdout}");
    assert!(
        !stdout.contains("489212") && !stderr.contains("489212"),
        "the value must not be printed: stdout={stdout}\nstderr={stderr}"
    );
    Ok(())
}
