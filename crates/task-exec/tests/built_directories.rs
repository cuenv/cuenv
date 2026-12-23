//! A directory one task builds is named, not walked, by the task that reads it.
//!
//! An installer's `node_modules` is the output of an install task. The task
//! that runs tests reads it as an input. These tests pin down what that means
//! for an isolated layout, where packages find their dependencies through
//! relative links: the directory keeps its links, it is identified by the
//! digest it was stored under, and a run in which nothing changed never walks
//! it.

#![cfg(unix)]

use async_trait::async_trait;
use cuenv_cas::{LocalActionCache, LocalCas};
use cuenv_core::OutputCapture;
use cuenv_core::environment::Environment;
use cuenv_core::tasks::{Hermetic, HermeticOptions, MappedInput, Sandbox};
use cuenv_task_exec::cache::TaskCacheConfig;
use cuenv_task_exec::executor::{ExecutorConfig, TaskExecutor};
use cuenv_task_exec::{Input, Task, TaskCacheMode, TaskCachePolicy};
use cuenv_vcs::{HashedInput, VcsHasher, WalkHasher, WalkOptions};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

/// A hasher that remembers every pattern it was asked to walk.
struct Recording {
    inner: WalkHasher,
    walked: Mutex<Vec<String>>,
}

impl Recording {
    fn new(workspace: &Path) -> Self {
        Self {
            inner: WalkHasher::new(workspace),
            walked: Mutex::new(Vec::new()),
        }
    }

    fn note(&self, patterns: &[String]) {
        if let Ok(mut walked) = self.walked.lock() {
            walked.extend(patterns.iter().cloned());
        }
    }
}

#[async_trait]
impl VcsHasher for Recording {
    async fn resolve_and_hash(&self, patterns: &[String]) -> cuenv_vcs::Result<Vec<HashedInput>> {
        self.note(patterns);
        self.inner.resolve_and_hash(patterns).await
    }

    async fn resolve_and_hash_with(
        &self,
        patterns: &[String],
        options: WalkOptions,
    ) -> cuenv_vcs::Result<Vec<HashedInput>> {
        self.note(patterns);
        self.inner.resolve_and_hash_with(patterns, options).await
    }

    fn name(&self) -> &'static str {
        "recording"
    }
}

struct Run {
    executor: TaskExecutor,
    hasher: Arc<Recording>,
}

impl Run {
    fn walked(&self) -> Vec<String> {
        self.hasher
            .walked
            .lock()
            .map_or_else(|_| Vec::new(), |walked| walked.clone())
    }
}

/// One invocation of cuenv: a fresh executor over the same workspace and cache.
fn invocation(workspace: &Path, cache_root: &Path) -> cuenv_cas::Result<Run> {
    let hasher = Arc::new(Recording::new(workspace));
    let cache = TaskCacheConfig {
        cas: Arc::new(LocalCas::open(cache_root)?.without_reflinks()),
        action_cache: Arc::new(LocalActionCache::open(cache_root)?),
        vcs_hasher: hasher.clone(),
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
    let executor = TaskExecutor::new(ExecutorConfig {
        capture_output: OutputCapture::Capture,
        project_root: workspace.to_path_buf(),
        cache: Some(cache),
        environment,
        ..Default::default()
    });
    Ok(Run { executor, hasher })
}

fn task(script: &str, inputs: &[&str], outputs: &[&str]) -> Task {
    Task {
        command: "sh".to_string(),
        args: vec!["-c".to_string(), script.to_string()],
        inputs: inputs
            .iter()
            .map(|path| Input::Path((*path).to_string()))
            .collect(),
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

const PRINT_NONCE: &str = "od -An -N16 -tx1 /dev/urandom | tr -d ' \\n'; echo";

/// What an isolated install leaves: packages in a store, wired to each other
/// and to the project with relative links.
const INSTALL: &str = "mkdir -p node_modules/.store/pkg@1/node_modules/pkg \
     node_modules/.store/dep@1/node_modules/dep node_modules/.bin \
 && echo pkg > node_modules/.store/pkg@1/node_modules/pkg/index.js \
 && echo dep > node_modules/.store/dep@1/node_modules/dep/index.js \
 && ln -s ../../dep@1/node_modules/dep node_modules/.store/pkg@1/node_modules/dep \
 && ln -s .store/pkg@1/node_modules/pkg node_modules/pkg \
 && ln -s ../pkg/index.js node_modules/.bin/tool";

fn project() -> std::io::Result<(TempDir, TempDir)> {
    let workspace = TempDir::new()?;
    fs::write(workspace.path().join("package.json"), "{}")?;
    fs::create_dir_all(workspace.path().join("src"))?;
    fs::write(workspace.path().join("src/main.js"), "main")?;
    Ok((workspace, TempDir::new()?))
}

fn install() -> Task {
    task(INSTALL, &["package.json"], &["node_modules"])
}

fn test_task() -> Task {
    task(
        &format!(
            "test -L node_modules/pkg && test -L node_modules/.bin/tool \
             && cat node_modules/pkg/../dep/index.js && cat src/main.js && {PRINT_NONCE}"
        ),
        &["node_modules", "src/main.js"],
        &[],
    )
}

#[tokio::test]
async fn a_task_reads_an_installed_directory_with_its_links_intact() {
    let (workspace, cache_root) = project().unwrap();
    let run = invocation(workspace.path(), cache_root.path()).unwrap();

    let installed = run
        .executor
        .execute_task("install", &install())
        .await
        .unwrap();
    assert!(installed.success, "install: {}", installed.stderr);
    assert!(
        fs::symlink_metadata(workspace.path().join("node_modules/pkg"))
            .unwrap()
            .file_type()
            .is_symlink(),
        "the install's links reach the project as links"
    );

    let tested = run
        .executor
        .execute_task("test", &test_task())
        .await
        .unwrap();
    assert!(tested.success, "test: {}", tested.stderr);
    assert!(tested.stdout.starts_with("dep\nmain"), "{}", tested.stdout);
}

#[tokio::test]
async fn nothing_is_walked_in_a_directory_another_task_built() {
    let (workspace, cache_root) = project().unwrap();

    let first = invocation(workspace.path(), cache_root.path()).unwrap();
    first
        .executor
        .execute_task("install", &install())
        .await
        .unwrap();
    let ran = first
        .executor
        .execute_task("test", &test_task())
        .await
        .unwrap();
    assert!(ran.success, "test: {}", ran.stderr);

    // The next invocation changes nothing: both tasks are served from the cache.
    let second = invocation(workspace.path(), cache_root.path()).unwrap();
    second
        .executor
        .execute_task("install", &install())
        .await
        .unwrap();
    let again = second
        .executor
        .execute_task("test", &test_task())
        .await
        .unwrap();
    assert_eq!(
        again.stdout, ran.stdout,
        "the test task must be a cache hit"
    );

    for run in [&first, &second] {
        let walked = run.walked();
        assert!(
            walked
                .iter()
                .all(|pattern| !pattern.contains("node_modules")),
            "node_modules was walked: {walked:?}"
        );
        assert!(walked.iter().any(|pattern| pattern.contains("src/main.js")));
    }
}

#[tokio::test]
async fn without_the_install_in_the_run_the_directory_is_walked_as_before() {
    let (workspace, cache_root) = project().unwrap();

    let first = invocation(workspace.path(), cache_root.path()).unwrap();
    first
        .executor
        .execute_task("install", &install())
        .await
        .unwrap();

    // Nothing in this invocation built the directory, so nothing names it and
    // the task that reads it walks it, links and all.
    let walking = invocation(workspace.path(), cache_root.path()).unwrap();
    let result = walking
        .executor
        .execute_task("test", &test_task())
        .await
        .unwrap();

    assert!(result.success, "test: {}", result.stderr);
    assert!(result.stdout.starts_with("dep\nmain"), "{}", result.stdout);
    assert!(
        walking
            .walked()
            .iter()
            .any(|pattern| pattern.contains("node_modules")),
        "this run had to walk the directory"
    );
}

#[tokio::test]
async fn a_changed_install_is_a_different_input() {
    let (workspace, cache_root) = project().unwrap();
    let run = invocation(workspace.path(), cache_root.path()).unwrap();
    run.executor
        .execute_task("install", &install())
        .await
        .unwrap();
    let before = run
        .executor
        .execute_task("test", &test_task())
        .await
        .unwrap();

    let changed = task(
        &format!("{INSTALL} && echo more > node_modules/.store/dep@1/node_modules/dep/extra.js"),
        &["package.json"],
        &["node_modules"],
    );
    let next = invocation(workspace.path(), cache_root.path()).unwrap();
    next.executor
        .execute_task("install", &changed)
        .await
        .unwrap();
    let after = next
        .executor
        .execute_task("test", &test_task())
        .await
        .unwrap();
    assert_ne!(
        after.stdout, before.stdout,
        "a different install must not be a cache hit"
    );
}

/// A workspace member's `node_modules` links to a sibling package's source.
const MEMBER_INSTALL: &str = "mkdir -p packages/p/node_modules \
 && ln -s ../../lib packages/p/node_modules/lib";

fn member_project() -> std::io::Result<(TempDir, TempDir)> {
    let (workspace, cache_root) = project()?;
    fs::create_dir_all(workspace.path().join("packages/lib"))?;
    fs::write(workspace.path().join("packages/lib/index.js"), "lib")?;
    Ok((workspace, cache_root))
}

#[tokio::test]
async fn a_link_to_a_sibling_package_works_when_the_package_is_declared() {
    let (workspace, cache_root) = member_project().unwrap();
    let run = invocation(workspace.path(), cache_root.path()).unwrap();
    let install = task(
        MEMBER_INSTALL,
        &["package.json"],
        &["packages/p/node_modules"],
    );
    let installed = run
        .executor
        .execute_task("install", &install)
        .await
        .unwrap();
    assert!(installed.success, "install: {}", installed.stderr);

    let reader = task(
        "cat packages/p/node_modules/lib/index.js",
        &["packages/p/node_modules", "packages/lib"],
        &[],
    );
    let result = run.executor.execute_task("read", &reader).await.unwrap();
    assert!(result.success, "read: {}", result.stderr);
    assert_eq!(result.stdout.trim(), "lib");
}

#[tokio::test]
async fn a_link_to_something_not_declared_is_an_error_not_a_copy() {
    let (workspace, cache_root) = member_project().unwrap();
    let run = invocation(workspace.path(), cache_root.path()).unwrap();
    let install = task(
        MEMBER_INSTALL,
        &["package.json"],
        &["packages/p/node_modules"],
    );
    run.executor
        .execute_task("install", &install)
        .await
        .unwrap();

    let reader = task(
        "cat packages/p/node_modules/lib/index.js",
        &["packages/p/node_modules"],
        &[],
    );
    let error = run
        .executor
        .execute_task("read", &reader)
        .await
        .unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("packages/p/node_modules/lib")
            && message.contains("not one of the task's inputs"),
        "{message}"
    );
}

#[tokio::test]
async fn a_cache_hit_does_not_write_an_installed_directory_that_is_already_there() {
    let (workspace, cache_root) = project().unwrap();
    let first = invocation(workspace.path(), cache_root.path()).unwrap();
    first
        .executor
        .execute_task("install", &install())
        .await
        .unwrap();

    // A restore writes every file again, and a rewritten file is a new file.
    let file = workspace
        .path()
        .join("node_modules/.store/dep@1/node_modules/dep/index.js");
    let before = fs::metadata(&file).unwrap().modified().unwrap();

    let second = invocation(workspace.path(), cache_root.path()).unwrap();
    let again = second
        .executor
        .execute_task("install", &install())
        .await
        .unwrap();
    assert!(again.success, "install: {}", again.stderr);
    assert_eq!(
        fs::metadata(&file).unwrap().modified().unwrap(),
        before,
        "the hit must not rewrite a directory that is in place and unchanged"
    );
}

#[tokio::test]
async fn a_cache_hit_restores_an_installed_directory_that_was_changed_by_hand() {
    let (workspace, cache_root) = project().unwrap();
    let first = invocation(workspace.path(), cache_root.path()).unwrap();
    first
        .executor
        .execute_task("install", &install())
        .await
        .unwrap();

    // Edited in place, and added to. What a downstream task is told the
    // directory holds is what the cache holds, so the workspace must agree.
    let edited = workspace
        .path()
        .join("node_modules/.store/dep@1/node_modules/dep/index.js");
    fs::write(&edited, "edited by hand, and longer").unwrap();
    let stray = workspace.path().join("node_modules/stray");
    fs::write(&stray, "not the cache's").unwrap();

    let second = invocation(workspace.path(), cache_root.path()).unwrap();
    let again = second
        .executor
        .execute_task("install", &install())
        .await
        .unwrap();
    assert!(again.success, "install: {}", again.stderr);
    assert!(again.from_cache, "the install is still a hit");
    assert_eq!(fs::read_to_string(&edited).unwrap(), "dep\n");
    assert!(!stray.exists(), "the directory is what the cache holds");
}

#[tokio::test]
async fn a_cache_hit_restores_an_installed_directory_that_is_gone() {
    let (workspace, cache_root) = project().unwrap();
    let first = invocation(workspace.path(), cache_root.path()).unwrap();
    first
        .executor
        .execute_task("install", &install())
        .await
        .unwrap();
    fs::remove_dir_all(workspace.path().join("node_modules")).unwrap();

    let second = invocation(workspace.path(), cache_root.path()).unwrap();
    let again = second
        .executor
        .execute_task("install", &install())
        .await
        .unwrap();
    assert!(again.success, "install: {}", again.stderr);
    assert!(
        fs::symlink_metadata(workspace.path().join("node_modules/pkg"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::read_to_string(workspace.path().join("node_modules/pkg/../dep/index.js")).unwrap(),
        "dep\n"
    );
}

#[tokio::test]
async fn a_hit_whose_files_are_gone_from_the_store_runs_the_task_instead() {
    let (workspace, cache_root) = project().unwrap();
    let first = invocation(workspace.path(), cache_root.path()).unwrap();
    first
        .executor
        .execute_task("install", &install())
        .await
        .unwrap();

    // The store lost a file the directory holds, and the directory is gone
    // from the workspace too, so it has to be restored from the store.
    let store = LocalCas::open(cache_root.path()).unwrap();
    fs::remove_file(
        store
            .blob_path(&cuenv_cas::Digest::of_bytes(b"dep\n"))
            .unwrap(),
    )
    .unwrap();
    fs::remove_dir_all(workspace.path().join("node_modules")).unwrap();

    let second = invocation(workspace.path(), cache_root.path()).unwrap();
    let again = second
        .executor
        .execute_task("install", &install())
        .await
        .unwrap();
    assert!(again.success, "install: {}", again.stderr);
    assert!(
        workspace
            .path()
            .join("node_modules/.store/dep@1/node_modules/dep/index.js")
            .exists(),
        "the task ran and rebuilt the directory"
    );
}

#[tokio::test]
async fn a_store_that_lost_files_of_a_directory_in_place_gets_them_back() {
    let (workspace, cache_root) = project().unwrap();
    let first = invocation(workspace.path(), cache_root.path()).unwrap();
    first
        .executor
        .execute_task("install", &install())
        .await
        .unwrap();
    first
        .executor
        .execute_task("test", &test_task())
        .await
        .unwrap();

    // The directory is in place and stamped, so the install hit leaves it
    // alone, but the test task must run (its source changed) and stages the
    // directory from the store, which no longer has one of its files.
    let store = LocalCas::open(cache_root.path()).unwrap();
    fs::remove_file(
        store
            .blob_path(&cuenv_cas::Digest::of_bytes(b"dep\n"))
            .unwrap(),
    )
    .unwrap();
    fs::write(workspace.path().join("src/main.js"), "changed").unwrap();

    let second = invocation(workspace.path(), cache_root.path()).unwrap();
    second
        .executor
        .execute_task("install", &install())
        .await
        .unwrap();
    let result = second
        .executor
        .execute_task("test", &test_task())
        .await
        .unwrap();
    assert!(result.success, "test: {}", result.stderr);
    assert!(
        result.stdout.starts_with("dep\nchanged"),
        "{}",
        result.stdout
    );
}

#[tokio::test]
async fn a_directory_edited_since_it_was_built_is_rebuilt_rather_than_trusted() {
    let (workspace, cache_root) = project().unwrap();
    let first = invocation(workspace.path(), cache_root.path()).unwrap();
    first
        .executor
        .execute_task("install", &install())
        .await
        .unwrap();
    first
        .executor
        .execute_task("test", &test_task())
        .await
        .unwrap();

    // The store lost a file and the copy on disk is no longer what was built.
    // The directory is not trusted as it stands and cannot be restored, so the
    // install runs again and a consumer reads what the task builds.
    let store = LocalCas::open(cache_root.path()).unwrap();
    fs::remove_file(
        store
            .blob_path(&cuenv_cas::Digest::of_bytes(b"dep\n"))
            .unwrap(),
    )
    .unwrap();
    let edited = workspace
        .path()
        .join("node_modules/.store/dep@1/node_modules/dep/index.js");
    fs::write(&edited, "edited by hand").unwrap();
    fs::write(workspace.path().join("src/main.js"), "changed").unwrap();

    let second = invocation(workspace.path(), cache_root.path()).unwrap();
    let install = second
        .executor
        .execute_task("install", &install())
        .await
        .unwrap();
    assert!(!install.from_cache, "the edited directory forces a rerun");
    let result = second
        .executor
        .execute_task("test", &test_task())
        .await
        .unwrap();
    assert!(result.success, "test: {}", result.stderr);
    assert!(
        result.stdout.starts_with("dep\nchanged"),
        "{}",
        result.stdout
    );
    assert_eq!(fs::read_to_string(&edited).unwrap(), "dep\n");
}

/// The consumer as `tasks.install.outputFiles` writes it.
fn test_reading_output_files() -> Task {
    let mut task = test_task();
    task.inputs = vec![
        Input::Mapped(MappedInput {
            source: "node_modules".to_string(),
            destination: "node_modules".to_string(),
            producer_task: Some("install".to_string()),
            anchor: None,
        }),
        Input::Path("src/main.js".to_string()),
    ];
    task
}

#[tokio::test]
async fn nothing_is_walked_in_the_output_files_of_the_install_either() {
    let (workspace, cache_root) = project().unwrap();

    let first = invocation(workspace.path(), cache_root.path()).unwrap();
    first
        .executor
        .execute_task("install", &install())
        .await
        .unwrap();
    let ran = first
        .executor
        .execute_task("test", &test_reading_output_files())
        .await
        .unwrap();
    assert!(ran.success, "test: {}", ran.stderr);

    let second = invocation(workspace.path(), cache_root.path()).unwrap();
    second
        .executor
        .execute_task("install", &install())
        .await
        .unwrap();
    let again = second
        .executor
        .execute_task("test", &test_reading_output_files())
        .await
        .unwrap();
    assert_eq!(
        again.stdout, ran.stdout,
        "the test task must be a cache hit"
    );

    for run in [&first, &second] {
        let walked = run.walked();
        assert!(
            walked
                .iter()
                .all(|pattern| !pattern.contains("node_modules")),
            "node_modules was walked: {walked:?}"
        );
    }
}

fn on_path(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|directory| directory.join(program).is_file())
    })
}

/// A workspace for Bun's isolated linker, from folders only so no network is
/// needed: `app` depends on `pkg`, which depends on `leaf`.
fn bun_workspace(workspace: &Path) -> std::io::Result<()> {
    let write = |path: &str, content: &str| -> std::io::Result<()> {
        let path = workspace.join(path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, content)
    };
    write(
        "package.json",
        r#"{"name":"root","private":true,"workspaces":["packages/*"]}"#,
    )?;
    write(
        "vendor/leaf/package.json",
        r#"{"name":"leaf","version":"1.0.0","main":"index.js"}"#,
    )?;
    write("vendor/leaf/index.js", r#"module.exports = "leaf""#)?;
    write(
        "vendor/pkg/package.json",
        r#"{"name":"pkg","version":"1.0.0","main":"index.js","dependencies":{"leaf":"file:../leaf"}}"#,
    )?;
    write(
        "vendor/pkg/index.js",
        r#"module.exports = "pkg+" + require("leaf")"#,
    )?;
    write(
        "packages/app/package.json",
        r#"{"name":"app","version":"1.0.0","dependencies":{"pkg":"file:../../vendor/pkg"}}"#,
    )?;
    write("packages/app/src.js", "console.log(require('pkg'))")
}

#[tokio::test]
async fn a_real_bun_install_is_built_once_and_read_without_walking_it() {
    if !on_path("bun") {
        return;
    }
    let workspace = TempDir::new().unwrap();
    let cache_root = TempDir::new().unwrap();
    bun_workspace(workspace.path()).unwrap();

    let install = task(
        "bun install --linker isolated",
        &["package.json", "vendor/**", "packages/app/package.json"],
        &["node_modules", "packages/*/node_modules"],
    );
    let consumer = {
        let mut run = task(
            "cd packages/app && bun src.js",
            &["packages/app/src.js"],
            &[],
        );
        run.inputs.extend(
            [
                ("node_modules", "node_modules"),
                ("packages/*/node_modules", "packages"),
            ]
            .iter()
            .map(|(source, destination)| {
                Input::Mapped(MappedInput {
                    source: (*source).to_string(),
                    destination: (*destination).to_string(),
                    producer_task: Some("install".to_string()),
                    anchor: None,
                })
            }),
        );
        run
    };

    let first = invocation(workspace.path(), cache_root.path()).unwrap();
    let installed = first
        .executor
        .execute_task("install", &install)
        .await
        .unwrap();
    assert!(installed.success, "install: {}", installed.stderr);
    let ran = first
        .executor
        .execute_task("test", &consumer)
        .await
        .unwrap();
    assert!(ran.success, "consumer: {}{}", ran.stdout, ran.stderr);
    assert_eq!(ran.stdout.trim(), "pkg+leaf");

    // The next invocation changes nothing. Bun does not run again, and
    // nothing of what it installed is read to find that out.
    let second = invocation(workspace.path(), cache_root.path()).unwrap();
    let installed = second
        .executor
        .execute_task("install", &install)
        .await
        .unwrap();
    assert!(installed.from_cache, "the install must be a cache hit");
    let again = second
        .executor
        .execute_task("test", &consumer)
        .await
        .unwrap();
    assert!(again.from_cache, "the consumer must be a cache hit");
    assert_eq!(again.stdout.trim(), "pkg+leaf");
    for run in [&first, &second] {
        let walked = run.walked();
        assert!(
            walked
                .iter()
                .all(|pattern| !pattern.contains("node_modules")),
            "node_modules was walked: {walked:?}"
        );
    }
}

fn reading(script: &str) -> Task {
    let mut task = task(script, &["node_modules", "src/main.js"], &[]);
    task.inputs = vec![
        Input::Mapped(MappedInput {
            source: "node_modules".to_string(),
            destination: "node_modules".to_string(),
            producer_task: Some("install".to_string()),
            anchor: None,
        }),
        Input::Path("src/main.js".to_string()),
    ];
    task
}

#[tokio::test]
async fn a_staged_directory_shares_its_files_with_the_store() {
    let (workspace, cache_root) = project().unwrap();
    let run = invocation(workspace.path(), cache_root.path()).unwrap();
    run.executor
        .execute_task("install", &install())
        .await
        .unwrap();

    // The file has a second name: the blob. A copy would have one.
    let result = run
        .executor
        .execute_task(
            "links",
            &reading("stat -c %h node_modules/.store/dep@1/node_modules/dep/index.js"),
        )
        .await
        .unwrap();
    assert!(result.success, "{}", result.stderr);
    assert!(
        result.stdout.trim().parse::<u64>().unwrap() >= 2,
        "{}",
        result.stdout
    );
}

#[tokio::test]
async fn a_task_that_writes_to_a_staged_file_fails_and_the_store_is_left_sound() {
    let (workspace, cache_root) = project().unwrap();
    let run = invocation(workspace.path(), cache_root.path()).unwrap();
    run.executor
        .execute_task("install", &install())
        .await
        .unwrap();

    // The owner can make the file writable and write to it, which writes the blob.
    let error = run
        .executor
        .execute_task(
            "scribble",
            &reading(
                "f=node_modules/.store/dep@1/node_modules/dep/index.js; \
                 chmod u+w $f && echo changed > $f",
            ),
        )
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("changed while the task ran"),
        "{error}"
    );

    // The next task is staged from a store without that blob, puts it back
    // from the workspace, and reads what the install built.
    let again = run
        .executor
        .execute_task("test", &test_task())
        .await
        .unwrap();
    assert!(again.success, "{}", again.stderr);
    assert!(again.stdout.starts_with("dep\nmain"), "{}", again.stdout);
}

#[tokio::test]
async fn a_task_staged_while_another_has_written_through_gets_the_right_bytes_or_none() {
    let (workspace, cache_root) = project().unwrap();
    let run = invocation(workspace.path(), cache_root.path()).unwrap();
    run.executor
        .execute_task("install", &install())
        .await
        .unwrap();

    let file = "node_modules/.store/dep@1/node_modules/dep/index.js";
    let writing = reading(&format!(
        "chmod u+w {file} && echo changed > {file}; sleep 1"
    ));
    let writer = run.executor.execute_task("writer", &writing);
    // Staged after the write and before the writer's check, from the same blob.
    let reader = async {
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        let reading = reading(&format!("cat {file}"));
        run.executor.execute_task("reader", &reading).await
    };
    let (written, read) = tokio::join!(writer, reader);

    assert!(
        written
            .unwrap_err()
            .to_string()
            .contains("changed while the task ran")
    );
    let read = read.unwrap();
    assert!(read.success, "{}", read.stderr);
    assert_eq!(
        read.stdout.trim(),
        "dep",
        "the reader saw the writer's bytes"
    );
}

#[tokio::test]
async fn a_task_staged_before_another_wrote_through_is_not_recorded() {
    let (workspace, cache_root) = project().unwrap();
    let run = invocation(workspace.path(), cache_root.path()).unwrap();
    run.executor
        .execute_task("install", &install())
        .await
        .unwrap();

    let file = "node_modules/.store/dep@1/node_modules/dep/index.js";
    let writing = reading(&format!(
        "sleep 0.4; chmod u+w {file} && echo changed > {file}"
    ));
    // Both are staged from the same blob before either runs; the reader
    // reads after the write.
    let reader_task = reading(&format!("sleep 1; cat {file}; {PRINT_NONCE}"));
    let (written, read) = tokio::join!(
        run.executor.execute_task("writer", &writing),
        run.executor.execute_task("reader", &reader_task)
    );
    assert!(written.is_err());
    assert!(
        read.unwrap_err()
            .to_string()
            .contains("changed while the task ran"),
        "the reader saw the writer's bytes and must not succeed"
    );

    // Nothing of it was recorded: running it again runs it, on the right bytes.
    let again = run
        .executor
        .execute_task("reader", &reader_task)
        .await
        .unwrap();
    assert!(again.success, "{}", again.stderr);
    assert!(again.stdout.starts_with("dep"), "{}", again.stdout);
}
