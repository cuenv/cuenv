use std::ffi::OsStr;
use std::fs;
use std::path::Path;
use std::time::Duration;

use tempfile::TempDir;

use super::engine::{ModuleEvalWait, parse_module_eval_timeout, receive_module_eval_result};
use super::{
    CueEngineError, DEFAULT_MODULE_EVAL_TIMEOUT, EVAL_TIMEOUT_ENV_VAR, ModuleResult, Result,
    evaluate_cue_file, evaluate_cue_package, get_bridge_version,
};

type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

fn create_test_module(root: &Path) {
    fs::create_dir_all(root.join("cue.mod")).unwrap();
    fs::write(
        root.join("cue.mod/module.cue"),
        "module: \"test.example/engine@v0\"\nlanguage: version: \"v0.18.0\"\n",
    )
    .unwrap();
}

#[test]
fn test_evaluate_cue_package_invalid_path() {
    let invalid_path = Path::new("/nonexistent/\u{0000}/invalid");
    let result = evaluate_cue_package(invalid_path, "test");

    assert!(result.is_err());
    let error = result.unwrap_err();
    assert!(
        matches!(error, CueEngineError::Configuration { .. }),
        "unexpected error: {error:?}"
    );
}

#[test]
fn evaluate_cue_file_preserves_module_imports_and_isolates_siblings()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    std::fs::create_dir_all(root.path().join("cue.mod"))?;
    std::fs::create_dir_all(root.path().join("shared"))?;
    std::fs::write(
        root.path().join("cue.mod/module.cue"),
        "module: \"example.org/rules@v0\"\nlanguage: version: \"v0.18.0\"\n",
    )?;
    std::fs::write(
        root.path().join("shared/schema.cue"),
        "package shared\n#Rules: {answer: 42}\n",
    )?;
    std::fs::write(root.path().join("env.cue"), "package cuenv\nanswer: 1\n")?;
    let file = root.path().join(".rules.cue");
    std::fs::write(
        &file,
        "package cuenv\nimport \"example.org/rules/shared\"\nshared.#Rules\n",
    )?;
    assert_eq!(evaluate_cue_file(&file)?, serde_json::json!({"answer": 42}));
    Ok(())
}

#[test]
fn test_evaluate_cue_package_invalid_package_name() {
    let temp_dir = TempDir::new().unwrap();

    let result = evaluate_cue_package(temp_dir.path(), "test\0package");

    assert!(result.is_err());
    let error = result.unwrap_err();
    assert!(
        matches!(error, CueEngineError::Configuration { .. }),
        "unexpected error: {error:?}"
    );
}

#[test]
fn test_evaluate_cue_package_nonexistent_directory() {
    let nonexistent = Path::new("/definitely/does/not/exist/12345");
    let error = evaluate_cue_package(nonexistent, "env").unwrap_err();
    assert_ne!(error.to_string(), "");
}

#[test]
fn test_evaluate_cue_package_with_valid_setup() {
    let temp_dir = TempDir::new().unwrap();
    create_test_module(temp_dir.path());
    fs::write(
        temp_dir.path().join("env.cue"),
        "package cuenv\nenv: {TEST_VAR: \"test_value\", NUMBER: 42}\n",
    )
    .unwrap();
    let json = evaluate_cue_package(temp_dir.path(), "cuenv").unwrap();
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["env"]["TEST_VAR"], "test_value");
    assert_eq!(value["env"]["NUMBER"], 42);
}

#[test]
fn test_evaluate_cue_error_handling() {
    let temp_dir = TempDir::new().unwrap();
    create_test_module(temp_dir.path());
    fs::write(
        temp_dir.path().join("env.cue"),
        "package cuenv\nthis is not valid CUE syntax {\n",
    )
    .unwrap();
    let error = evaluate_cue_package(temp_dir.path(), "cuenv").unwrap_err();
    assert_ne!(error.to_string(), "");
}

#[test]
fn test_path_conversion_edge_cases() {
    let temp_dir = TempDir::new().unwrap();
    create_test_module(temp_dir.path());
    let path_with_spaces = temp_dir.path().join("dir with spaces");
    fs::create_dir(&path_with_spaces).unwrap();
    fs::write(
        path_with_spaces.join("env.cue"),
        "package env\nanswer: 42\n",
    )
    .unwrap();
    let json = evaluate_cue_package(&path_with_spaces, "env").unwrap();
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["answer"], 42);
}

#[test]
fn test_repeated_evaluation_stress() {
    let temp_dir = TempDir::new().unwrap();
    create_test_module(temp_dir.path());
    fs::write(
        temp_dir.path().join("env.cue"),
        "package cuenv\nenv: {TEST: \"value\"}\n",
    )
    .unwrap();
    for _ in 0..100 {
        let json = evaluate_cue_package(temp_dir.path(), "cuenv").unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["env"]["TEST"], "value");
    }
}

#[test]
fn test_get_bridge_version() {
    let version = get_bridge_version().unwrap();
    assert!(
        version.starts_with("bridge/1"),
        "unexpected engine version: {version}"
    );
    assert!(
        version.contains("rscue "),
        "missing rscue engine identifier: {version}"
    );
}

#[test]
fn test_error_message_parsing() {
    let temp_dir = TempDir::new().unwrap();
    create_test_module(temp_dir.path());
    fs::write(
        temp_dir.path().join("env.cue"),
        "package cuenv\nanswer: 42\n",
    )
    .unwrap();
    let error = evaluate_cue_package(temp_dir.path(), "nonexistent_package").unwrap_err();
    assert_ne!(error.to_string(), "");
}

#[test]
fn test_path_edge_cases() {
    let temp_dir = TempDir::new().unwrap();
    create_test_module(temp_dir.path());
    fs::write(
        temp_dir.path().join("env.cue"),
        "package cuenv\nanswer: 42\n",
    )
    .unwrap();
    let json = evaluate_cue_package(temp_dir.path(), "").unwrap();
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["answer"], 42);
}

#[test]
fn test_module_eval_timeout_defaults_when_unset_or_empty() -> TestResult {
    assert_eq!(
        parse_module_eval_timeout(None)?,
        DEFAULT_MODULE_EVAL_TIMEOUT
    );
    assert_eq!(
        parse_module_eval_timeout(Some(OsStr::new("")))?,
        DEFAULT_MODULE_EVAL_TIMEOUT
    );
    assert_eq!(
        parse_module_eval_timeout(Some(OsStr::new("  ")))?,
        DEFAULT_MODULE_EVAL_TIMEOUT
    );
    assert_eq!(DEFAULT_MODULE_EVAL_TIMEOUT, Duration::from_secs(60));
    Ok(())
}

#[test]
fn test_module_eval_timeout_parses_whole_seconds() -> TestResult {
    assert_eq!(
        parse_module_eval_timeout(Some(OsStr::new("1")))?,
        Duration::from_secs(1)
    );
    assert_eq!(
        parse_module_eval_timeout(Some(OsStr::new(" 120 ")))?,
        Duration::from_secs(120)
    );
    Ok(())
}

#[test]
fn test_module_eval_timeout_rejects_invalid_values() {
    for value in ["0", "-5", "abc", "1.5", "10s", "18446744073709551616"] {
        let err = parse_module_eval_timeout(Some(OsStr::new(value)))
            .expect_err("invalid timeout value must be rejected");
        let message = err.to_string();
        assert!(
            matches!(err, CueEngineError::Configuration { .. }),
            "unexpected error kind for {value:?}: {message}"
        );
        assert!(message.contains(EVAL_TIMEOUT_ENV_VAR), "{message}");
        assert!(message.contains(value), "{message}");
        assert!(
            message.contains("positive whole number of seconds"),
            "{message}"
        );
    }
}

#[cfg(unix)]
#[test]
fn test_module_eval_timeout_rejects_non_utf8_value() {
    use std::os::unix::ffi::OsStrExt;

    let err = parse_module_eval_timeout(Some(OsStr::from_bytes(&[0x31, 0xff])))
        .expect_err("non-UTF-8 timeout value must be rejected");
    assert!(matches!(err, CueEngineError::Configuration { .. }));
    assert!(err.to_string().contains(EVAL_TIMEOUT_ENV_VAR));
}

#[test]
fn test_module_eval_timeout_error_names_env_var() {
    let (_tx, rx) = std::sync::mpsc::sync_channel::<Result<ModuleResult>>(1);
    let err = receive_module_eval_result(
        &rx,
        &ModuleEvalWait {
            module_root: Path::new("/tmp/module"),
            package_name: "cuenv",
            timeout: Duration::from_millis(1),
        },
    )
    .expect_err("an unanswered evaluation must time out");
    let message = err.to_string();
    assert!(message.contains("CUE evaluation timed out"), "{message}");
    assert!(message.contains("/tmp/module"), "{message}");
    assert!(message.contains(EVAL_TIMEOUT_ENV_VAR), "{message}");
}
