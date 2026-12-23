//! Shared helpers for tests that evaluate the module's `examples/` tree.
//!
//! Evaluation has side effects (AutoSync writes `scripts.gen.cue` and updates
//! `.gitignore`), and under full nextest parallelism each `#[test]` runs as
//! its own process, so two tests evaluating the real checkout concurrently
//! can race on the same generated files. Give each test its own isolated
//! copy of the module instead.

use std::error::Error;
use std::fs;
use std::path::Path;

use cuenv::commands::CommandExecutor;
use cuenv_core::cue::discovery::discover_env_cue_directories;

pub type TestResult<T = ()> = Result<T, Box<dyn Error>>;

pub fn repo_root() -> TestResult<std::path::PathBuf> {
    Ok(Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .ok_or("failed to find project root")?
        .to_path_buf())
}

/// Copy every file under `src` into `dst`, so a test evaluates its own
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
///
/// `scripts.gen.cue` is pre-generated for every discovered project, the same
/// way a first-time evaluation of the real checkout would: a project using
/// `scriptDirs` (`examples/scripts`) only evaluates cleanly once that has
/// run, and nothing else in this isolated copy will run AutoSync for it
/// (`cuenv audit`'s evaluation path never does, by design).
pub fn isolated_examples_module() -> TestResult<tempfile::TempDir> {
    let root = repo_root()?;
    let directory = tempfile::Builder::new()
        .prefix("cuenv_examples_module_")
        .tempdir()?;
    for name in ["cue.mod", "schema", "contrib", "examples"] {
        copy_dir_all(&root.join(name), &directory.path().join(name))?;
    }
    let lockfile = root.join("cuenv.lock");
    if lockfile.is_file() {
        fs::copy(&lockfile, directory.path().join("cuenv.lock"))?;
    }
    generate_scripts(directory.path());
    Ok(directory)
}

/// Generate every project's `scripts.gen.cue` under `module_root`.
fn generate_scripts(module_root: &Path) {
    let executor = CommandExecutor::new("examples".to_string());
    executor.autosync_scripts_only();
    for dir in discover_env_cue_directories(module_root, "examples") {
        // Only here to generate scripts.gen.cue; a project that fails for an
        // unrelated reason (e.g. one needing synced infrastructure provider
        // types this copy doesn't have) is the calling test's own concern.
        let _ = executor.module(&dir);
    }
}
