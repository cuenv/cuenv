//! Tests for evaluation edge cases and error paths.

use std::error::Error;
use std::path::Path;
use tempfile::TempDir;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

fn create_module(root: &Path) -> TestResult {
    std::fs::create_dir_all(root.join("cue.mod"))?;
    std::fs::write(
        root.join("cue.mod/module.cue"),
        "module: \"test.example/edge-cases@v0\"\nlanguage: version: \"v0.18.0\"\n",
    )?;
    Ok(())
}

#[test]
fn test_evaluate_cue_package_null_bytes_in_path() {
    let result = cuenv_core::cue::evaluate_cue_package(Path::new("invalid\0path"), "test");
    assert!(result.is_err());
}

#[test]
fn test_evaluate_cue_package_error_prefix_response() -> TestResult {
    let temp_dir = TempDir::new()?;
    create_module(temp_dir.path())?;
    std::fs::write(
        temp_dir.path().join("invalid.cue"),
        "package test\n\nthis is { completely invalid CUE syntax @#$%",
    )?;
    let error = cuenv_core::cue::evaluate_cue_package(temp_dir.path(), "test").unwrap_err();
    assert_ne!(error.to_string(), "");
    Ok(())
}

#[test]
fn test_evaluate_cue_package_various_names() -> TestResult {
    let temp_dir = TempDir::new()?;
    create_module(temp_dir.path())?;
    for name in ["a".repeat(1000), "test_package_123".to_string()] {
        std::fs::write(
            temp_dir.path().join("env.cue"),
            format!("package {name}\nanswer: 42\n"),
        )?;
        let json = cuenv_core::cue::evaluate_cue_package(temp_dir.path(), &name)?;
        let value: serde_json::Value = serde_json::from_str(&json)?;
        assert_eq!(value["answer"], 42);
    }
    Ok(())
}

#[test]
fn test_evaluate_cue_empty_directory_returns_error() -> TestResult {
    let temp_dir = TempDir::new()?;
    create_module(temp_dir.path())?;
    let error = cuenv_core::cue::evaluate_cue_package(temp_dir.path(), "nonexistent").unwrap_err();
    assert_ne!(error.to_string(), "");
    Ok(())
}

#[test]
fn test_evaluate_cue_with_nonmatching_package() -> TestResult {
    let temp_dir = TempDir::new()?;
    create_module(temp_dir.path())?;
    std::fs::write(
        temp_dir.path().join("broken.cue"),
        "package wrong\nvalue: true\n",
    )?;
    let error = cuenv_core::cue::evaluate_cue_package(temp_dir.path(), "different").unwrap_err();
    assert_ne!(error.to_string(), "");
    Ok(())
}
