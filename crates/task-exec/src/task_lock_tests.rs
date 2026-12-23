use super::{LockRequest, acquire, lock_path, read_holder};
use crate::cache::TaskCacheConfig;
use crate::{ExecutorConfig, Task, TaskExecutor};
use cuenv_cas::{LocalActionCache, LocalCas};
use cuenv_core::OutputCapture;
use cuenv_core::environment::Environment;
use cuenv_manifest::tasks::{
    Hermetic, HermeticOptions, Input, Sandbox, TaskCacheMode, TaskCachePolicy, TaskLock,
};
use cuenv_vcs::WalkHasher;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;

fn lock_named(name: &str) -> TaskLock {
    TaskLock {
        name: name.to_owned(),
        timeout: None,
    }
}

fn request<'a>(lock: &'a TaskLock, task: &'a str, root: &'a Path) -> LockRequest<'a> {
    LockRequest {
        lock,
        task,
        module_root: root,
    }
}

#[tokio::test]
async fn a_second_task_waits_until_the_first_lets_go() {
    let root = TempDir::new().unwrap();
    let lock = lock_named("dev-db");

    let first = acquire(request(&lock, "migrate", root.path()))
        .await
        .unwrap();
    let mut second = Box::pin(acquire(request(&lock, "seed", root.path())));

    // The second request is still waiting a while after it started.
    let early = tokio::time::timeout(Duration::from_millis(200), &mut second).await;
    assert!(early.is_err(), "the lock was taken twice");

    drop(first);
    let held = tokio::time::timeout(Duration::from_secs(5), second)
        .await
        .expect("the waiter never saw the release")
        .unwrap();
    drop(held);
}

#[tokio::test]
async fn locks_with_different_names_do_not_wait_for_each_other() {
    let root = TempDir::new().unwrap();
    let database = lock_named("dev-db");
    let port = lock_named("port-3000");

    let _first = acquire(request(&database, "migrate", root.path()))
        .await
        .unwrap();
    let second = tokio::time::timeout(
        Duration::from_secs(2),
        acquire(request(&port, "serve", root.path())),
    )
    .await
    .expect("an unrelated lock waited");
    assert!(second.is_ok());
}

#[tokio::test]
async fn a_wait_past_the_timeout_fails_and_names_the_holder() {
    let root = TempDir::new().unwrap();
    let held = lock_named("dev-db");
    let _holder = acquire(request(&held, "migrate", root.path()))
        .await
        .unwrap();

    let impatient = TaskLock {
        name: "dev-db".to_owned(),
        timeout: Some("100ms".to_owned()),
    };
    let error = acquire(request(&impatient, "seed", root.path()))
        .await
        .unwrap_err()
        .to_string();

    assert!(error.contains("task 'seed' waited"), "{error}");
    assert!(error.contains("lock 'dev-db'"), "{error}");
    assert!(error.contains("held by task 'migrate'"), "{error}");
    assert!(
        error.contains(&format!("pid {}", std::process::id())),
        "{error}"
    );
}

#[tokio::test]
async fn the_holder_records_itself_and_clears_the_record_on_release() {
    let root = TempDir::new().unwrap();
    let lock = lock_named("dev-db");
    let path = lock_path(root.path(), "dev-db");

    let held = acquire(request(&lock, "migrate", root.path()))
        .await
        .unwrap();
    let holder = read_holder(&path).expect("a held lock names its holder");
    assert_eq!(holder.task, "migrate");
    assert_eq!(holder.pid, std::process::id());

    drop(held);
    assert!(read_holder(&path).is_none());
}

#[tokio::test]
async fn the_lock_directory_keeps_itself_out_of_version_control() {
    let root = TempDir::new().unwrap();
    let lock = lock_named("dev-db");
    let _held = acquire(request(&lock, "migrate", root.path()))
        .await
        .unwrap();

    let ignore = std::fs::read_to_string(root.path().join(".cuenv/locks/.gitignore")).unwrap();
    assert_eq!(ignore, "*\n");
}

#[tokio::test]
async fn a_lock_without_a_name_or_with_a_bad_timeout_is_refused() {
    let root = TempDir::new().unwrap();

    let nameless = acquire(request(&lock_named(" "), "migrate", root.path()))
        .await
        .unwrap_err()
        .to_string();
    assert!(nameless.contains("empty name"), "{nameless}");

    let bad = TaskLock {
        name: "dev-db".to_owned(),
        timeout: Some("soon".to_owned()),
    };
    let error = acquire(request(&bad, "migrate", root.path()))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("lock.timeout"), "{error}");
}

/// A task that logs `start` and `end` around a pause, so overlapping runs
/// show up as `start start end end`.
fn logging_task(log: &Path, lock: Option<TaskLock>) -> Task {
    Task {
        command: "sh".to_owned(),
        args: vec![
            "-c".to_owned(),
            format!(
                "echo start >> '{log}'; sleep 0.4; echo end >> '{log}'",
                log = log.display()
            ),
        ],
        hermetic: Hermetic::Options(HermeticOptions {
            passthrough: Vec::new(),
            sandbox: Some(Sandbox::None),
            network: false,
        }),
        lock,
        ..Task::default()
    }
}

fn host_path_environment() -> Environment {
    let mut environment = Environment::new();
    environment.set(
        "PATH".to_string(),
        std::env::var("PATH").unwrap_or_default(),
    );
    environment
}

fn executor_in(workspace: &Path) -> TaskExecutor {
    TaskExecutor::new(ExecutorConfig {
        environment: host_path_environment(),
        capture_output: OutputCapture::Capture,
        project_root: workspace.to_path_buf(),
        cue_module_root: Some(workspace.to_path_buf()),
        ..ExecutorConfig::default()
    })
}

async fn run_both(executor: &TaskExecutor, first: &Task, second: &Task) {
    let (a, b) = tokio::join!(
        executor.execute_task("first", first),
        executor.execute_task("second", second)
    );
    assert!(a.unwrap().success);
    assert!(b.unwrap().success);
}

fn logged(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
async fn tasks_that_share_a_lock_never_run_at_once() {
    let workspace = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    let log = outside.path().join("log");
    let executor = executor_in(workspace.path());
    let lock = Some(lock_named("dev-db"));

    run_both(
        &executor,
        &logging_task(&log, lock.clone()),
        &logging_task(&log, lock),
    )
    .await;

    assert_eq!(logged(&log), ["start", "end", "start", "end"]);
}

#[tokio::test]
async fn without_a_lock_the_same_tasks_overlap() {
    // The control for the test above: it only proves something if the same
    // two tasks do overlap when nothing keeps them apart.
    let workspace = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    let log = outside.path().join("log");
    let executor = executor_in(workspace.path());

    run_both(
        &executor,
        &logging_task(&log, None),
        &logging_task(&log, None),
    )
    .await;

    assert_eq!(logged(&log), ["start", "start", "end", "end"]);
}

fn cached_executor(workspace: &Path, cache_root: &Path) -> TaskExecutor {
    let cache = TaskCacheConfig {
        cas: Arc::new(LocalCas::open(cache_root).unwrap()),
        action_cache: Arc::new(LocalActionCache::open(cache_root).unwrap()),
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
    TaskExecutor::new(ExecutorConfig {
        environment: host_path_environment(),
        capture_output: OutputCapture::Capture,
        project_root: workspace.to_path_buf(),
        cue_module_root: Some(workspace.to_path_buf()),
        cache: Some(cache),
        ..ExecutorConfig::default()
    })
}

fn cacheable_task(counter: &Path, lock: Option<TaskLock>) -> Task {
    Task {
        command: "sh".to_owned(),
        args: vec![
            "-c".to_owned(),
            format!(
                "echo ran >> '{counter}'; sleep 0.4; cat input.txt > out.txt",
                counter = counter.display()
            ),
        ],
        inputs: vec![Input::Path("input.txt".to_owned())],
        outputs: vec!["out.txt".to_owned()],
        cache: Some(TaskCachePolicy {
            mode: TaskCacheMode::ReadWrite,
            max_age: None,
        }),
        lock,
        ..Task::default()
    }
}

#[tokio::test]
async fn the_waiter_looks_the_cache_up_again_and_does_not_repeat_the_work() {
    let workspace = TempDir::new().unwrap();
    let cache_root = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    std::fs::write(workspace.path().join("input.txt"), "v1").unwrap();
    let counter = outside.path().join("counter");
    let executor = cached_executor(workspace.path(), cache_root.path());
    let task = cacheable_task(&counter, Some(lock_named("dev-db")));

    let (a, b) = tokio::join!(
        executor.execute_task("same", &task),
        executor.execute_task("same", &task)
    );
    let (a, b) = (a.unwrap(), b.unwrap());

    assert!(a.success && b.success);
    assert_eq!(logged(&counter), ["ran"], "the work ran twice");
    assert_eq!(
        [a.from_cache, b.from_cache]
            .iter()
            .filter(|hit| **hit)
            .count(),
        1,
        "exactly one of the two runs is served from the cache"
    );
}

#[tokio::test]
async fn without_a_lock_identical_runs_both_do_the_work() {
    // The control for the test above.
    let workspace = TempDir::new().unwrap();
    let cache_root = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    std::fs::write(workspace.path().join("input.txt"), "v1").unwrap();
    let counter = outside.path().join("counter");
    let executor = cached_executor(workspace.path(), cache_root.path());
    let task = cacheable_task(&counter, None);

    let (a, b) = tokio::join!(
        executor.execute_task("same", &task),
        executor.execute_task("same", &task)
    );
    assert!(a.unwrap().success && b.unwrap().success);

    assert_eq!(logged(&counter), ["ran", "ran"]);
}

#[tokio::test]
async fn a_cached_task_never_waits_for_its_lock() {
    let workspace = TempDir::new().unwrap();
    let cache_root = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    std::fs::write(workspace.path().join("input.txt"), "v1").unwrap();
    let counter = outside.path().join("counter");
    let executor = cached_executor(workspace.path(), cache_root.path());
    let task = cacheable_task(&counter, Some(lock_named("dev-db")));

    executor.execute_task("warm", &task).await.unwrap();

    // Someone else holds the lock, and the result is already cached.
    let other = lock_named("dev-db");
    let _holder = acquire(request(&other, "elsewhere", workspace.path()))
        .await
        .unwrap();
    let result = tokio::time::timeout(Duration::from_secs(5), executor.execute_task("warm", &task))
        .await
        .expect("a cache hit waited for the lock")
        .unwrap();

    assert!(result.from_cache);
}
