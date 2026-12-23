use super::TestResult;
use std::path::Path;
use std::{fs, io};
use tempfile::TempDir;

fn write_env(temp_dir: &TempDir, cue_content: &str) -> TestResult {
    fs::write(temp_dir.path().join("env.cue"), cue_content)?;
    Ok(())
}

fn path_arg(path: &Path) -> TestResult<&str> {
    path.to_str()
        .ok_or_else(|| io::Error::other(format!("path is not valid UTF-8: {}", path.display())))
        .map_err(Into::into)
}

fn find_path_line<'a>(stdout: &'a str, expected_prefix: &str) -> TestResult<&'a str> {
    stdout
        .lines()
        .find(|line| line.starts_with(expected_prefix) || line.contains("PATH"))
        .ok_or_else(|| io::Error::other(format!("missing PATH line in output: {stdout}")))
        .map_err(Into::into)
}

#[test]
fn test_exec_hermetic_path_no_host_pollution() -> TestResult {
    let temp_dir = super::create_test_dir()?;
    super::init_cue_module(temp_dir.path())?;

    // Create a minimal project whose exec command receives a custom PATH.
    // Use the absolute path of the command since PATH is hermetic; `exec`
    // matches the command as it is typed.
    let printenv = super::find_in_path("printenv")?;
    let cue_content = format!(
        r#"package test

name: "test"

vars: {{
    PATH: "/cuenv/tools/bin"
}}

exec: "{printenv}": env: PATH: vars.PATH"#
    );

    write_env(&temp_dir, &cue_content)?;

    // Run printenv PATH via exec
    let (stdout, _stderr, success) = super::run_cuenv(&[
        "exec",
        "-p",
        path_arg(temp_dir.path())?,
        "--package",
        "test",
        &printenv,
        "PATH",
    ])?;

    assert!(success, "Command should succeed");

    // PATH should be exactly what we set, not polluted with host paths
    let path = stdout.trim();
    assert_eq!(
        path, "/cuenv/tools/bin",
        "PATH should be exactly what was set in env.cue, not polluted with host PATH. Got: {path}"
    );

    // Verify it does NOT contain common host paths
    assert!(
        !path.contains("/usr/bin"),
        "PATH should not contain /usr/bin (host pollution)"
    );
    assert!(
        !path.contains("/usr/local"),
        "PATH should not contain /usr/local (host pollution)"
    );
    assert!(
        !path.contains("/opt/homebrew"),
        "PATH should not contain /opt/homebrew (host pollution)"
    );
    Ok(())
}

#[test]
fn test_task_hermetic_path_no_host_pollution() -> TestResult {
    let temp_dir = super::create_test_dir()?;
    super::init_cue_module(temp_dir.path())?;

    // Create a project with a task that prints PATH
    // Use absolute path since PATH is hermetic
    let printenv = super::find_in_path("printenv")?;
    let cue_content = format!(
        r#"package test

name: "test"

vars: {{
    PATH: "/cuenv/tools/bin"
}}

tasks: {{
    show_path: {{
        command: "{printenv}"
        args: ["PATH"]
        env: PATH: vars.PATH
    }}
}}"#
    );

    write_env(&temp_dir, &cue_content)?;

    // Run the task
    let (stdout, _stderr, success) = super::run_cuenv(&[
        "task",
        "-p",
        path_arg(temp_dir.path())?,
        "--package",
        "test",
        "show_path",
    ])?;

    assert!(success, "Command should succeed");

    // Extract PATH from output (task output includes other info)
    let path_line = find_path_line(&stdout, "/cuenv/tools/bin")?;

    // PATH should be exactly what we set
    assert!(
        path_line.contains("/cuenv/tools/bin"),
        "PATH should contain our custom path. Got output: {stdout}"
    );
    assert!(
        !path_line.contains("/usr/bin"),
        "PATH should not contain /usr/bin (host pollution). Got: {path_line}"
    );
    assert!(
        !path_line.contains("/usr/local"),
        "PATH should not contain /usr/local (host pollution). Got: {path_line}"
    );
    Ok(())
}
