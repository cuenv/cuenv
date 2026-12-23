//! Regression tests for CUE module evaluation count.
//!
//! These tests verify evaluation scope behavior:
//! - path sync evaluates only local scope
//! - workspace sync (`-A`) evaluates workspace scope in one recursive module evaluation
//!
//! Note: These tests run against a copy of the cuenv repository,
//! since setting up a proper CUE environment with schema imports in a temp
//! directory is complex, and never against the checkout itself.

use std::error::Error;
use std::ffi::OsStr;
use std::path::Path;
use std::process::Command;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

/// Create a Command with a clean environment (no CI vars leaking), and a home
/// and cache of its own so the run touches nothing of the machine's.
fn clean_environment_command(bin: impl AsRef<OsStr>, home: &Path) -> Command {
    let mut cmd = Command::new(bin);
    cmd.env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("CUENV_CACHE_DIR", home.join("cache"))
        .env("USER", std::env::var("USER").unwrap_or_default());
    cmd
}

/// Directories of the checkout that hold no project.
const SKIPPED: [&str; 6] = [
    ".git",
    "target",
    "node_modules",
    ".cuenv",
    ".direnv",
    "result",
];

/// Copy the files of the checkout `src` into `dst`, without its build output
/// and history: what `cuenv sync` reads, without the checkout it would write
/// to. Projects embed scripts and data, so every file is copied, not only the
/// CUE ones.
fn copy_checkout(src: &Path, dst: &Path) -> TestResult {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if entry.file_type()?.is_dir() {
            if !SKIPPED.iter().any(|skipped| name == *skipped) {
                copy_checkout(&entry.path(), &dst.join(&name))?;
            }
        } else if entry.file_type()?.is_file() {
            std::fs::copy(entry.path(), dst.join(&name))?;
        }
    }
    Ok(())
}

/// Run cuenv with debug logging in `project_root` and return its stderr.
fn run_cuenv(project_root: &Path, home: &Path, args: &[&str]) -> TestResult<String> {
    let mut cmd = clean_environment_command(env!("CARGO_BIN_EXE_cuenv"), home);
    cmd.arg("-L").arg("debug");
    cmd.args(args).current_dir(project_root);
    Ok(String::from_utf8_lossy(&cmd.output()?.stderr).into_owned())
}

/// Run cuenv with debug logging in a copy of this repository
/// and count module evaluations. The copy is the test's own: `cuenv sync`
/// writes generated files, and tests that run it in the real checkout change
/// it and race each other.
///
/// The command runs twice and the second run is counted. A first sync writes
/// the gitignored `scripts.gen.cue`, and evaluates again to read it; a
/// checkout that has already synced does not. The count belongs to the second.
fn count_evaluate_module_calls_in_repo(args: &[&str]) -> TestResult<usize> {
    let repository = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent() // crates
        .and_then(|p| p.parent()) // project root
        .ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::NotFound, "failed to find project root")
        })?;
    let scratch = tempfile::tempdir()?;
    let project_root = scratch.path().join("checkout");
    copy_checkout(repository, &project_root)?;
    gix::init(&project_root)?;
    let home = scratch.path().join("home");
    std::fs::create_dir_all(&home)?;

    run_cuenv(&project_root, &home, args)?;
    let stderr = run_cuenv(&project_root, &home, args)?;

    // The exit status is not asserted: the infrastructure step of `sync`
    // downloads providers, which fails in an offline build sandbox after the
    // evaluations being counted have run. What the count needs is that sync got
    // past loading the project, which the first generation step shows. A run
    // that died earlier would otherwise pass the upper bound with zero.
    assert!(
        stderr.contains("Starting ignore file generation"),
        "cuenv {args:?} stopped before generating anything, so its evaluations say nothing: {stderr}"
    );

    // Count occurrences of the module evaluation log message
    // This message is logged at INFO level in cuengine::evaluate_module
    Ok(stderr
        .matches("Starting module-wide CUE evaluation")
        .count())
}

/// Test that workspace sync (`-A`) uses one recursive workspace evaluation in this repo.
#[test]
fn test_sync_all_uses_single_workspace_evaluation() -> TestResult {
    let eval_count = count_evaluate_module_calls_in_repo(&["sync", "-A"])?;
    assert!(
        eval_count == 1,
        "sync -A should evaluate workspace scope with one recursive module evaluation in this repository, but evaluated {eval_count}"
    );
    Ok(())
}

/// Test that path sync stays path-local.
#[test]
fn test_sync_path_evaluates_local_scope() -> TestResult {
    let eval_count = count_evaluate_module_calls_in_repo(&["sync"])?;
    assert!(
        eval_count <= 2,
        "sync (without -A) should stay path-local and avoid workspace fan-out, but evaluated {eval_count} modules"
    );
    Ok(())
}
