//! `COMPLETE` is the variable shell completion talks through. A wrapper that
//! inherits it set to nothing, or to a value that is no shell, must still get
//! the command it asked for, or a refusal, never a silent success.
use std::error::Error;
use std::process::{Command, Output};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

fn version_with(complete: Option<&str>) -> TestResult<Output> {
    let home = tempfile::tempdir()?;
    let mut command = Command::new(env!("CARGO_BIN_EXE_cuenv"));
    command
        .arg("version")
        .env("HOME", home.path())
        .env("CUENV_CACHE_DIR", home.path().join("cache"))
        .env_remove("COMPLETE");
    if let Some(value) = complete {
        command.env("COMPLETE", value);
    }
    Ok(command.output()?)
}

#[test]
fn an_empty_or_zero_value_runs_the_command() -> TestResult {
    let first_line = |output: &Output| {
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .next()
            .map(str::to_owned)
    };
    let plain = version_with(None)?;
    assert!(plain.status.success());
    let expected = first_line(&plain).ok_or("version prints something")?;

    for value in ["", "0"] {
        let output = version_with(Some(value))?;
        assert!(output.status.success(), "COMPLETE={value:?}");
        assert_eq!(
            first_line(&output),
            Some(expected.clone()),
            "COMPLETE={value:?}"
        );
    }
    Ok(())
}

#[test]
fn a_value_naming_no_shell_is_refused() -> TestResult {
    let output = version_with(Some("not-a-shell"))?;
    assert!(
        !output.status.success(),
        "the command did not run, so it must not report success"
    );
    assert!(
        output.stdout.is_empty(),
        "no version text for a refused request"
    );
    Ok(())
}

#[test]
fn a_real_registration_request_is_still_answered() -> TestResult {
    let output = version_with(Some("bash"))?;
    assert!(output.status.success());
    let script = String::from_utf8_lossy(&output.stdout);
    assert!(script.contains("complete"), "{script}");
    Ok(())
}
