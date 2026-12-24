use cuenv_core::environment::Environment;
use cuenv_core::{Error, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;

/// The shell-convention exit code of a finished process: its status, or
/// 128 plus the signal that killed it.
fn exit_code_of(status: std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return 128_i32.saturating_add(signal);
        }
    }
    status.code().unwrap_or(1)
}

/// Execute an arbitrary command with the cuenv environment
///
/// Output is inherited while no secret is registered with `cuenv_events`;
/// once one is, it goes through the shared redactor. Use
/// [`execute_command_with_redaction`] to register values of its own.
///
/// # Errors
///
/// Returns an error when the hermetic home directories cannot be created or
/// the command cannot be started.
pub async fn execute_command(
    command: &str,
    args: &[String],
    environment: &Environment,
) -> Result<i32> {
    execute_command_with_redaction(CommandExecution {
        command,
        args,
        environment,
        secrets: &[],
    })
    .await
}

/// A command and its environment and secrets for output redaction.
pub struct CommandExecution<'command> {
    /// Executable to run.
    pub command: &'command str,
    /// Arguments passed to the executable.
    pub args: &'command [String],
    /// Environment applied to the child process.
    pub environment: &'command Environment,
    /// Values to redact from captured output.
    pub secrets: &'command [String],
}

/// Execute a command with secret redaction
///
/// Every secret registered with `cuenv_events` and every value in `secrets`
/// is replaced in stdout and stderr by the shared redactor.
///
/// # Errors
///
/// Returns an error when the hermetic home directories cannot be created, or
/// the command cannot be started or waited on.
pub async fn execute_command_with_redaction(request: CommandExecution<'_>) -> Result<i32> {
    let CommandExecution {
        command,
        args,
        environment,
        secrets,
    } = request;
    tracing::info!("Executing command: {} {:?}", command, args);
    let mut cmd = Command::new(command);
    cmd.args(args);

    let env_vars = hermetic_exec_environment(environment)?;
    for (key, value) in env_vars {
        cmd.env(key, value);
    }
    cmd.env_remove("CUENV_HOOK_SESSION");

    // One redaction engine for every sink: the values this command was given
    // join the process-wide registry, which already holds what the resolvers
    // registered. Only when nothing at all is registered may the child write
    // to the terminal directly.
    cuenv_events::register_secrets(secrets.iter().cloned());
    if !cuenv_events::redaction::has_secrets() {
        cmd.stdout(Stdio::inherit());
        cmd.stderr(Stdio::inherit());
        cmd.stdin(Stdio::inherit());
        let status = cmd.status().await.map_err(|e| {
            Error::configuration(format!("Failed to execute command '{}': {}", command, e))
        })?;
        return Ok(exit_code_of(status));
    }

    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    cmd.stdin(Stdio::inherit());

    let mut child = cmd.spawn().map_err(|e| {
        Error::configuration(format!("Failed to execute command '{}': {}", command, e))
    })?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| Error::execution("stdout pipe not available"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| Error::execution("stderr pipe not available"))?;

    let stdout_task = tokio::spawn(async move {
        forward_redacted_lines(stdout, |line| cuenv_events::emit_stdout!(line)).await;
    });
    let stderr_task = tokio::spawn(async move {
        forward_redacted_lines(stderr, |line| cuenv_events::emit_stderr!(line)).await;
    });

    let status = child.wait().await.map_err(|e| {
        Error::configuration(format!("Failed to wait for command '{}': {}", command, e))
    })?;

    let _ = stdout_task.await;
    let _ = stderr_task.await;

    Ok(exit_code_of(status))
}

/// Read `stream` to its end, passing each line through the shared redactor
/// before `emit` sees it.
///
/// Lines are read as bytes, so output that is not UTF-8 neither stops the
/// reader (the child would block on a full pipe) nor reaches the sink
/// unredacted.
async fn forward_redacted_lines(stream: impl tokio::io::AsyncRead + Unpin, emit: impl Fn(&str)) {
    use tokio::io::{AsyncBufReadExt, BufReader};

    let mut reader = BufReader::new(stream);
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        match reader.read_until(b'\n', &mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let text = String::from_utf8_lossy(&buffer);
                let line = text.trim_end_matches(['\n', '\r']);
                emit(&cuenv_events::redact(line));
            }
        }
    }
}

/// Build a hermetic `cuenv exec` environment with a writable, persistent home.
///
/// `HOME` is deliberately isolated from the caller, but commands such as
/// `cuenv secrets setup` still need somewhere writable for their caches. The
/// home normally lives under cuenv's cache root so it survives separate
/// `cuenv exec` invocations. Sandboxed builds can make that root unwritable;
/// in that case, fall back to a private directory under the system temp root.
fn hermetic_exec_environment(environment: &Environment) -> Result<HashMap<String, String>> {
    let mut merged = environment.merge_with_system_hermetic();
    let home = if let Some(value) = environment.get("HOME") {
        PathBuf::from(value)
    } else {
        let path = default_exec_home()?;
        merged.insert("HOME".to_string(), path.to_string_lossy().into_owned());
        path
    };

    for (name, relative_path) in [
        ("XDG_CONFIG_HOME", ".config"),
        ("XDG_CACHE_HOME", ".cache"),
        ("XDG_DATA_HOME", ".local/share"),
        ("XDG_STATE_HOME", ".local/state"),
    ] {
        if environment.get(name).is_none() {
            let path = home.join(relative_path);
            create_directory(&path)?;
            merged.insert(name.to_string(), path.to_string_lossy().into_owned());
        }
    }

    Ok(merged)
}

fn default_exec_home() -> Result<PathBuf> {
    if let Ok(cache_root) = cuenv_core::paths::cache_dir() {
        let home = cache_root.join("exec-home");
        match create_private_directory(&home) {
            Ok(()) => return Ok(home),
            Err(error) => tracing::debug!(
                path = %home.display(),
                %error,
                "cuenv cache directory is unavailable for hermetic exec home"
            ),
        }
    }

    let home = temporary_exec_home();
    create_private_directory(&home)?;
    Ok(home)
}

#[cfg(unix)]
fn temporary_exec_home() -> PathBuf {
    let uid = rustix::process::geteuid().as_raw();
    std::env::temp_dir()
        .join(format!("cuenv-{uid}"))
        .join("exec-home")
}

#[cfg(not(unix))]
fn temporary_exec_home() -> PathBuf {
    std::env::temp_dir().join("cuenv").join("exec-home")
}

fn create_private_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
            .map_err(|error| {
                Error::io_with_path("create hermetic exec home", path.to_path_buf(), error)
            })?;
    }

    #[cfg(not(unix))]
    create_directory(path)?;

    Ok(())
}

fn create_directory(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path).map_err(|error| {
        Error::io_with_path("create hermetic exec directory", path.to_path_buf(), error)
    })?;
    Ok(())
}
