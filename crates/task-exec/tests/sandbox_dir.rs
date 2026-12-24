//! End-to-end tests for `hermetic.sandbox: "dir"`.
//!
//! The claim under test is the one that makes a cache entry worth uploading:
//! a task running under directory isolation sees exactly its declared inputs,
//! and only its declared outputs come back. Everything else here — that an
//! undeclared read fails, that an undeclared write is lost — follows from
//! that and is checked because a sandbox nobody verifies is a sandbox nobody
//! should trust.

use cuenv_cas::{LocalActionCache, LocalCas};
use cuenv_core::OutputCapture;
use cuenv_core::environment::Environment;
use cuenv_core::tasks::{Hermetic, HermeticOptions, Sandbox};
use cuenv_task_exec::cache::TaskCacheConfig;
use cuenv_task_exec::executor::{ExecutorConfig, TaskExecutor};
use cuenv_task_exec::{
    Input, Task, TaskCacheMode, TaskCachePolicy, TaskDirectory, TaskDirectoryBase,
};
use cuenv_vcs::WalkHasher;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use tempfile::TempDir;

/// These tests spawn coreutils through `sh`. A hermetic task that declares no
/// `PATH` gets the fixed `Environment::HERMETIC_DEFAULT_PATH`, which need not
/// resolve inside a Nix build sandbox, so declare the host `PATH` explicitly —
/// the same thing the docs tell a project to do.
fn host_path_environment() -> Environment {
    let mut environment = Environment::new();
    environment.set(
        "PATH".to_string(),
        std::env::var("PATH").unwrap_or_default(),
    );
    environment
}

/// A shell fragment that prints 16 random bytes as hex. A cache hit replays
/// the first run's stdout, so a repeated nonce proves no process ran.
const PRINT_NONCE: &str = "od -An -N16 -tx1 /dev/urandom | tr -d ' \\n'; echo";

/// An executor for `workspace` whose result cache lives in `cache_root`.
///
/// Fails when the cache stores cannot be opened there.
fn build_executor(workspace: &Path, cache_root: &Path) -> cuenv_cas::Result<TaskExecutor> {
    let cache = TaskCacheConfig {
        cas: Arc::new(LocalCas::open(cache_root)?),
        action_cache: Arc::new(LocalActionCache::open(cache_root)?),
        vcs_hasher: Arc::new(WalkHasher::new(workspace)),
        vcs_hasher_root: workspace.to_path_buf(),
        action_semantics_version: 1,
        runtime_identity_properties: BTreeMap::new(),
        cache_disabled_reason: None,
        project_runtime: None,
        secret_salt: Some("test-salt".to_string()),
        mode_override: None,
        cache_root: cache_root.to_path_buf(),
        publisher: None,
    };

    Ok(TaskExecutor::new(ExecutorConfig {
        capture_output: OutputCapture::Capture,
        project_root: workspace.to_path_buf(),
        cache: Some(cache),
        environment: host_path_environment(),
        ..Default::default()
    }))
}

/// A task that inherits whatever the default isolation tier is, rather than
/// naming one. This is what the overwhelming majority of real tasks look like.
fn defaulted(script: &str, inputs: &[&str], outputs: &[&str]) -> Task {
    Task {
        hermetic: Hermetic::Enabled(true),
        ..sandboxed(script, inputs, outputs)
    }
}

fn sandboxed(script: &str, inputs: &[&str], outputs: &[&str]) -> Task {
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

#[tokio::test]
async fn a_sandboxed_task_sees_its_declared_inputs() {
    let workspace = TempDir::new().unwrap();
    let cache_root = TempDir::new().unwrap();
    fs::write(workspace.path().join("declared.txt"), "visible").unwrap();

    let executor = build_executor(workspace.path(), cache_root.path()).unwrap();
    let task = sandboxed("cat declared.txt", &["declared.txt"], &[]);

    let result = executor.execute_task("read-declared", &task).await.unwrap();
    assert!(result.success, "stderr: {}", result.stderr);
    assert!(result.stdout.contains("visible"));
}

#[tokio::test]
async fn a_sandboxed_task_cannot_read_an_undeclared_file() {
    // This is the whole point. Without isolation the task succeeds, records
    // an entry keyed on `declared.txt` alone, and that entry is wrong on any
    // machine where `undeclared.txt` differs.
    let workspace = TempDir::new().unwrap();
    let cache_root = TempDir::new().unwrap();
    fs::write(workspace.path().join("declared.txt"), "visible").unwrap();
    fs::write(workspace.path().join("undeclared.txt"), "invisible").unwrap();

    let executor = build_executor(workspace.path(), cache_root.path()).unwrap();
    let task = sandboxed("cat undeclared.txt", &["declared.txt"], &[]);

    let result = executor
        .execute_task("read-undeclared", &task)
        .await
        .unwrap();
    assert!(
        !result.success,
        "an undeclared read must fail, not silently succeed"
    );
}

#[tokio::test]
async fn a_hermetic_task_uses_a_writable_home_without_inheriting_host_identity() {
    let workspace = TempDir::new().unwrap();
    let cache_root = TempDir::new().unwrap();
    let executor = build_executor(workspace.path(), cache_root.path()).unwrap();
    let task = sandboxed(
        r#"test -n "$HOME" && test "$USER" = "builder" && test "$LOGNAME" = "builder" && probe="$HOME/.cuenv-home-write-test-$$" && mkdir "$probe" && rmdir "$probe""#,
        &[],
        &[],
    );

    let result = executor.execute_task("clean-env", &task).await.unwrap();
    assert!(result.success, "stderr: {}", result.stderr);
}

#[tokio::test]
async fn a_declared_output_is_projected_back_into_the_workspace() {
    let workspace = TempDir::new().unwrap();
    let cache_root = TempDir::new().unwrap();
    fs::write(workspace.path().join("src.txt"), "source").unwrap();

    let executor = build_executor(workspace.path(), cache_root.path()).unwrap();
    let task = sandboxed(
        "mkdir -p out && cp src.txt out/built.txt",
        &["src.txt"],
        &["out/built.txt"],
    );

    let result = executor.execute_task("build", &task).await.unwrap();
    assert!(result.success, "stderr: {}", result.stderr);
    assert_eq!(
        fs::read_to_string(workspace.path().join("out/built.txt")).unwrap(),
        "source",
        "a build that produces nothing the user can see is not a build"
    );
}

#[tokio::test]
async fn an_undeclared_write_does_not_reach_the_workspace() {
    let workspace = TempDir::new().unwrap();
    let cache_root = TempDir::new().unwrap();
    fs::write(workspace.path().join("src.txt"), "source").unwrap();

    let executor = build_executor(workspace.path(), cache_root.path()).unwrap();
    let task = sandboxed("echo scratch > scratch.tmp", &["src.txt"], &[]);

    let result = executor.execute_task("scratch", &task).await.unwrap();
    assert!(result.success);
    assert!(
        !workspace.path().join("scratch.tmp").exists(),
        "an undeclared write is lost visibly on the first run, not mysteriously later"
    );
}

#[tokio::test]
async fn the_exec_root_does_not_outlive_the_run() {
    let workspace = TempDir::new().unwrap();
    let cache_root = TempDir::new().unwrap();
    fs::write(workspace.path().join("src.txt"), "source").unwrap();

    let executor = build_executor(workspace.path(), cache_root.path()).unwrap();
    let task = sandboxed("true", &["src.txt"], &[]);
    executor.execute_task("noop", &task).await.unwrap();

    let exec = cache_root.path().join("exec");
    let leftovers = if exec.exists() {
        fs::read_dir(&exec).unwrap().count()
    } else {
        0
    };
    assert_eq!(leftovers, 0, "exec roots must not accumulate");
}

#[tokio::test]
async fn a_failing_sandboxed_task_still_cleans_up() {
    let workspace = TempDir::new().unwrap();
    let cache_root = TempDir::new().unwrap();
    fs::write(workspace.path().join("src.txt"), "source").unwrap();

    let executor = build_executor(workspace.path(), cache_root.path()).unwrap();
    let task = sandboxed("exit 1", &["src.txt"], &[]);
    let result = executor.execute_task("fails", &task).await.unwrap();
    assert!(!result.success);

    let exec = cache_root.path().join("exec");
    let leftovers = if exec.exists() {
        fs::read_dir(&exec).unwrap().count()
    } else {
        0
    };
    assert_eq!(leftovers, 0);
}

#[tokio::test]
async fn a_failing_task_does_not_replace_the_last_good_output() {
    let workspace = TempDir::new().unwrap();
    let cache_root = TempDir::new().unwrap();
    fs::write(workspace.path().join("src.txt"), "source").unwrap();
    fs::create_dir_all(workspace.path().join("dist")).unwrap();
    fs::write(workspace.path().join("dist/app.txt"), "last-good").unwrap();

    let executor = build_executor(workspace.path(), cache_root.path()).unwrap();
    let task = sandboxed(
        "mkdir -p dist; echo partial > dist/app.txt; exit 1",
        &["src.txt"],
        &["dist"],
    );
    let result = executor.execute_task("failed-build", &task).await.unwrap();

    assert!(!result.success);
    assert_eq!(
        fs::read_to_string(workspace.path().join("dist/app.txt")).unwrap(),
        "last-good"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlinked_input_is_staged_as_the_file_it_points_at() {
    // Bazel's model for a symlinked source file: the action sees the target's
    // bytes at the link's path, as a regular file it cannot write through.
    let workspace = TempDir::new().unwrap();
    let cache_root = TempDir::new().unwrap();
    fs::create_dir_all(workspace.path().join("shared")).unwrap();
    fs::write(workspace.path().join("shared/config.txt"), "shared").unwrap();
    std::os::unix::fs::symlink(
        workspace.path().join("shared/config.txt"),
        workspace.path().join("config.txt"),
    )
    .unwrap();

    let executor = build_executor(workspace.path(), cache_root.path()).unwrap();
    let task = sandboxed(
        "test ! -L config.txt && cat config.txt",
        &["config.txt"],
        &[],
    );

    let result = executor.execute_task("symlink-input", &task).await.unwrap();
    assert!(result.success, "stderr: {}", result.stderr);
    assert_eq!(result.stdout.trim(), "shared");
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlinked_output_ancestor_is_rejected() {
    let workspace = TempDir::new().unwrap();
    let cache_root = TempDir::new().unwrap();
    let executor = build_executor(workspace.path(), cache_root.path()).unwrap();
    let task = sandboxed(
        "mkdir real; ln -s real link; echo built > link/app.txt",
        &[],
        &["link/app.txt"],
    );

    let error = executor
        .execute_task("symlink-output", &task)
        .await
        .unwrap_err();

    assert!(error.to_string().contains("symlink"));
    assert!(!workspace.path().join("link").exists());
}

#[tokio::test]
async fn an_explicit_sandbox_can_have_an_empty_input_root() {
    let workspace = TempDir::new().unwrap();
    let cache_root = TempDir::new().unwrap();

    let executor = build_executor(workspace.path(), cache_root.path()).unwrap();
    let task = sandboxed("true", &[], &[]);

    let result = executor.execute_task("no-inputs", &task).await.unwrap();
    assert!(result.success);
}

#[tokio::test]
async fn a_sandboxed_task_still_caches() {
    let workspace = TempDir::new().unwrap();
    let cache_root = TempDir::new().unwrap();
    fs::write(workspace.path().join("src.txt"), "source").unwrap();

    let executor = build_executor(workspace.path(), cache_root.path()).unwrap();
    let task = sandboxed(
        &format!("{PRINT_NONCE}; mkdir -p out && cp src.txt out/built.txt"),
        &["src.txt"],
        &["out/built.txt"],
    );

    let first = executor.execute_task("build", &task).await.unwrap();
    assert!(first.success, "stderr: {}", first.stderr);
    let first_nonce = first.stdout.trim().to_string();
    assert!(!first_nonce.is_empty(), "the process must print a nonce");
    fs::remove_file(workspace.path().join("out/built.txt")).unwrap();

    let second = executor.execute_task("build", &task).await.unwrap();
    assert!(second.success, "stderr: {}", second.stderr);
    assert_eq!(
        second.stdout.trim(),
        first_nonce,
        "a new nonce means the task re-ran instead of hitting the cache"
    );
    assert!(
        workspace.path().join("out/built.txt").exists(),
        "the second run must be served from cache, restoring the output"
    );
}

#[tokio::test]
async fn a_plain_hermetic_task_is_sandboxed_without_asking() {
    // The default is the whole point: `inputs` that are only enforced when
    // someone opts in are not a declaration, they are a comment. Bazel
    // sandboxes local actions by default and this must too.
    let workspace = TempDir::new().unwrap();
    let cache_root = TempDir::new().unwrap();
    fs::write(workspace.path().join("declared.txt"), "declared").unwrap();
    fs::write(workspace.path().join("undeclared.txt"), "undeclared").unwrap();

    let executor = build_executor(workspace.path(), cache_root.path()).unwrap();
    let task = defaulted("cat undeclared.txt", &["declared.txt"], &[]);

    let result = executor.execute_task("peek", &task).await.unwrap();
    assert_ne!(
        result.exit_code,
        Some(0),
        "an undeclared read must fail without the task opting into isolation"
    );
}

#[tokio::test]
async fn the_default_uses_an_empty_input_root_when_no_inputs_are_declared() {
    let workspace = TempDir::new().unwrap();
    let cache_root = TempDir::new().unwrap();
    fs::write(workspace.path().join("ambient.txt"), "ambient").unwrap();

    let executor = build_executor(workspace.path(), cache_root.path()).unwrap();
    let task = defaulted("cat ambient.txt", &[], &[]);

    let result = executor.execute_task("no-inputs", &task).await.unwrap();
    assert_ne!(
        result.exit_code,
        Some(0),
        "an empty declaration must not expose the ambient workspace"
    );
}

#[tokio::test]
async fn sandboxing_is_independent_of_cache_mode() {
    let workspace = TempDir::new().unwrap();
    let cache_root = TempDir::new().unwrap();
    fs::write(workspace.path().join("declared.txt"), "declared").unwrap();
    fs::write(workspace.path().join("undeclared.txt"), "undeclared").unwrap();

    let executor = build_executor(workspace.path(), cache_root.path()).unwrap();
    let mut task = sandboxed("cat undeclared.txt", &["declared.txt"], &[]);
    task.cache = Some(TaskCachePolicy {
        mode: TaskCacheMode::Never,
        max_age: None,
    });

    let result = executor.execute_task("never-cache", &task).await.unwrap();
    assert!(!result.success);
}

#[tokio::test]
async fn nested_task_directory_is_preserved_inside_the_exec_root() {
    let workspace = TempDir::new().unwrap();
    let cache_root = TempDir::new().unwrap();
    fs::create_dir_all(workspace.path().join("sub")).unwrap();
    fs::write(workspace.path().join("sub/input.txt"), "nested").unwrap();

    let executor = build_executor(workspace.path(), cache_root.path()).unwrap();
    let mut task = sandboxed(
        "cat input.txt > output.txt",
        &["sub/input.txt"],
        &["output.txt"],
    );
    task.directory = Some(TaskDirectory {
        from: TaskDirectoryBase::Module,
        path: "sub".to_string(),
    });

    let result = executor.execute_task("nested", &task).await.unwrap();
    assert!(result.success, "stderr: {}", result.stderr);
    assert_eq!(
        fs::read_to_string(workspace.path().join("sub/output.txt")).unwrap(),
        "nested"
    );
}

#[tokio::test]
async fn isolation_can_be_opted_out_of() {
    // The escape hatch for tasks that must touch the live checkout.
    let workspace = TempDir::new().unwrap();
    let cache_root = TempDir::new().unwrap();
    fs::write(workspace.path().join("declared.txt"), "declared").unwrap();
    fs::write(workspace.path().join("undeclared.txt"), "undeclared").unwrap();

    let executor = build_executor(workspace.path(), cache_root.path()).unwrap();
    let task = Task {
        hermetic: Hermetic::Options(HermeticOptions {
            passthrough: Vec::new(),
            sandbox: Some(Sandbox::None),
            network: false,
        }),
        ..sandboxed("cat undeclared.txt", &["declared.txt"], &[])
    };

    let result = executor.execute_task("unsandboxed", &task).await.unwrap();
    assert_eq!(
        result.exit_code,
        Some(0),
        "sandbox: \"none\" must run in the project directory"
    );
}

/// The layout of an isolated Bun or pnpm install: a project links its
/// dependency into a shared store, where the dependency's own dependencies
/// are siblings, and `.bin` links to a script beside the package.
#[cfg(unix)]
fn isolated_install(workspace: &Path) -> std::io::Result<()> {
    let store = workspace.join("node_modules/.bun");
    fs::create_dir_all(store.join("pkg@1/node_modules/pkg"))?;
    fs::create_dir_all(store.join("dep@1/node_modules/dep"))?;
    fs::write(store.join("pkg@1/node_modules/pkg/index.js"), "pkg")?;
    fs::write(store.join("dep@1/node_modules/dep/index.js"), "dep")?;
    std::os::unix::fs::symlink(
        "../../dep@1/node_modules/dep",
        store.join("pkg@1/node_modules/dep"),
    )?;
    fs::create_dir_all(workspace.join("app/node_modules/.bin"))?;
    std::os::unix::fs::symlink(
        "../../node_modules/.bun/pkg@1/node_modules/pkg",
        workspace.join("app/node_modules/pkg"),
    )?;
    std::os::unix::fs::symlink(
        "../pkg/index.js",
        workspace.join("app/node_modules/.bin/tool"),
    )?;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn an_installed_package_keeps_its_layout_when_its_store_is_an_input() {
    let workspace = TempDir::new().unwrap();
    let cache_root = TempDir::new().unwrap();
    isolated_install(workspace.path()).unwrap();

    let executor = build_executor(workspace.path(), cache_root.path()).unwrap();
    // `pkg/..` is the store entry's `node_modules`, where `dep` is a sibling
    // of the real package. A copy at `app/node_modules/pkg` has no `dep`.
    let task = sandboxed(
        "test -L app/node_modules/pkg && test -L app/node_modules/.bin/tool \
         && cat app/node_modules/pkg/../dep/index.js && cat app/node_modules/.bin/tool",
        &["app/node_modules/**", "node_modules/.bun/**"],
        &[],
    );

    let result = executor.execute_task("installed", &task).await.unwrap();
    assert!(result.success, "stderr: {}", result.stderr);
    assert_eq!(result.stdout.trim(), "deppkg");
}

#[cfg(unix)]
#[tokio::test]
async fn a_link_to_something_that_is_not_an_input_is_an_error_not_a_copy() {
    // Nothing declares the store, so there is nothing to link to. A copy of
    // the package would be a layout nobody declared, so the task does not run.
    let workspace = TempDir::new().unwrap();
    let cache_root = TempDir::new().unwrap();
    isolated_install(workspace.path()).unwrap();

    let executor = build_executor(workspace.path(), cache_root.path()).unwrap();
    let task = sandboxed(
        "cat app/node_modules/pkg/index.js",
        &["app/node_modules/**"],
        &[],
    );

    let error = executor.execute_task("copied", &task).await.unwrap_err();
    let message = error.to_string();
    assert!(message.contains("app/node_modules/"), "{message}");
    assert!(
        message.contains("which is not one of the task's inputs"),
        "{message}"
    );
    assert!(message.contains("outputFiles"), "{message}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_task_with_links_among_its_inputs_still_caches() {
    let workspace = TempDir::new().unwrap();
    let cache_root = TempDir::new().unwrap();
    isolated_install(workspace.path()).unwrap();

    let executor = build_executor(workspace.path(), cache_root.path()).unwrap();
    let task = sandboxed(
        &format!("{PRINT_NONCE}; cat app/node_modules/pkg/../dep/index.js"),
        &["app/node_modules/**", "node_modules/.bun/**"],
        &[],
    );

    let first = executor.execute_task("linked", &task).await.unwrap();
    assert!(first.success, "stderr: {}", first.stderr);
    let second = executor.execute_task("linked", &task).await.unwrap();
    assert_eq!(
        second.stdout, first.stdout,
        "the second run must be a cache hit"
    );

    // Pointing the link somewhere else is a different input.
    fs::remove_file(workspace.path().join("app/node_modules/pkg")).unwrap();
    std::os::unix::fs::symlink(
        "../../node_modules/.bun/dep@1/node_modules/dep",
        workspace.path().join("app/node_modules/pkg"),
    )
    .unwrap();
    let third = executor.execute_task("linked", &task).await.unwrap();
    assert_ne!(third.stdout, first.stdout, "a retargeted link must miss");
}

/// Whether `program` is on the host `PATH`.
fn on_path(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|directory| directory.join(program).is_file())
    })
}

/// A workspace installed by Bun's own isolated linker, from folders only, so
/// no network is needed: `app` depends on `pkg`, which depends on `leaf`.
#[cfg(unix)]
fn bun_installed_workspace(workspace: &Path) -> std::io::Result<bool> {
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
    let installed = std::process::Command::new("bun")
        .args(["install", "--linker", "isolated"])
        .current_dir(workspace)
        .output()?;
    Ok(installed.status.success())
}

#[cfg(unix)]
#[tokio::test]
async fn a_real_bun_isolated_install_runs_when_its_store_is_an_input() {
    if !on_path("bun") {
        return;
    }
    let workspace = TempDir::new().unwrap();
    let cache_root = TempDir::new().unwrap();
    assert!(
        bun_installed_workspace(workspace.path()).unwrap(),
        "bun is on PATH but could not install the fixture"
    );
    let executor = build_executor(workspace.path(), cache_root.path()).unwrap();
    let script = "cd packages/app && bun -e 'console.log(require(\"pkg\"))'";

    let with_store = sandboxed(script, &["packages/app/**", "node_modules/.bun/**"], &[]);
    let result = executor
        .execute_task("bun-store", &with_store)
        .await
        .unwrap();
    assert!(result.success, "stderr: {}", result.stderr);
    assert_eq!(result.stdout.trim(), "pkg+leaf");

    // Without the store there is nothing to link to. The task does not run
    // on a copy that cannot find `leaf`; it is told what to declare.
    let without_store = sandboxed(script, &["packages/app/**"], &[]);
    let error = executor
        .execute_task("bun-copy", &without_store)
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("which is not one of the task's inputs"),
        "{error}"
    );
}
