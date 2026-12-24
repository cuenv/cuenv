use super::{
    Arc, Environment, ExecutorConfig, OutputCapture, PackageManager, Path, PathBuf,
    TASK_FAILURE_SNIPPET_LINES, Task, TaskDirectory, TaskDirectoryBase, TaskExecutor, TaskGraph,
    TaskGroup, TaskNode, TaskResult, Tasks,
};
use crate::cache::TaskCacheConfig;
use crate::{RetryConfig, SourceLocation, TaskDependency};
use cuenv_cas::{LocalActionCache, LocalCas};
use cuenv_events::{EventBus, EventCategory, TaskEvent};
use cuenv_manifest::tasks::{Hermetic, HermeticOptions, Sandbox};
use cuenv_vcs::WalkHasher;
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;
use tempfile::TempDir;

fn executor_for(root: &Path) -> TaskExecutor {
    TaskExecutor::new(ExecutorConfig {
        project_root: root.to_path_buf(),
        cue_module_root: Some(root.to_path_buf()),
        ..ExecutorConfig::default()
    })
}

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

fn source(file: &str) -> SourceLocation {
    SourceLocation {
        file: file.to_string(),
        line: 1,
        column: 1,
    }
}

fn scoped_dir(from: TaskDirectoryBase, path: &str) -> TaskDirectory {
    TaskDirectory {
        from,
        path: path.to_string(),
    }
}

fn unisolated_hermeticity() -> Hermetic {
    Hermetic::Options(HermeticOptions {
        passthrough: Vec::new(),
        sandbox: Some(Sandbox::None),
        network: false,
    })
}

#[tokio::test]
async fn test_executor_config_default() {
    let config = ExecutorConfig::default();
    assert!(config.capture_output.should_capture());
    assert_eq!(config.max_parallel, 0);
    assert!(config.environment.is_empty());
}

#[tokio::test]
async fn test_task_result() {
    let result = TaskResult {
        name: "test".to_string(),
        exit_code: Some(0),
        stdout: "output".to_string(),
        stderr: String::new(),
        success: true,
        from_cache: false,
        cache_source: None,
    };
    assert_eq!(result.name, "test");
    assert_eq!(result.exit_code, Some(0));
    assert!(result.success);
    assert_eq!(result.stdout, "output");
}

#[tokio::test]
async fn test_execute_simple_task() {
    let config = ExecutorConfig {
        capture_output: OutputCapture::Capture,
        ..Default::default()
    };
    let executor = TaskExecutor::new(config);
    let task = Task {
        command: "echo".to_string(),
        args: vec!["hello".to_string()],
        description: Some("Hello task".to_string()),
        ..Default::default()
    };
    let result = executor.execute_task("test", &task).await.unwrap();
    assert!(result.success);
    assert_eq!(result.exit_code, Some(0));
    assert!(result.stdout.contains("hello"));
}

#[tokio::test]
async fn test_execute_with_environment() {
    let mut config = ExecutorConfig {
        capture_output: OutputCapture::Capture,
        ..Default::default()
    };
    config
        .environment
        .set("TEST_VAR".to_string(), "test_value".to_string());
    let executor = TaskExecutor::new(config);
    let task = Task {
        command: "printenv".to_string(),
        args: vec!["TEST_VAR".to_string()],
        description: Some("Print env task".to_string()),
        ..Default::default()
    };
    let result = executor.execute_task("test", &task).await.unwrap();
    assert!(result.success);
    assert!(result.stdout.contains("test_value"));
}

#[tokio::test]
async fn hook_session_is_not_inherited_by_exec_or_task_children()
-> Result<(), Box<dyn std::error::Error>> {
    let mut environment = host_path_environment();
    environment.set(
        "CUENV_HOOK_SESSION".to_string(),
        "session-from-caller".to_string(),
    );
    let args = vec![
        "-c".to_string(),
        "test -z \"${CUENV_HOOK_SESSION+x}\"".to_string(),
    ];
    assert_eq!(
        crate::command::execute_command("sh", &args, &environment).await?,
        0
    );

    let executor = TaskExecutor::new(ExecutorConfig {
        capture_output: OutputCapture::Capture,
        environment,
        ..Default::default()
    });
    let task = Task {
        command: "sh".to_string(),
        args,
        hermetic: Hermetic::Enabled(false),
        env: HashMap::from([(
            "CUENV_HOOK_SESSION".to_string(),
            serde_json::json!("session-from-task-config"),
        )]),
        ..Default::default()
    };
    let result = executor.execute_task("session", &task).await?;
    assert!(
        result.success,
        "task observed a hook session: {}",
        result.stderr
    );
    Ok(())
}

#[tokio::test]
async fn test_execute_with_task_secret_environment() {
    let config = ExecutorConfig {
        capture_output: OutputCapture::Capture,
        ..Default::default()
    };
    let executor = TaskExecutor::new(config);
    let task = Task {
        command: "printenv".to_string(),
        args: vec!["GH_TOKEN".to_string()],
        env: HashMap::from([(
            "GH_TOKEN".to_string(),
            serde_json::json!({
                "resolver": "exec",
                "command": "echo",
                "args": ["tap-token"]
            }),
        )]),
        description: Some("Print task secret env task".to_string()),
        ..Default::default()
    };

    let result = executor.execute_task("test", &task).await.unwrap();

    assert!(result.success);
    assert_eq!(result.stdout.trim(), "tap-token");
}

#[tokio::test]
async fn test_task_secret_gh_token_is_available_with_github_token() {
    let mut config = ExecutorConfig {
        capture_output: OutputCapture::Capture,
        ..Default::default()
    };
    config
        .environment
        .set("GITHUB_TOKEN".to_string(), "repo-token".to_string());
    let executor = TaskExecutor::new(config);
    let task = Task {
        command: "sh".to_string(),
        args: vec![
            "-c".to_string(),
            r#"test "$GH_TOKEN" = "tap-token" && test "$GITHUB_TOKEN" = "repo-token" && echo ok"#
                .to_string(),
        ],
        env: HashMap::from([(
            "GH_TOKEN".to_string(),
            serde_json::json!({
                "resolver": "exec",
                "command": "echo",
                "args": ["tap-token"]
            }),
        )]),
        description: Some("Verify GitHub CLI token precedence env".to_string()),
        ..Default::default()
    };

    let result = executor.execute_task("test", &task).await.unwrap();

    assert!(result.success);
    assert_eq!(result.stdout.trim(), "ok");
}

/// Gives the task named `selected` its own environment.
#[derive(Debug)]
struct OneTaskEnvironment {
    selected: &'static str,
    environment: Environment,
}

impl super::TaskEnvironments for OneTaskEnvironment {
    fn environment_for<'a>(
        &'a self,
        name: &'a str,
        _task: &'a Task,
    ) -> super::TaskEnvironmentFuture<'a> {
        Box::pin(async move { Ok((name == self.selected).then(|| self.environment.clone())) })
    }
}

#[tokio::test]
async fn a_task_runs_with_its_own_environment_when_one_is_supplied() {
    let mut shared = host_path_environment();
    shared.set("GREETING".to_string(), "shared".to_string());
    let mut selected = host_path_environment();
    selected.set("GREETING".to_string(), "selected".to_string());
    let executor = TaskExecutor::new(ExecutorConfig {
        capture_output: OutputCapture::Capture,
        environment: shared,
        task_environments: Some(Arc::new(OneTaskEnvironment {
            selected: "deploy",
            environment: selected,
        })),
        ..Default::default()
    });
    let task = Task {
        command: "sh".to_string(),
        args: vec!["-c".to_string(), "echo $GREETING".to_string()],
        ..Default::default()
    };

    let build = executor.execute_task("build", &task).await.unwrap();
    assert_eq!(build.stdout.trim(), "shared");
    let deploy = executor.execute_task("deploy", &task).await.unwrap();
    assert_eq!(deploy.stdout.trim(), "selected");
}

#[tokio::test]
async fn test_execute_failing_task() {
    let config = ExecutorConfig {
        capture_output: OutputCapture::Capture,
        ..Default::default()
    };
    let executor = TaskExecutor::new(config);
    let task = Task {
        command: "false".to_string(),
        description: Some("Failing task".to_string()),
        ..Default::default()
    };
    let result = executor.execute_task("test", &task).await.unwrap();
    assert!(!result.success);
    assert_eq!(result.exit_code, Some(1));
}

#[tokio::test]
async fn test_execute_task_timeout() {
    let config = ExecutorConfig {
        environment: host_path_environment(),
        capture_output: OutputCapture::Capture,
        ..Default::default()
    };
    let executor = TaskExecutor::new(config);
    let task = Task {
        command: "sh".to_string(),
        args: vec!["-c".to_string(), "sleep 1".to_string()],
        timeout: Some("50ms".to_string()),
        ..Default::default()
    };

    let result = executor.execute_task("timeout", &task).await.unwrap();

    assert!(!result.success);
    assert_eq!(result.exit_code, None);
    assert!(result.stderr.contains("timed out"));
}

#[tokio::test]
async fn test_execute_task_retries_until_success() {
    let tmp = TempDir::new().unwrap();
    let marker = tmp.path().join("attempts");
    let config = ExecutorConfig {
        environment: host_path_environment(),
        capture_output: OutputCapture::Capture,
        project_root: tmp.path().to_path_buf(),
        ..Default::default()
    };
    let executor = TaskExecutor::new(config);
    let task = Task {
        command: "sh".to_string(),
        args: vec![
            "-c".to_string(),
            "count=$(cat attempts 2>/dev/null || echo 0); count=$((count + 1)); echo $count > attempts; test $count -ge 2"
                .to_string(),
        ],
        retry: Some(RetryConfig {
            attempts: 2,
            delay: Some("1ms".to_string()),
        }),
        hermetic: unisolated_hermeticity(),
        ..Default::default()
    };

    let result = executor.execute_task("retry", &task).await.unwrap();

    assert!(result.success);
    assert_eq!(std::fs::read_to_string(marker).unwrap().trim(), "2");
}

#[tokio::test]
async fn sandboxed_retries_start_from_fresh_inputs() {
    let tmp = TempDir::new().unwrap();
    let counter = tmp.path().join("attempts.log");
    let executor = executor_for(tmp.path());
    let script = format!(
        "if [ -e retry-marker ]; then exit 0; fi; \
         touch retry-marker; echo attempt >> '{}'; exit 1",
        counter.display()
    );
    let task = Task {
        command: "sh".to_string(),
        args: vec!["-c".to_string(), script],
        retry: Some(RetryConfig {
            attempts: 2,
            delay: None,
        }),
        ..Default::default()
    };

    let result = executor
        .execute_task("isolated-retry", &task)
        .await
        .unwrap();

    assert!(
        !result.success,
        "failed-attempt state must not make a retry pass"
    );
    assert_eq!(std::fs::read_to_string(counter).unwrap().lines().count(), 3);
}

/// A task whose input set cannot be resolved: it declares a file that does
/// not exist, so no exec root can be built for it.
fn task_with_missing_input(hermetic: Hermetic) -> Task {
    Task {
        command: "sh".to_string(),
        args: vec!["-c".to_string(), "echo ran > marker".to_string()],
        inputs: vec![cuenv_manifest::tasks::Input::Path(
            "does-not-exist.txt".to_string(),
        )],
        hermetic,
        ..Default::default()
    }
}

#[tokio::test]
async fn unresolvable_inputs_fail_rather_than_run_against_the_checkout() {
    // Documented in ADR-0008: isolation fails closed whether the sandbox was
    // requested or inherited.
    let requested = Hermetic::Options(HermeticOptions {
        passthrough: Vec::new(),
        sandbox: Some(Sandbox::Dir),
        network: false,
    });
    for hermetic in [Hermetic::default(), requested] {
        let tmp = TempDir::new().unwrap();
        let error = executor_for(tmp.path())
            .execute_task("missing-input", &task_with_missing_input(hermetic))
            .await
            .unwrap_err();

        assert!(error.to_string().contains("requires hermetic.sandbox"));
        assert!(!tmp.path().join("marker").exists());
    }
}

#[tokio::test]
async fn a_task_outside_its_project_sees_inputs_where_the_checkout_has_them() {
    // `dir: {from: "module"}` puts the task in `lib/tasks` while its inputs
    // are declared relative to `apps/web`. The exec root must mirror the
    // workspace so the relative path between the two is the real one.
    let tmp = TempDir::new().unwrap();
    let module_root = tmp.path().canonicalize().unwrap();
    let project_root = module_root.join("apps/web");
    fs_write(&project_root.join("src/input.txt"), "declared");
    std::fs::create_dir_all(module_root.join("lib/tasks")).unwrap();

    let executor = TaskExecutor::new(ExecutorConfig {
        project_root: project_root.clone(),
        cue_module_root: Some(module_root.clone()),
        environment: host_path_environment(),
        ..ExecutorConfig::default()
    });
    let task = Task {
        command: "sh".to_string(),
        args: vec![
            "-c".to_string(),
            "cat ../../apps/web/src/input.txt".to_string(),
        ],
        inputs: vec![cuenv_manifest::tasks::Input::Path(
            "src/input.txt".to_string(),
        )],
        directory: Some(scoped_dir(TaskDirectoryBase::Module, "lib/tasks")),
        ..Default::default()
    };

    let result = executor.execute_task("module-dir", &task).await.unwrap();

    assert!(result.success, "{}", result.stderr);
    assert_eq!(result.stdout.trim(), "declared");
}

fn fs_write(path: &Path, contents: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, contents).unwrap();
}

#[tokio::test]
async fn test_timeout_is_not_retried() {
    // A timeout is a hard policy violation, not a transient failure: even with
    // retries configured, a timed-out attempt must end the task immediately
    // rather than re-incur the full timeout on every attempt.
    let tmp = TempDir::new().unwrap();
    let config = ExecutorConfig {
        environment: host_path_environment(),
        capture_output: OutputCapture::Capture,
        project_root: tmp.path().to_path_buf(),
        ..Default::default()
    };
    let executor = TaskExecutor::new(config);
    let task = Task {
        command: "sh".to_string(),
        args: vec!["-c".to_string(), "echo x >> attempts; sleep 5".to_string()],
        timeout: Some("100ms".to_string()),
        retry: Some(RetryConfig {
            attempts: 3,
            delay: None,
        }),
        hermetic: unisolated_hermeticity(),
        ..Default::default()
    };

    let result = executor.execute_task("noretry", &task).await.unwrap();

    assert!(!result.success);
    assert_eq!(result.exit_code, None);
    let attempts = std::fs::read_to_string(tmp.path().join("attempts")).unwrap();
    assert_eq!(
        attempts.lines().count(),
        1,
        "a timed-out attempt must not be retried"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn test_timeout_kills_process_tree() {
    // The task spawns a grandchild (`sleep 30 &`) sharing its process group,
    // then blocks. On timeout the whole group is signalled, so the grandchild
    // must be reaped too — proving timeout enforcement isn't limited to the
    // direct child (the orphaned-process failure mode).
    let tmp = TempDir::new().unwrap();
    let config = ExecutorConfig {
        environment: host_path_environment(),
        capture_output: OutputCapture::Capture,
        project_root: tmp.path().to_path_buf(),
        ..Default::default()
    };
    let executor = TaskExecutor::new(config);
    let task = Task {
        command: "sh".to_string(),
        args: vec![
            "-c".to_string(),
            "sleep 30 & echo $! > grandchild.pid; sleep 30".to_string(),
        ],
        timeout: Some("150ms".to_string()),
        hermetic: unisolated_hermeticity(),
        ..Default::default()
    };

    let result = executor.execute_task("tree", &task).await.unwrap();
    assert!(!result.success);
    assert_eq!(result.exit_code, None);

    let pid: i32 = std::fs::read_to_string(tmp.path().join("grandchild.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();

    let mut alive = true;
    for _ in 0..40 {
        if !process_is_running(pid) {
            alive = false;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        !alive,
        "grandchild {pid} should be killed when the task times out"
    );
}

/// Whether `pid` names a process that is still running.
///
/// `kill(pid, 0)` alone is not enough. Killing the grandchild orphans it, and
/// an orphan stays in the process table as a zombie until something reaps it.
/// Reaping is the init process's job, not cuenv's — and a container whose PID
/// 1 is a plain application rather than a reaping init never does it. Probing
/// with `kill` alone therefore asserts "was reaped" when the test means "was
/// killed", and hangs the assertion forever on such a host.
///
/// On Linux the process state in `/proc` settles the question directly. On
/// other unices there is no equivalent cheap probe, but their init processes
/// do reap orphans, so `kill(pid, 0)` is accurate there.
#[cfg(unix)]
fn process_is_running(pid: i32) -> bool {
    // SAFETY: kill takes integer arguments and touches no Rust memory;
    // signal 0 probes the PID without sending a signal.
    #[expect(unsafe_code, reason = "probing process liveness via kill(pid, 0)")]
    let exists = unsafe { libc::kill(pid, 0) } == 0;
    if !exists {
        return false;
    }
    #[cfg(target_os = "linux")]
    if let Some(state) = process_state(pid) {
        // 'Z' is a terminated process awaiting reaping: dead for our purposes.
        return state != 'Z';
    }
    true
}

/// Read a process's state character from `/proc/<pid>/stat`.
///
/// The second field is the executable name in parentheses and may itself
/// contain spaces and parentheses, so the state is found after the *last*
/// `)` rather than by splitting on whitespace from the start.
#[cfg(all(unix, target_os = "linux"))]
fn process_state(pid: i32) -> Option<char> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_comm = stat.rsplit_once(')')?.1;
    after_comm.split_whitespace().next()?.chars().next()
}

#[tokio::test]
async fn test_execute_script_task() {
    let config = ExecutorConfig {
        capture_output: OutputCapture::Capture,
        ..Default::default()
    };
    let executor = TaskExecutor::new(config);
    let task = Task {
        script: Some("echo hello from script".to_string()),
        ..Default::default()
    };

    let result = executor.execute_task("script", &task).await.unwrap();

    assert!(result.success);
    assert_eq!(result.exit_code, Some(0));
    assert!(result.stdout.contains("hello from script"));
}

#[tokio::test]
async fn test_execute_script_task_with_shell_options() {
    let config = ExecutorConfig {
        capture_output: OutputCapture::Capture,
        ..Default::default()
    };
    let executor = TaskExecutor::new(config);
    let task = Task {
        script: Some("false\necho should-not-run".to_string()),
        script_shell: Some(super::super::ScriptShell::Bash),
        shell_options: Some(super::super::ShellOptions::default()),
        ..Default::default()
    };

    let result = executor
        .execute_task("script.failfast", &task)
        .await
        .unwrap();

    assert!(!result.success);
    assert_eq!(result.exit_code, Some(1));
    assert!(!result.stdout.contains("should-not-run"));
}

#[tokio::test]
async fn test_execute_script_task_rejects_pipefail_for_sh() {
    let config = ExecutorConfig {
        capture_output: OutputCapture::Capture,
        ..Default::default()
    };
    let executor = TaskExecutor::new(config);
    let task = Task {
        script: Some("echo hello".to_string()),
        script_shell: Some(super::super::ScriptShell::Sh),
        shell_options: Some(super::super::ShellOptions::default()),
        ..Default::default()
    };

    let err = executor.execute_task("script.sh", &task).await.unwrap_err();

    assert!(
        err.to_string()
            .contains("shellOptions.pipefail with unsupported script shell 'sh'"),
        "unexpected error: {err}"
    );
}

#[tokio::test]
async fn test_execute_script_task_rejects_unsupported_shell_options() {
    let config = ExecutorConfig {
        capture_output: OutputCapture::Capture,
        ..Default::default()
    };
    let executor = TaskExecutor::new(config);
    let task = Task {
        script: Some("console.log('hello')".to_string()),
        script_shell: Some(super::super::ScriptShell::Node),
        shell_options: Some(super::super::ShellOptions::default()),
        ..Default::default()
    };

    let err = executor
        .execute_task("script.node", &task)
        .await
        .unwrap_err();

    assert!(
        err.to_string().contains("unsupported script shell 'node'"),
        "unexpected error: {err}"
    );
}

#[tokio::test]
async fn test_execute_sequential_group() {
    let config = ExecutorConfig {
        capture_output: OutputCapture::Capture,
        ..Default::default()
    };
    let executor = TaskExecutor::new(config);
    let task1 = Task {
        command: "echo".to_string(),
        args: vec!["first".to_string()],
        description: Some("First task".to_string()),
        ..Default::default()
    };
    let task2 = Task {
        command: "echo".to_string(),
        args: vec!["second".to_string()],
        description: Some("Second task".to_string()),
        ..Default::default()
    };
    let sequence = vec![
        TaskNode::Task(Box::new(task1)),
        TaskNode::Task(Box::new(task2)),
    ];
    let all_tasks = Tasks::new();
    let node = TaskNode::Sequence(sequence);
    let results = executor
        .execute_node("seq", &node, &all_tasks)
        .await
        .unwrap();
    assert_eq!(results.len(), 2);
    assert!(results[0].stdout.contains("first"));
    assert!(results[1].stdout.contains("second"));
}

#[tokio::test]
async fn test_command_injection_prevention() {
    let config = ExecutorConfig {
        capture_output: OutputCapture::Capture,
        ..Default::default()
    };
    let executor = TaskExecutor::new(config);
    let malicious_task = Task {
        command: "echo".to_string(),
        args: vec!["hello".to_string(), "; rm -rf /".to_string()],
        description: Some("Malicious task test".to_string()),
        ..Default::default()
    };
    let result = executor
        .execute_task("malicious", &malicious_task)
        .await
        .unwrap();
    assert!(result.success);
    assert!(result.stdout.contains("hello ; rm -rf /"));
}

#[tokio::test]
async fn test_special_characters_in_args() {
    let config = ExecutorConfig {
        capture_output: OutputCapture::Capture,
        ..Default::default()
    };
    let executor = TaskExecutor::new(config);
    let special_chars = vec![
        "$USER",
        "$(whoami)",
        "`whoami`",
        "&& echo hacked",
        "|| echo failed",
        "> /tmp/hack",
        "| cat",
    ];
    for special_arg in special_chars {
        let task = Task {
            command: "echo".to_string(),
            args: vec!["safe".to_string(), special_arg.to_string()],
            description: Some("Special character test".to_string()),
            ..Default::default()
        };
        let result = executor.execute_task("special", &task).await.unwrap();
        assert!(result.success);
        assert!(result.stdout.contains("safe"));
        assert!(result.stdout.contains(special_arg));
    }
}

#[tokio::test]
async fn test_environment_variable_safety() {
    let mut config = ExecutorConfig {
        capture_output: OutputCapture::Capture,
        ..Default::default()
    };
    config
        .environment
        .set("DANGEROUS_VAR".to_string(), "; rm -rf /".to_string());
    let executor = TaskExecutor::new(config);
    let task = Task {
        command: "printenv".to_string(),
        args: vec!["DANGEROUS_VAR".to_string()],
        description: Some("Environment variable safety test".to_string()),
        ..Default::default()
    };
    let result = executor.execute_task("env_test", &task).await.unwrap();
    assert!(result.success);
    assert!(result.stdout.contains("; rm -rf /"));
}

#[tokio::test]
async fn test_execute_graph_parallel_groups() {
    // two independent tasks -> can run in same parallel group
    let config = ExecutorConfig {
        capture_output: OutputCapture::Capture,
        max_parallel: 2,
        ..Default::default()
    };
    let executor = TaskExecutor::new(config);
    let mut graph = TaskGraph::new();

    let t1 = Task {
        command: "echo".into(),
        args: vec!["A".into()],
        ..Default::default()
    };
    let t2 = Task {
        command: "echo".into(),
        args: vec!["B".into()],
        ..Default::default()
    };

    graph.add_task("t1", t1).unwrap();
    graph.add_task("t2", t2).unwrap();
    let results = executor.execute_graph(&graph).await.unwrap();
    assert_eq!(results.len(), 2);
    let joined = results.iter().map(|r| r.stdout.clone()).collect::<String>();
    assert!(joined.contains('A') && joined.contains('B'));
}

#[tokio::test]
async fn test_execute_group_respects_max_concurrency() {
    let tmp = TempDir::new().unwrap();
    let config = ExecutorConfig {
        environment: host_path_environment(),
        capture_output: OutputCapture::Capture,
        project_root: tmp.path().to_path_buf(),
        ..Default::default()
    };
    let executor = TaskExecutor::new(config);
    let script = "if [ -f running ]; then echo overlap > violation; fi; touch running; sleep 0.1; rm running";
    let group = TaskGroup {
        type_: "group".to_string(),
        depends_on: Vec::new(),
        max_concurrency: Some(1),
        description: None,
        children: HashMap::from([
            (
                "a".to_string(),
                TaskNode::Task(Box::new(Task {
                    command: "sh".to_string(),
                    args: vec!["-c".to_string(), script.to_string()],
                    ..Default::default()
                })),
            ),
            (
                "b".to_string(),
                TaskNode::Task(Box::new(Task {
                    command: "sh".to_string(),
                    args: vec!["-c".to_string(), script.to_string()],
                    ..Default::default()
                })),
            ),
        ]),
    };

    let results = executor
        .execute_node("limited", &TaskNode::Group(group), &Tasks::new())
        .await
        .unwrap();

    assert_eq!(results.len(), 2);
    assert!(!tmp.path().join("violation").exists());
}

fn shell_task(script: &str, depends_on: &[&str]) -> TaskNode {
    TaskNode::Task(Box::new(Task {
        command: "sh".to_string(),
        args: vec!["-c".to_string(), script.to_string()],
        depends_on: depends_on
            .iter()
            .map(|name| TaskDependency::from_name(*name))
            .collect(),
        // The children share the project directory, so a file one writes is
        // there for the next.
        hermetic: Hermetic::Enabled(false),
        ..Default::default()
    }))
}

fn group_of(children: Vec<(&str, TaskNode)>) -> TaskNode {
    TaskNode::Group(TaskGroup {
        type_: "group".to_string(),
        depends_on: Vec::new(),
        max_concurrency: None,
        description: None,
        children: children
            .into_iter()
            .map(|(name, node)| (name.to_string(), node))
            .collect(),
    })
}

fn group_executor(root: &Path) -> TaskExecutor {
    group_executor_with(root, ExecutorConfig::default())
}

fn group_executor_continuing(root: &Path) -> TaskExecutor {
    group_executor_with(
        root,
        ExecutorConfig {
            continue_on_error: true,
            ..ExecutorConfig::default()
        },
    )
}

fn group_executor_with(root: &Path, base: ExecutorConfig) -> TaskExecutor {
    TaskExecutor::new(ExecutorConfig {
        environment: host_path_environment(),
        capture_output: OutputCapture::Capture,
        project_root: root.to_path_buf(),
        ..base
    })
}

#[tokio::test]
async fn a_group_child_waits_for_the_sibling_it_depends_on() {
    let tmp = TempDir::new().unwrap();
    let group = group_of(vec![
        ("slow", shell_task("sleep 0.3; echo built > marker", &[])),
        ("after", shell_task("cat marker", &["g.slow"])),
    ]);

    let results = group_executor(tmp.path())
        .execute_node("g", &group, &Tasks::new())
        .await
        .expect("`after` runs once `slow` has written the marker");

    assert_eq!(results.len(), 2);
    let after = results.iter().find(|r| r.name == "g.after").unwrap();
    assert_eq!(after.stdout.trim(), "built");
}

#[tokio::test]
async fn a_group_child_that_depends_on_a_sibling_inside_a_sibling_group_waits_too() {
    let tmp = TempDir::new().unwrap();
    let group = group_of(vec![
        (
            "build",
            group_of(vec![(
                "slow",
                shell_task("sleep 0.3; echo built > marker", &[]),
            )]),
        ),
        ("after", shell_task("cat marker", &["g.build.slow"])),
    ]);

    group_executor(tmp.path())
        .execute_node("g", &group, &Tasks::new())
        .await
        .expect("`after` waits for a task inside the sibling group");
}

#[tokio::test]
async fn a_group_child_is_skipped_when_the_sibling_it_depends_on_failed() {
    let tmp = TempDir::new().unwrap();
    let group = group_of(vec![
        ("broken", shell_task("exit 3", &[])),
        ("after", shell_task("touch ran", &["g.broken"])),
        ("independent", shell_task("echo fine", &[])),
    ]);

    let results = group_executor_continuing(tmp.path())
        .execute_node("g", &group, &Tasks::new())
        .await
        .expect("continue-on-error returns the results");

    assert!(!tmp.path().join("ran").exists(), "a dependent never runs");
    let names: Vec<&str> = results.iter().map(|r| r.name.as_str()).collect();
    assert!(names.contains(&"g.broken") && names.contains(&"g.independent"));
    assert!(!names.contains(&"g.after"));
    assert!(results.iter().any(|r| !r.success && r.name == "g.broken"));
}

#[tokio::test]
async fn a_group_whose_children_depend_on_each_other_in_a_cycle_is_an_error() {
    let tmp = TempDir::new().unwrap();
    let group = group_of(vec![
        ("a", shell_task("true", &["g.b"])),
        ("b", shell_task("true", &["g.a"])),
    ]);

    let error = group_executor(tmp.path())
        .execute_node("g", &group, &Tasks::new())
        .await
        .expect_err("a cycle can never start");

    assert!(error.to_string().contains("cycle"), "{error}");
}

#[tokio::test]
async fn execute_graph_continue_on_error_skips_dependents() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    let config = ExecutorConfig {
        capture_output: OutputCapture::Capture,
        max_parallel: 2,
        continue_on_error: true,
        project_root: root.to_path_buf(),
        ..Default::default()
    };
    let executor = TaskExecutor::new(config);

    // DAG: fail -> dependent ; independent runs regardless.
    let mut tasks = Tasks::new();
    tasks.tasks.insert(
        "fail".into(),
        TaskNode::Task(Box::new(Task {
            command: "sh".into(),
            args: vec!["-c".into(), "exit 7".into()],
            ..Default::default()
        })),
    );
    tasks.tasks.insert(
        "dependent".into(),
        TaskNode::Task(Box::new(Task {
            command: "sh".into(),
            args: vec!["-c".into(), "echo dependent ran".into()],
            depends_on: vec![TaskDependency::from_name("fail")],
            ..Default::default()
        })),
    );
    tasks.tasks.insert(
        "independent".into(),
        TaskNode::Task(Box::new(Task {
            command: "sh".into(),
            args: vec!["-c".into(), "echo independent ran".into()],
            ..Default::default()
        })),
    );

    let mut graph = TaskGraph::new();
    graph.build_for_task("dependent", &tasks).unwrap();
    graph.build_for_task("independent", &tasks).unwrap();

    // First failure is reported via Err, but the independent sibling
    // and the failing task's result both make it into the results map
    // before we surface the failure.
    let outcome = executor.execute_graph(&graph).await;
    assert!(outcome.is_err(), "fail task should surface as error");

    // The "independent" task must have completed successfully even
    // though "fail" failed — that's the whole point of the flag.
    // (We can't easily assert on the results vec since the executor
    // returns Err; this is exercised in the integration suite.)
}

#[tokio::test]
async fn execute_graph_task_continue_on_error_skips_dependents() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let bus = EventBus::new();
    let sender = bus.sender().expect("sender available");
    let _ = cuenv_events::set_global_sender(sender);
    let mut rx = bus.subscribe();

    let config = ExecutorConfig {
        capture_output: OutputCapture::Capture,
        max_parallel: 1,
        project_root: root.to_path_buf(),
        ..Default::default()
    };
    let executor = TaskExecutor::new(config);
    let mut tasks = Tasks::new();
    tasks.tasks.insert(
        "fail".into(),
        TaskNode::Task(Box::new(Task {
            command: "sh".into(),
            args: vec!["-c".into(), "exit 7".into()],
            continue_on_error: true,
            ..Default::default()
        })),
    );
    tasks.tasks.insert(
        "dependent".into(),
        TaskNode::Task(Box::new(Task {
            command: "sh".into(),
            args: vec!["-c".into(), "echo dependent ran".into()],
            depends_on: vec![TaskDependency::from_name("fail")],
            ..Default::default()
        })),
    );

    let mut graph = TaskGraph::new();
    graph.build_for_task("dependent", &tasks).unwrap();
    let outcome = executor.execute_graph(&graph).await;
    assert!(outcome.is_err(), "fail task should surface as error");

    let mut saw_skip = false;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(50), rx.recv()).await {
            Ok(Some(event)) => {
                if let EventCategory::Task(TaskEvent::Skipped { name, .. }) = event.category
                    && name == "dependent"
                {
                    saw_skip = true;
                    break;
                }
            }
            Ok(None) => break,
            // No event within this poll; keep waiting until the deadline.
            Err(_) => {}
        }
    }

    cuenv_events::clear_global_sender();
    assert!(saw_skip, "dependent task should be skipped");
}

#[tokio::test]
async fn test_execute_graph_respects_dependency_levels() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    let config = ExecutorConfig {
        environment: host_path_environment(),
        capture_output: OutputCapture::Capture,
        max_parallel: 2,
        project_root: root.to_path_buf(),
        ..Default::default()
    };
    let executor = TaskExecutor::new(config);

    let mut tasks = Tasks::new();
    tasks.tasks.insert(
        "dep".into(),
        TaskNode::Task(Box::new(Task {
            command: "sh".into(),
            args: vec!["-c".into(), "sleep 0.2 && echo ok > marker.txt".into()],
            hermetic: unisolated_hermeticity(),
            ..Default::default()
        })),
    );
    tasks.tasks.insert(
        "consumer".into(),
        TaskNode::Task(Box::new(Task {
            command: "sh".into(),
            args: vec!["-c".into(), "cat marker.txt".into()],
            depends_on: vec![TaskDependency::from_name("dep")],
            hermetic: unisolated_hermeticity(),
            ..Default::default()
        })),
    );

    let mut graph = TaskGraph::new();
    graph.build_for_task("consumer", &tasks).unwrap();

    let results = executor.execute_graph(&graph).await.unwrap();
    assert_eq!(results.len(), 2);

    let consumer = results.iter().find(|r| r.name == "consumer").unwrap();
    assert!(consumer.success);
    assert!(consumer.stdout.contains("ok"));
}

#[tokio::test]
async fn test_cache_hit_replays_task_output_events() {
    let workspace = TempDir::new().unwrap();
    let cache_root = TempDir::new().unwrap();
    std::fs::write(workspace.path().join("input.txt"), "v1").unwrap();

    let cache = TaskCacheConfig {
        cas: Arc::new(LocalCas::open(cache_root.path()).unwrap()),
        action_cache: Arc::new(LocalActionCache::open(cache_root.path()).unwrap()),
        vcs_hasher: Arc::new(WalkHasher::new(workspace.path())),
        vcs_hasher_root: workspace.path().to_path_buf(),
        action_semantics_version: 1,
        runtime_identity_properties: BTreeMap::new(),
        cache_disabled_reason: None,
        project_runtime: None,
        secret_salt: Some("test-salt".to_string()),
        mode_override: None,
        cache_root: cache_root.path().to_path_buf(),
        publisher: None,
    };
    let executor = TaskExecutor::new(ExecutorConfig {
        environment: host_path_environment(),
        capture_output: OutputCapture::Capture,
        project_root: workspace.path().to_path_buf(),
        cache: Some(cache),
        ..Default::default()
    });
    let task = Task {
        command: "sh".to_string(),
        args: vec![
            "-c".to_string(),
            "printf 'hello\\n' && cat input.txt > out.txt".to_string(),
        ],
        inputs: vec![super::super::Input::Path("input.txt".to_string())],
        outputs: vec!["out.txt".to_string()],
        cache: Some(super::super::TaskCachePolicy {
            mode: super::super::TaskCacheMode::ReadWrite,
            max_age: None,
        }),
        ..Task::default()
    };

    executor.execute_task("cached", &task).await.unwrap();
    std::fs::remove_file(workspace.path().join("out.txt")).unwrap();

    // The macros emit via the process-wide EventSender installed
    // here; subscribe a receiver before triggering the cached run so
    // we can observe the replayed Output event.
    let bus = EventBus::new();
    let sender = bus.sender().expect("sender available");
    let _ = cuenv_events::set_global_sender(sender);
    let mut rx = bus.subscribe();

    let result = executor.execute_task("cached", &task).await.unwrap();
    assert!(result.success);

    // The mpsc → broadcast forwarder runs on a tokio task; await with a
    // short deadline rather than try_recv-looping so we don't race the
    // forwarder.
    let mut saw_output = false;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(50), rx.recv()).await {
            Ok(Some(event)) => {
                if let EventCategory::Task(TaskEvent::Output { name, content, .. }) = event.category
                    && name == "cached"
                    && content == "hello"
                {
                    saw_output = true;
                    break;
                }
            }
            Ok(None) => break,
            // No event within this poll; keep waiting until the deadline.
            Err(_) => {}
        }
    }

    cuenv_events::clear_global_sender();
    assert!(
        saw_output,
        "expected cached task output event to be replayed"
    );
}

/// Issue 460: an output reference is keyed on the value it resolves to,
/// so a change of the upstream output is never served from the cache.
#[tokio::test]
async fn an_output_reference_keys_the_cache_on_its_resolved_value() {
    let workspace = TempDir::new().unwrap();
    let cache_root = TempDir::new().unwrap();
    std::fs::write(workspace.path().join("input.txt"), "unchanged").unwrap();
    std::fs::write(workspace.path().join("version.txt"), "v1").unwrap();

    let cache = TaskCacheConfig {
        cas: Arc::new(LocalCas::open(cache_root.path()).unwrap()),
        action_cache: Arc::new(LocalActionCache::open(cache_root.path()).unwrap()),
        vcs_hasher: Arc::new(WalkHasher::new(workspace.path())),
        vcs_hasher_root: workspace.path().to_path_buf(),
        action_semantics_version: 1,
        runtime_identity_properties: BTreeMap::new(),
        cache_disabled_reason: None,
        project_runtime: None,
        secret_salt: Some("test-salt".to_string()),
        mode_override: None,
        cache_root: cache_root.path().to_path_buf(),
        publisher: None,
    };
    let executor = TaskExecutor::new(ExecutorConfig {
        environment: host_path_environment(),
        capture_output: OutputCapture::Capture,
        project_root: workspace.path().to_path_buf(),
        cache: Some(cache),
        ..Default::default()
    });

    let mut tasks = Tasks::new();
    // Reads a file it does not declare, so it runs every time and its
    // output changes while the consumer's inputs do not.
    tasks.tasks.insert(
        "version".into(),
        TaskNode::Task(Box::new(Task {
            command: "cat".into(),
            args: vec!["version.txt".into()],
            hermetic: unisolated_hermeticity(),
            ..Default::default()
        })),
    );
    tasks.tasks.insert(
        "stamp".into(),
        TaskNode::Task(Box::new(Task {
            command: "sh".into(),
            args: vec![
                "-c".into(),
                "printf 'stamped %s' \"$1\"".into(),
                "sh".into(),
                "cuenv:ref:version:stdout".into(),
            ],
            depends_on: vec![TaskDependency::from_name("version")],
            inputs: vec![super::super::Input::Path("input.txt".to_string())],
            hermetic: unisolated_hermeticity(),
            cache: Some(super::super::TaskCachePolicy {
                mode: super::super::TaskCacheMode::ReadWrite,
                max_age: None,
            }),
            ..Default::default()
        })),
    );
    let mut graph = TaskGraph::new();
    graph.build_for_task("stamp", &tasks).unwrap();
    let stamp = |results: &[TaskResult]| {
        results
            .iter()
            .find(|result| result.name == "stamp")
            .map(|result| result.stdout.trim().to_string())
            .unwrap()
    };

    let first = executor.execute_graph(&graph).await.unwrap();
    assert_eq!(stamp(&first), "stamped v1");

    std::fs::write(workspace.path().join("version.txt"), "v2").unwrap();
    let second = executor.execute_graph(&graph).await.unwrap();
    assert_eq!(
        stamp(&second),
        "stamped v2",
        "a stale cached result was served"
    );

    // Unchanged upstream output: the consumer is served from the cache, so
    // the miss above came from the resolved value, not from no caching.
    let third = executor.execute_graph(&graph).await.unwrap();
    assert_eq!(stamp(&third), "stamped v2");
    assert!(
        third
            .iter()
            .any(|result| result.name == "stamp" && result.from_cache),
        "the unchanged consumer should be a cache hit"
    );
}

#[test]
fn test_summarize_task_failure_with_exit_code() {
    let result = TaskResult {
        name: "build".to_string(),
        exit_code: Some(127),
        stdout: String::new(),
        stderr: "command not found".to_string(),
        success: false,
        from_cache: false,
        cache_source: None,
    };
    let summary = super::summarize_task_failure(&result, 10);
    assert!(summary.contains("build"));
    assert!(summary.contains("127"));
    assert!(summary.contains("command not found"));
}

#[test]
fn test_summarize_task_failure_no_exit_code() {
    let result = TaskResult {
        name: "killed".to_string(),
        exit_code: None,
        stdout: String::new(),
        stderr: String::new(),
        success: false,
        from_cache: false,
        cache_source: None,
    };
    let summary = super::summarize_task_failure(&result, 10);
    assert!(summary.contains("killed"));
    assert!(summary.contains("unknown"));
}

#[test]
fn test_summarize_task_failure_no_output() {
    let result = TaskResult {
        name: "silent".to_string(),
        exit_code: Some(1),
        stdout: String::new(),
        stderr: String::new(),
        success: false,
        from_cache: false,
        cache_source: None,
    };
    let summary = super::summarize_task_failure(&result, 10);
    assert!(summary.contains("No stdout/stderr"));
    assert!(summary.contains("RUST_LOG=debug"));
}

#[test]
fn test_summarize_task_failure_truncates_long_output() {
    let result = TaskResult {
        name: "verbose".to_string(),
        exit_code: Some(1),
        stdout: (1..=50)
            .map(|i| format!("line {}", i))
            .collect::<Vec<_>>()
            .join("\n"),
        stderr: String::new(),
        success: false,
        from_cache: false,
        cache_source: None,
    };
    let summary = super::summarize_task_failure(&result, 10);
    assert!(summary.contains("last 10 of 50 lines"));
    assert!(summary.contains("line 50"));
    assert!(!summary.contains("line 1\n")); // First line should be truncated
}

#[test]
fn test_summarize_stream_empty() {
    assert!(super::summarize_stream("test", "", 10).is_none());
    assert!(super::summarize_stream("test", "   ", 10).is_none());
    assert!(super::summarize_stream("test", "\n\n", 10).is_none());
}

#[test]
fn test_summarize_stream_short() {
    let result = super::summarize_stream("stdout", "line 1\nline 2", 10).unwrap();
    assert!(result.contains("stdout:"));
    assert!(result.contains("line 1"));
    assert!(result.contains("line 2"));
    assert!(!result.contains("last"));
}

#[test]
fn test_format_failure_streams_both() {
    let result = TaskResult {
        name: "test".to_string(),
        exit_code: Some(1),
        stdout: "stdout content".to_string(),
        stderr: "stderr content".to_string(),
        success: false,
        from_cache: false,
        cache_source: None,
    };
    let formatted = super::format_failure_streams(&result, 10);
    assert!(formatted.contains("stdout:"));
    assert!(formatted.contains("stderr:"));
    assert!(formatted.contains("stdout content"));
    assert!(formatted.contains("stderr content"));
}

#[test]
fn test_find_workspace_root_with_npm() {
    let tmp = TempDir::new().unwrap();
    // Create a workspace structure
    std::fs::write(
        tmp.path().join("package.json"),
        r#"{"workspaces": ["packages/*"]}"#,
    )
    .unwrap();
    let subdir = tmp.path().join("packages").join("subpkg");
    std::fs::create_dir_all(&subdir).unwrap();

    let root = crate::workspace::find_workspace_root(PackageManager::Npm, &subdir);
    assert_eq!(root, tmp.path().canonicalize().unwrap());
}

#[test]
fn test_workdir_for_non_hermetic_package_task_prefers_source_directory() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("package.json"),
        r#"{"workspaces": ["projects/*"]}"#,
    )
    .unwrap();
    let app_dir = tmp.path().join("projects").join("app");
    std::fs::create_dir_all(&app_dir).unwrap();
    std::fs::write(
        app_dir.join("package.json"),
        r#"{"scripts": {"build": "echo app"}}"#,
    )
    .unwrap();

    let executor = executor_for(tmp.path());

    let task = Task {
        command: "bun".to_string(),
        args: vec!["run".to_string(), "build".to_string()],
        hermetic: cuenv_manifest::tasks::Hermetic::Enabled(false),
        source: Some(source("projects/app/env.cue")),
        ..Task::default()
    };

    assert_eq!(executor.workdir_for_task(&task).unwrap(), app_dir);
}

#[test]
fn test_workdir_module_dir_is_module_relative() {
    let tmp = TempDir::new().unwrap();
    let app_dir = tmp.path().join("apps").join("web");

    let executor = executor_for(tmp.path());

    let task = Task {
        command: "pwd".to_string(),
        directory: Some(scoped_dir(TaskDirectoryBase::Module, "apps/web")),
        source: Some(source("templates/env.cue")),
        ..Task::default()
    };

    assert_eq!(executor.workdir_for_task(&task).unwrap(), app_dir);
}

#[test]
fn test_workdir_scoped_dir_from_definition() {
    let tmp = TempDir::new().unwrap();
    let expected = tmp.path().join("templates").join("bun").join("frontend");

    let executor = executor_for(tmp.path());

    let task = Task {
        command: "pwd".to_string(),
        source: Some(source("templates/bun/env.cue")),
        caller_source: Some(source("apps/web/env.cue")),
        directory: Some(scoped_dir(TaskDirectoryBase::Definition, "frontend")),
        ..Task::default()
    };

    assert_eq!(executor.workdir_for_task(&task).unwrap(), expected);
}

#[test]
fn test_workdir_scoped_dir_from_caller() {
    let tmp = TempDir::new().unwrap();
    let expected = tmp.path().join("apps").join("web").join("frontend");

    let executor = executor_for(tmp.path());

    let task = Task {
        command: "pwd".to_string(),
        source: Some(source("templates/bun/env.cue")),
        caller_source: Some(source("apps/web/env.cue")),
        directory: Some(scoped_dir(TaskDirectoryBase::Caller, "frontend")),
        ..Task::default()
    };

    assert_eq!(executor.workdir_for_task(&task).unwrap(), expected);
}

#[test]
fn test_workdir_rejects_dir_escape_from_module_root() {
    let tmp = TempDir::new().unwrap();

    let executor = executor_for(tmp.path());

    let task = Task {
        command: "pwd".to_string(),
        directory: Some(scoped_dir(TaskDirectoryBase::Module, "../outside")),
        ..Task::default()
    };

    assert!(executor.workdir_for_task(&task).is_err());
}

#[test]
fn test_workdir_scoped_dir_requires_requested_source_metadata() {
    let tmp = TempDir::new().unwrap();

    let executor = executor_for(tmp.path());

    let task = Task {
        command: "pwd".to_string(),
        directory: Some(scoped_dir(TaskDirectoryBase::Caller, ".")),
        ..Task::default()
    };

    let err = executor.workdir_for_task(&task).unwrap_err();
    assert!(
        err.to_string().contains("requires source metadata"),
        "unexpected error: {err}"
    );
}

#[test]
fn test_find_workspace_root_with_pnpm() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("pnpm-workspace.yaml"),
        "packages:\n  - 'packages/*'",
    )
    .unwrap();
    let subdir = tmp.path().join("packages").join("app");
    std::fs::create_dir_all(&subdir).unwrap();

    let root = crate::workspace::find_workspace_root(PackageManager::Pnpm, &subdir);
    assert_eq!(root, tmp.path().canonicalize().unwrap());
}

#[test]
fn test_find_workspace_root_with_cargo() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("Cargo.toml"),
        "[workspace]\nmembers = [\"crates/*\"]",
    )
    .unwrap();
    let subdir = tmp.path().join("crates").join("core");
    std::fs::create_dir_all(&subdir).unwrap();

    let root = crate::workspace::find_workspace_root(PackageManager::Cargo, &subdir);
    assert_eq!(root, tmp.path().canonicalize().unwrap());
}

#[test]
fn test_find_workspace_root_no_workspace() {
    let tmp = TempDir::new().unwrap();
    let root = crate::workspace::find_workspace_root(PackageManager::Npm, tmp.path());
    // Should return the start path when no workspace is found
    assert_eq!(root, tmp.path().to_path_buf());
}

#[test]
fn test_package_json_has_workspaces_array() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("package.json"),
        r#"{"workspaces": ["packages/*"]}"#,
    )
    .unwrap();
    assert!(crate::workspace::package_json_has_workspaces(tmp.path()));
}

#[test]
fn test_package_json_has_workspaces_object() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("package.json"),
        r#"{"workspaces": {"packages": ["packages/*"]}}"#,
    )
    .unwrap();
    assert!(crate::workspace::package_json_has_workspaces(tmp.path()));
}

#[test]
fn test_package_json_no_workspaces() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("package.json"), r#"{"name": "test"}"#).unwrap();
    assert!(!crate::workspace::package_json_has_workspaces(tmp.path()));
}

#[test]
fn test_package_json_empty_workspaces() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("package.json"), r#"{"workspaces": []}"#).unwrap();
    assert!(!crate::workspace::package_json_has_workspaces(tmp.path()));
}

#[test]
fn test_package_json_missing() {
    let tmp = TempDir::new().unwrap();
    assert!(!crate::workspace::package_json_has_workspaces(tmp.path()));
}

#[test]
fn test_cargo_toml_has_workspace() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("Cargo.toml"),
        "[workspace]\nmembers = [\"crates/*\"]",
    )
    .unwrap();
    assert!(crate::workspace::cargo_toml_has_workspace(tmp.path()));
}

#[test]
fn test_cargo_toml_no_workspace() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("Cargo.toml"), "[package]\nname = \"test\"").unwrap();
    assert!(!crate::workspace::cargo_toml_has_workspace(tmp.path()));
}

#[test]
fn test_cargo_toml_missing() {
    let tmp = TempDir::new().unwrap();
    assert!(!crate::workspace::cargo_toml_has_workspace(tmp.path()));
}

#[test]
fn test_deno_json_has_workspace_array() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("deno.json"),
        r#"{"workspace": ["./packages/*"]}"#,
    )
    .unwrap();
    assert!(crate::workspace::deno_json_has_workspace(tmp.path()));
}

#[test]
fn test_deno_json_has_workspace_object() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("deno.json"),
        r#"{"workspace": {"members": ["./packages/*"]}}"#,
    )
    .unwrap();
    assert!(crate::workspace::deno_json_has_workspace(tmp.path()));
}

#[test]
fn test_deno_json_no_workspace() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("deno.json"), r#"{"name": "test"}"#).unwrap();
    assert!(!crate::workspace::deno_json_has_workspace(tmp.path()));
}

#[test]
fn test_deno_json_missing() {
    let tmp = TempDir::new().unwrap();
    assert!(!crate::workspace::deno_json_has_workspace(tmp.path()));
}

#[test]
fn test_executor_config_with_fields() {
    let config = ExecutorConfig {
        capture_output: OutputCapture::Capture,
        max_parallel: 4,
        working_dir: Some(PathBuf::from("/tmp")),
        project_root: PathBuf::from("/project"),
        cue_module_root: Some(PathBuf::from("/project/cue.mod")),
        ..Default::default()
    };
    assert!(config.capture_output.should_capture());
    assert_eq!(config.max_parallel, 4);
    assert_eq!(config.working_dir, Some(PathBuf::from("/tmp")));
}

#[test]
fn test_task_result_clone() {
    let result = TaskResult {
        name: "test".to_string(),
        exit_code: Some(0),
        stdout: "output".to_string(),
        stderr: "error".to_string(),
        success: true,
        from_cache: false,
        cache_source: None,
    };
    let cloned = result.clone();
    assert_eq!(cloned.name, result.name);
    assert_eq!(cloned.exit_code, result.exit_code);
    assert_eq!(cloned.stdout, result.stdout);
    assert_eq!(cloned.stderr, result.stderr);
    assert_eq!(cloned.success, result.success);
}

#[test]
fn test_task_failure_snippet_lines_constant() {
    assert_eq!(TASK_FAILURE_SNIPPET_LINES, 20);
}

// ---------------------------------------------------------------------------
// Tasks of another project
// ---------------------------------------------------------------------------

/// A module with a consumer project `app` and a producer project `content`,
/// and an executor for a run in `app` that has loaded `content`.
fn executor_with_another_project(module_root: &Path) -> TaskExecutor {
    let content = module_root.join("content");
    std::fs::create_dir_all(module_root.join("app")).unwrap();
    std::fs::create_dir_all(&content).unwrap();
    TaskExecutor::new(ExecutorConfig {
        project_root: module_root.join("app"),
        cue_module_root: Some(module_root.to_path_buf()),
        environment: host_path_environment(),
        external_projects: BTreeMap::from([(
            "content".to_string(),
            crate::ProjectExecution {
                project_root: content,
                cue_module_root: Some(module_root.to_path_buf()),
                cache: None,
                cache_policy: crate::ExternalCachePolicy::LocalOnly,
            },
        )]),
        ..ExecutorConfig::default()
    })
}

#[tokio::test]
async fn a_task_of_another_project_runs_in_that_projects_directory() {
    let tmp = TempDir::new().unwrap();
    let module_root = tmp.path().canonicalize().unwrap();
    let executor = executor_with_another_project(&module_root);
    fs_write(&module_root.join("content/articles/one.md"), "one\n");
    let task = Task {
        command: "sh".to_string(),
        args: vec![
            "-c".to_string(),
            "mkdir -p out && cp articles/one.md out/one.md".to_string(),
        ],
        // Inputs and outputs are the other project's, relative to it.
        inputs: vec![cuenv_manifest::tasks::Input::Path(
            "articles/**".to_string(),
        )],
        outputs: vec!["out/one.md".to_string()],
        project_root: Some(module_root.join("content")),
        ..Default::default()
    };

    let result = executor
        .execute_task("#content:articles", &task)
        .await
        .unwrap();

    assert!(result.success, "{}", result.stderr);
    assert_eq!(
        std::fs::read_to_string(module_root.join("content/out/one.md")).unwrap(),
        "one\n"
    );
    assert!(!module_root.join("app/out").exists());
}

#[tokio::test]
async fn a_task_of_a_project_the_run_never_loaded_does_not_run() {
    // Running it in the run's own project would give it that project's
    // directory, environment and secrets.
    let tmp = TempDir::new().unwrap();
    let module_root = tmp.path().canonicalize().unwrap();
    let executor = executor_with_another_project(&module_root);
    let task = Task {
        command: "sh".to_string(),
        args: vec!["-c".to_string(), "printf ran > ran.txt".to_string()],
        hermetic: Hermetic::Enabled(false),
        ..Default::default()
    };

    let error = executor
        .execute_task("#docs:build", &task)
        .await
        .unwrap_err()
        .to_string();

    assert!(error.contains("project 'docs'"), "{error}");
    assert!(error.contains("has not loaded"), "{error}");
    assert!(!module_root.join("app/ran.txt").exists());
}

#[test]
fn a_task_runs_where_it_is_defined_whichever_project_asks_for_it() {
    // `content` inherits the task from `shared/env.cue`. Run from `content`
    // it runs in `shared/`; as a dependency of `app` it runs there too.
    let tmp = TempDir::new().unwrap();
    let module_root = tmp.path().canonicalize().unwrap();
    let executor = executor_with_another_project(&module_root);
    let task = Task {
        command: "pwd".to_string(),
        source: Some(source("shared/env.cue")),
        project_root: Some(module_root.join("content")),
        ..Default::default()
    };

    let frame = executor.frame_for("#content:inherited", &task).unwrap();

    assert_eq!(frame.project_root, module_root.join("content"));
    assert_eq!(
        TaskExecutor::workdir_in(frame, &task).unwrap(),
        module_root.join("shared")
    );
    // Without source metadata it runs in its own project.
    let unsourced = Task {
        source: None,
        ..task
    };
    let frame = executor
        .frame_for("#content:inherited", &unsourced)
        .unwrap();
    assert_eq!(
        TaskExecutor::workdir_in(frame, &unsourced).unwrap(),
        module_root.join("content")
    );
}

#[tokio::test]
async fn an_unbound_file_reference_is_refused_whatever_the_isolation() {
    let tmp = TempDir::new().unwrap();
    let module_root = tmp.path().canonicalize().unwrap();
    let executor = executor_with_another_project(&module_root);
    let reading = |hermetic: Hermetic| Task {
        command: "sh".to_string(),
        args: vec!["-c".to_string(), "printf ran > ran.txt".to_string()],
        hermetic,
        inputs: vec![cuenv_manifest::tasks::Input::Files(
            cuenv_manifest::tasks::FilesReference {
                anchor: cuenv_manifest::tasks::FilesAnchor::Project("content".to_string()),
                paths: vec!["articles/**".to_string()],
            },
        )],
        ..Default::default()
    };

    for hermetic in [
        Hermetic::Enabled(false),
        Hermetic::Enabled(true),
        unisolated_hermeticity(),
    ] {
        let error = executor
            .execute_task("build", &reading(hermetic))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("reads `content.#Files & {paths: [...]}`"),
            "{error}"
        );
        assert!(!module_root.join("ran.txt").exists());
    }
}

#[tokio::test]
async fn a_mapping_is_refused_where_nothing_would_stage_it() {
    let tmp = TempDir::new().unwrap();
    let module_root = tmp.path().canonicalize().unwrap();
    let executor = executor_with_another_project(&module_root);
    fs_write(&module_root.join("content/out/one.md"), "one\n");
    let consuming = |hermetic: Hermetic, destination: &str| Task {
        command: "sh".to_string(),
        args: vec!["-c".to_string(), "printf ran > ran.txt".to_string()],
        hermetic,
        inputs: vec![cuenv_manifest::tasks::Input::Mapped(
            cuenv_manifest::tasks::MappedInput {
                source: "content/out/one.md".to_string(),
                destination: destination.to_string(),
                producer_task: Some("#content:articles".to_string()),
                anchor: None,
            },
        )],
        ..Default::default()
    };

    for hermetic in [Hermetic::Enabled(false), unisolated_hermeticity()] {
        let error = executor
            .execute_task("build", &consuming(hermetic, "app/vendor/one.md"))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("nothing is staged"), "{error}");
        assert!(error.contains("app/vendor/one.md"), "{error}");
        assert!(!module_root.join("app/ran.txt").exists());
    }

    // An output read where it was produced needs no staging.
    let in_place = executor
        .execute_task(
            "build",
            &consuming(Hermetic::Enabled(false), "content/out/one.md"),
        )
        .await
        .unwrap();
    assert!(in_place.success, "{}", in_place.stderr);
}

#[tokio::test]
async fn background_remote_upload_runs_async_and_flushes_on_demand() {
    use super::{CacheHandle, PublishRemoteInput, UploadDispatchMode};
    use std::collections::BTreeMap;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct GatedPublisher {
        started: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
        completed: Arc<AtomicUsize>,
    }

    impl cuenv_cas::ActionPublisher for GatedPublisher {
        fn publish<'life0, 'life1, 'async_trait>(
            &'life0 self,
            _request: cuenv_cas::PublishActionRequest<'life1>,
        ) -> Pin<Box<dyn Future<Output = cuenv_cas::Result<()>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move {
                self.started.notify_one();
                self.release.notified().await;
                self.completed.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        }
    }

    let tmp = TempDir::new().unwrap();
    let cache_root = tmp.path().join("cache");
    std::fs::create_dir_all(&cache_root).unwrap();
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let completed = Arc::new(AtomicUsize::new(0));
    let publisher: Arc<dyn cuenv_cas::ActionPublisher> = Arc::new(GatedPublisher {
        started: Arc::clone(&started),
        release: Arc::clone(&release),
        completed: Arc::clone(&completed),
    });

    let cas = Arc::new(cuenv_cas::LocalCas::open(&cache_root).unwrap());
    let action_cache = Arc::new(cuenv_cas::LocalActionCache::open(&cache_root).unwrap());
    let cache = TaskCacheConfig {
        cas,
        action_cache,
        vcs_hasher: Arc::new(cuenv_vcs::WalkHasher::new(tmp.path())),
        vcs_hasher_root: tmp.path().to_path_buf(),
        action_semantics_version: cuenv_cas::ACTION_SEMANTICS_VERSION,
        runtime_identity_properties: BTreeMap::new(),
        cache_disabled_reason: None,
        project_runtime: None,
        secret_salt: None,
        mode_override: None,
        cache_root: cache_root.clone(),
        publisher: Some(publisher),
    };

    let base_executor = TaskExecutor::new(ExecutorConfig {
        project_root: tmp.path().to_path_buf(),
        cache: Some(cache.clone()),
        ..Default::default()
    });
    let bg_executor = base_executor.clone_with_upload_mode(UploadDispatchMode::Background);

    let command = cuenv_cas::Command {
        arguments: vec!["true".to_string()],
        environment_variables: BTreeMap::new(),
        output_files: Vec::new(),
        output_directories: Vec::new(),
        working_directory: String::new(),
    };
    let command_digest = cuenv_cas::Digest::of_bytes(b"cmd");
    let action = cuenv_cas::Action {
        command_digest: command_digest.clone(),
        input_root_digest: cuenv_cas::Digest::of_bytes(b""),
        platform: cuenv_cas::Platform::default(),
        action_semantics_version: cuenv_cas::ACTION_SEMANTICS_VERSION,
    };
    let action_digest = cuenv_cas::Digest::of_bytes(b"action");
    let handle = CacheHandle {
        cache,
        action_digest: Some(action_digest),
        action: Some(action),
        command: Some(command),
        command_digest: Some(command_digest),
        contains_secrets: false,
        publish_authorized: true,
        workdir: tmp.path().to_path_buf(),
        exec_root: None,
        run_workdir: tmp.path().to_path_buf(),
        root_key: "test".to_string(),
        inputs: Vec::new(),
        working_directory: PathBuf::new(),
        effective_sandbox: crate::sandbox::EffectiveSandbox::Strict(
            crate::sandbox::StrictSandboxProof {
                platform: "linux-test",
                network_enforced: true,
                publish_eligible: true,
                policy_digest: "sha256:test".to_string(),
            },
        ),
        nix_context: None,
    };
    let guard = cuenv_cas::maintenance::CacheUseGuard::acquire(&cache_root).unwrap();

    bg_executor
        .maybe_publish_remote(PublishRemoteInput {
            task_name: "build",
            handle: &handle,
            action_result: cuenv_cas::ActionResult::default(),
            cache_use_guard: guard,
        })
        .await;

    // Upload was dispatched in the background and has not finished yet.
    started.notified().await;
    assert_eq!(completed.load(Ordering::SeqCst), 0);

    // Unblock the upload and ensure flush_remote_uploads waits for it.
    release.notify_one();
    bg_executor.flush_remote_uploads().await;
    assert_eq!(completed.load(Ordering::SeqCst), 1);
}

#[test]
fn a_cached_task_is_never_asked_for_colour_whatever_the_terminal() {
    use super::{ChildColor, color_for_child};
    use cuenv_events::ColorOutput;

    for detected in [ColorOutput::Terminal, ColorOutput::Plain] {
        assert_eq!(
            color_for_child(ChildColor::Cached, detected),
            ColorOutput::Plain
        );
        assert_eq!(
            color_for_child(ChildColor::Script, detected),
            ColorOutput::Plain
        );
        assert_eq!(color_for_child(ChildColor::Uncached, detected), detected);
    }
}
