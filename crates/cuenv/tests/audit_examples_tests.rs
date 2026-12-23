//! `cuenv audit` must evaluate every project under `examples/` and never
//! report one as not evaluated. This guards the evaluation path audit uses
//! (it must share the pipeline `cuenv env print`/`cuenv task` use, which
//! enriches `dependsOn` references) rather than calling the CUE engine
//! directly, and the `cuenv.lock` providers the examples pin staying synced.
//!
//! Evaluation has side effects (AutoSync writes `scripts.gen.cue` and updates
//! `.gitignore`), so this copies the module into its own directory rather
//! than running in the real repo checkout: another test evaluating the same
//! `examples/` tree concurrently (`examples_dag_tests`) made this flaky under
//! full nextest parallelism when both wrote to the same shared files.
//!
//! `execute_audit` itself never runs AutoSync (by design: an audit must not
//! write anything), so `examples/scripts`'s `scripts.gen.cue` needs
//! generating up front in the isolated copy. Whether a fresh checkout ever
//! gets one at all used to depend on luck: `ensure_infrastructure_types_current`
//! and the scripts sync both tracked "already handled once this process" in
//! the same claimed-paths set, keyed by the bare project directory, so
//! whichever ran first for a directory silently skipped the other. Fixed in
//! `crates/cuenv/src/commands/autosync.rs`.

use cuenv::commands::CommandExecutor;
use cuenv::commands::audit::{AuditOptions, execute_audit};
use cuenv_core::cue::discovery::discover_env_cue_directories;
use std::error::Error;
use std::fs;
use std::path::Path;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

fn repo_root() -> TestResult<std::path::PathBuf> {
    Ok(Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .ok_or("failed to find project root")?
        .to_path_buf())
}

/// Copy every file under `src` into `dst`, so the test evaluates its own
/// isolated copy of the module instead of the real checkout other tests
/// evaluate concurrently.
fn copy_dir_all(src: &Path, dst: &Path) -> TestResult {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let destination = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_all(&entry.path(), &destination)?;
        } else {
            fs::copy(entry.path(), destination)?;
        }
    }
    Ok(())
}

/// An isolated copy of the module's `examples` package: just what evaluating
/// it needs (`cue.mod`, `schema`, `contrib`, `examples`, `cuenv.lock`), none
/// of it shared with a concurrently running test.
fn isolated_examples_module() -> TestResult<tempfile::TempDir> {
    let root = repo_root()?;
    let directory = tempfile::Builder::new()
        .prefix("cuenv_audit_examples_")
        .tempdir()?;
    for name in ["cue.mod", "schema", "contrib", "examples"] {
        copy_dir_all(&root.join(name), &directory.path().join(name))?;
    }
    let lockfile = root.join("cuenv.lock");
    if lockfile.is_file() {
        fs::copy(&lockfile, directory.path().join("cuenv.lock"))?;
    }
    Ok(directory)
}

/// Generate every project's `scripts.gen.cue` in the isolated copy, the same
/// way a first-time evaluation of the real checkout would: `execute_audit`
/// never runs AutoSync itself, so a project with `scriptDirs`
/// (`examples/scripts`) only evaluates cleanly once this has run.
fn generate_scripts(module_root: &Path) {
    let executor = CommandExecutor::new("examples".to_string());
    executor.autosync_scripts_only();
    for dir in discover_env_cue_directories(module_root, "examples") {
        // Only here to generate scripts.gen.cue; a project that fails for an
        // unrelated reason (e.g. one needing synced infrastructure provider
        // types this copy doesn't have) is `execute_audit`'s own concern.
        let _ = executor.module(&dir);
    }
}

#[test]
fn every_example_project_is_evaluated() -> TestResult {
    let directory = isolated_examples_module()?;
    generate_scripts(directory.path());
    let original_dir = std::env::current_dir()?;
    std::env::set_current_dir(directory.path())?;

    let outcome = execute_audit(AuditOptions {
        path: None,
        package: "examples",
        json_output: true,
    });

    std::env::set_current_dir(original_dir)?;

    let outcome = outcome.expect("cuenv audit should succeed over examples/");
    assert!(
        !outcome.any_not_evaluated,
        "every example project must evaluate cleanly: {}",
        outcome.output
    );

    let report: serde_json::Value = serde_json::from_str(&outcome.output)?;
    let evaluated = report["evaluated"]
        .as_array()
        .expect("evaluated should be an array");
    assert!(
        !evaluated.is_empty(),
        "expected at least one evaluated example project"
    );
    Ok(())
}
