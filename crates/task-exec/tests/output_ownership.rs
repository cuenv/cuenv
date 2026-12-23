//! A task's output declarations decide what it writes, not what it may delete.
//!
//! `dist/*.txt` matches a hand-written `dist/keep.txt` as well as a built
//! `dist/a.txt`. These tests run real tasks, first runs and cache hits, and
//! check that a file the task never wrote survives, that a file it demonstrably
//! wrote and no longer produces goes away, and that a cache hit leaves the
//! workspace holding what the cache holds, even after someone edited it.

use cuenv_cas::{LocalActionCache, LocalCas};
use cuenv_core::OutputCapture;
use cuenv_core::environment::Environment;
use cuenv_core::tasks::{Hermetic, HermeticOptions, Sandbox};
use cuenv_task_exec::cache::TaskCacheConfig;
use cuenv_task_exec::executor::{ExecutorConfig, TaskExecutor};
use cuenv_task_exec::{Input, Task, TaskCacheMode, TaskCachePolicy};
use cuenv_vcs::WalkHasher;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

/// A shell fragment that prints 16 random bytes as hex. A cache hit replays
/// the first run's stdout, so a repeated nonce proves no process ran.
const PRINT_NONCE: &str = "od -An -N16 -tx1 /dev/urandom | tr -d ' \\n'; echo";

fn build_executor(workspace: &Path, cache_root: &Path) -> cuenv_cas::Result<TaskExecutor> {
    let cache = TaskCacheConfig {
        cas: Arc::new(LocalCas::open(cache_root)?),
        action_cache: Arc::new(LocalActionCache::open(cache_root)?),
        vcs_hasher: Arc::new(WalkHasher::new(workspace)),
        vcs_hasher_root: workspace.to_path_buf(),
        action_semantics_version: 1,
        runtime_identity_properties: BTreeMap::new(),
        cache_disabled_reason: None,
        secret_salt: Some("test-salt".to_string()),
        mode_override: None,
        cache_root: cache_root.to_path_buf(),
        publisher: None,
    };
    let mut environment = Environment::new();
    environment.set(
        "PATH".to_string(),
        std::env::var("PATH").unwrap_or_default(),
    );
    Ok(TaskExecutor::new(ExecutorConfig {
        capture_output: OutputCapture::Capture,
        project_root: workspace.to_path_buf(),
        cache: Some(cache),
        environment,
        ..Default::default()
    }))
}

fn task(script: &str, outputs: &[&str]) -> Task {
    Task {
        command: "sh".to_string(),
        args: vec!["-c".to_string(), script.to_string()],
        inputs: vec![Input::Path("src.txt".to_string())],
        outputs: outputs.iter().map(|output| (*output).to_string()).collect(),
        cache: Some(TaskCachePolicy {
            mode: TaskCacheMode::ReadWrite,
            max_age: None,
        }),
        hermetic: Hermetic::Options(HermeticOptions {
            passthrough: Vec::new(),
            sandbox: Some(Sandbox::Dir),
            network: false,
        }),
        ..Task::default()
    }
}

/// Writes `text` to `path` and ages its modification time, so that a later
/// edit of the same length is still a different file to the cache.
fn write_aged(path: &Path, text: &str) -> std::io::Result<()> {
    fs::write(path, text)?;
    fs::File::options()
        .write(true)
        .open(path)?
        .set_modified(SystemTime::now() - Duration::from_secs(3600))
}

fn read(workspace: &Path, relative: &str) -> Option<String> {
    fs::read_to_string(workspace.join(relative)).ok()
}

/// Names the task's one file after the source, so changing the source changes
/// which file the task produces.
fn per_source_file() -> Task {
    task(
        "mkdir -p dist && cp src.txt \"dist/$(cat src.txt).txt\"",
        &["dist/*.txt"],
    )
}

#[tokio::test]
async fn a_file_the_task_never_wrote_survives_every_run() {
    let workspace = TempDir::new().unwrap();
    let cache_root = TempDir::new().unwrap();
    let root = workspace.path();
    fs::create_dir(root.join("dist")).unwrap();
    fs::write(root.join("dist/keep.txt"), "handwritten").unwrap();
    fs::write(root.join("src.txt"), "a").unwrap();

    let executor = build_executor(root, cache_root.path()).unwrap();
    let task = per_source_file();

    // First run: nothing was recorded as the task's, so nothing is removed.
    let first = executor.execute_task("build", &task).await.unwrap();
    assert!(first.success, "stderr: {}", first.stderr);
    assert_eq!(read(root, "dist/keep.txt").as_deref(), Some("handwritten"));
    assert_eq!(read(root, "dist/a.txt").as_deref(), Some("a"));

    // The source changes: a new action, a different file. The stale file the
    // task wrote goes; the one it did not write stays.
    fs::write(root.join("src.txt"), "b").unwrap();
    let second = executor.execute_task("build", &task).await.unwrap();
    assert!(second.success, "stderr: {}", second.stderr);
    assert_eq!(read(root, "dist/keep.txt").as_deref(), Some("handwritten"));
    assert_eq!(read(root, "dist/b.txt").as_deref(), Some("b"));
    assert_eq!(read(root, "dist/a.txt"), None, "owned and stale: removed");

    // Back to the first source: a cache hit. The same holds.
    fs::write(root.join("src.txt"), "a").unwrap();
    let third = executor.execute_task("build", &task).await.unwrap();
    assert!(third.success, "stderr: {}", third.stderr);
    assert_eq!(read(root, "dist/keep.txt").as_deref(), Some("handwritten"));
    assert_eq!(read(root, "dist/a.txt").as_deref(), Some("a"));
    assert_eq!(read(root, "dist/b.txt"), None, "owned and stale: removed");
}

#[tokio::test]
async fn a_stale_output_somebody_edited_is_kept() {
    let workspace = TempDir::new().unwrap();
    let cache_root = TempDir::new().unwrap();
    let root = workspace.path();
    fs::write(root.join("src.txt"), "a").unwrap();

    let executor = build_executor(root, cache_root.path()).unwrap();
    let task = per_source_file();
    executor.execute_task("build", &task).await.unwrap();

    // The user keeps notes in a built file. It is no longer purely the task's.
    write_aged(&root.join("dist/a.txt"), "a, with my notes").unwrap();

    fs::write(root.join("src.txt"), "b").unwrap();
    executor.execute_task("build", &task).await.unwrap();
    assert_eq!(
        read(root, "dist/a.txt").as_deref(),
        Some("a, with my notes")
    );
    assert_eq!(read(root, "dist/b.txt").as_deref(), Some("b"));
}

#[tokio::test]
async fn a_file_named_outright_is_the_tasks_to_replace_or_remove() {
    let workspace = TempDir::new().unwrap();
    let cache_root = TempDir::new().unwrap();
    let root = workspace.path();
    fs::write(root.join("src.txt"), "a").unwrap();
    fs::write(root.join("report.txt"), "left by an earlier tool").unwrap();

    let executor = build_executor(root, cache_root.path()).unwrap();
    // The task declares `report.txt` by name and writes it only for source `a`.
    let task = task(
        "if [ \"$(cat src.txt)\" = a ]; then cp src.txt report.txt; fi",
        &["report.txt"],
    );
    executor.execute_task("report", &task).await.unwrap();
    assert_eq!(read(root, "report.txt").as_deref(), Some("a"));

    fs::write(root.join("src.txt"), "b").unwrap();
    executor.execute_task("report", &task).await.unwrap();
    assert_eq!(
        read(root, "report.txt"),
        None,
        "a declared output the task no longer produces is stale"
    );
}

#[tokio::test]
async fn a_cache_hit_restores_a_directory_that_was_edited() {
    let workspace = TempDir::new().unwrap();
    let cache_root = TempDir::new().unwrap();
    let root = workspace.path();
    fs::write(root.join("src.txt"), "a").unwrap();

    let executor = build_executor(root, cache_root.path()).unwrap();
    let script = format!("mkdir -p dist && cp src.txt dist/a.txt && {PRINT_NONCE}");
    let task = task(&script, &["dist"]);

    let first = executor.execute_task("build", &task).await.unwrap();
    assert!(first.success, "stderr: {}", first.stderr);
    assert_eq!(read(root, "dist/a.txt").as_deref(), Some("a"));

    // Untouched, the hit leaves the directory alone.
    let untouched = executor.execute_task("build", &task).await.unwrap();
    assert_eq!(untouched.stdout, first.stdout, "a hit replays stdout");

    // Edited by hand, in place and to the same length.
    write_aged(&root.join("dist/a.txt"), "z").unwrap();
    fs::write(root.join("dist/extra.txt"), "stray").unwrap();
    let hit = executor.execute_task("build", &task).await.unwrap();
    assert_eq!(hit.stdout, first.stdout, "still a hit, not a rerun");
    assert_eq!(
        read(root, "dist/a.txt").as_deref(),
        Some("a"),
        "the hit restores what the cache holds"
    );
    assert_eq!(read(root, "dist/extra.txt"), None);
}
