//! End-to-end contracts for `cuenv ci --context-file`, `--report-output`, `--report-fd` and
//! `--events-fd`.

#[path = "../src/test_git.rs"]
mod test_git;

use gix::refs::transaction::PreviousValue;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const MODULE: &str = "module: \"test.example/context-file\"\nlanguage: version: \"v0.18.0\"\n";

const PROJECT: &str = r#"package cuenv
name: "fixture"
let _tasks = tasks
ci: pipelines: default: tasks: [_tasks.first, _tasks.second, _tasks.other]
tasks: {
	first: {hermetic: false, command: "sh", args: ["-c", "printf ran > first.ran"], inputs: ["first.txt"]}
	second: {hermetic: false, command: "sh", args: ["-c", "printf ran > second.ran"], inputs: ["second.txt"]}
	other: {hermetic: false, command: "sh", args: ["-c", "printf ran > other.ran"], inputs: ["other.txt"]}
}
"#;

const TASKS: [&str; 3] = ["first", "second", "other"];

const NONEXISTENT_SHA: &str = "1234567890abcdef1234567890abcdef12345678";

struct Fixture {
    directory: TempDir,
    base: String,
    middle: String,
    head: String,
}

impl Fixture {
    fn new() -> TestResult<Self> {
        Self::with_project(PROJECT)
    }

    fn with_project(env_cue: &str) -> TestResult<Self> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().join("checkout");
        fs::create_dir_all(root.join("cue.mod"))?;
        fs::write(root.join("cue.mod/module.cue"), MODULE)?;
        fs::write(root.join("env.cue"), env_cue)?;
        for task in TASKS {
            fs::write(root.join(format!("{task}.txt")), "base")?;
        }
        fs::write(root.join("unrelated.txt"), "base")?;
        test_git::init_repository(&root)?;
        let base = test_git::commit_all(&root, "base")?;
        fs::write(root.join("first.txt"), "changed")?;
        let middle = test_git::commit_all(&root, "change first")?;
        fs::write(root.join("second.txt"), "changed")?;
        let head = test_git::commit_all(&root, "change second")?;
        Ok(Self {
            directory,
            base,
            middle,
            head,
        })
    }

    fn root(&self) -> PathBuf {
        self.directory.path().join("checkout")
    }

    fn write_context(&self, name: &str, value: &serde_json::Value) -> TestResult<PathBuf> {
        let path = self.directory.path().join(name);
        fs::write(&path, serde_json::to_vec_pretty(value)?)?;
        Ok(path)
    }

    fn base_command(&self, environment: &[(&str, &str)], arguments: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_cuenv"));
        command.current_dir(self.root());
        for (name, _) in std::env::vars_os() {
            let name_text = name.to_string_lossy();
            if name_text == "CI"
                || name_text == "GH_TOKEN"
                || name_text.starts_with("GITHUB_")
                || name_text.starts_with("BUILDKITE")
            {
                command.env_remove(&name);
            }
        }
        command
            .env("CUENV_STATE_DIR", self.directory.path().join("state"))
            .env("CUENV_CACHE_DIR", self.directory.path().join("cache"))
            .envs(environment.iter().copied())
            .arg("ci")
            .args(arguments);
        command
    }

    fn run_ci(&self, environment: &[(&str, &str)], arguments: &[&str]) -> TestResult<Run> {
        let output = self.base_command(environment, arguments).output()?;
        let ran = TASKS
            .into_iter()
            .filter(|task| self.root().join(format!("{task}.ran")).exists())
            .collect();
        Ok(Run {
            printed: text(&output),
            succeeded: output.status.success(),
            ran,
        })
    }

    #[cfg(unix)]
    fn run_ci_with_pipe_report_fd(
        &self,
        environment: &[(&str, &str)],
        arguments: &[&str],
    ) -> TestResult<(Run, String)> {
        self.run_ci_with_pipe_fd("--report-fd", environment, arguments)
    }

    /// Runs `cuenv ci` with `flag` naming the write end of a pipe, and returns what it wrote.
    #[cfg(unix)]
    fn run_ci_with_pipe_fd(
        &self,
        flag: &str,
        environment: &[(&str, &str)],
        arguments: &[&str],
    ) -> TestResult<(Run, String)> {
        use std::io::Read;
        use std::os::fd::{AsRawFd, BorrowedFd};
        use std::os::unix::process::CommandExt;

        let (mut reader, writer) = std::io::pipe()?;
        let raw_write_fd = writer.as_raw_fd();
        let fd_arg = raw_write_fd.to_string();

        let mut args: Vec<&str> = arguments.to_vec();
        args.push(flag);
        args.push(&fd_arg);

        let mut command = self.base_command(environment, &args);
        command.stdout(std::process::Stdio::piped());
        command.stderr(std::process::Stdio::piped());

        #[expect(
            unsafe_code,
            reason = "pre_exec is required to clear FD_CLOEXEC on the inherited pipe FD in the child before exec"
        )]
        // SAFETY: Only calls async-signal-safe fcntl via rustix on the open pipe FD.
        unsafe {
            command.pre_exec(move || {
                let borrowed = BorrowedFd::borrow_raw(raw_write_fd);
                rustix::io::fcntl_setfd(borrowed, rustix::io::FdFlags::empty())
                    .map_err(std::io::Error::from)
            });
        }

        let child = command.spawn()?;
        // Parent drops its copy of the write end so reader sees EOF when child closes it.
        drop(writer);

        let mut report_payload = String::new();
        reader.read_to_string(&mut report_payload)?;

        let output = child.wait_with_output()?;
        let ran = TASKS
            .into_iter()
            .filter(|task| self.root().join(format!("{task}.ran")).exists())
            .collect();
        Ok((
            Run {
                printed: text(&output),
                succeeded: output.status.success(),
                ran,
            },
            report_payload,
        ))
    }
}

struct Run {
    printed: String,
    succeeded: bool,
    ran: Vec<&'static str>,
}

fn text(output: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
    .replace('│', " ")
    .split_whitespace()
    .collect::<Vec<_>>()
    .join(" ")
}

fn read_json(path: &Path) -> TestResult<serde_json::Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

#[test]
fn valid_sha_match_runs_only_affected_and_writes_strict_report() -> TestResult {
    let fixture = Fixture::new()?;
    let ctx = fixture.write_context(
        "ctx.json",
        &serde_json::json!({
            "version": "1",
            "provider": "external-orchestrator",
            "event": "pull_request",
            "ref_name": "refs/heads/feature",
            "sha": fixture.head,
            "base": {
                "kind": "sha",
                "sha": fixture.middle,
                "mode": "revision",
                "ref_name": "refs/heads/main"
            },
            "metadata": {
                "correlation_id": "corr-99",
                "attempt": "2"
            }
        }),
    )?;
    let report_path = fixture.directory.path().join("report.json");
    let ctx_str = ctx.to_str().ok_or("non-utf8 context path")?;
    let report_str = report_path.to_str().ok_or("non-utf8 report path")?;

    // Ambient GitHub/Buildkite env vars must NOT override explicit --context-file.
    let run = fixture.run_ci(
        &[
            ("CI", "true"),
            ("GITHUB_ACTIONS", "true"),
            ("GITHUB_REPOSITORY", "spoof/repo"),
            ("BUILDKITE", "true"),
        ],
        &["--context-file", ctx_str, "--report-output", report_str],
    )?;

    assert!(run.succeeded, "{}", run.printed);
    assert_eq!(run.ran, vec!["second"], "{}", run.printed);

    let report = read_json(&report_path)?;
    assert_eq!(report["schema_version"], "1");
    assert_eq!(report["project_name"], "fixture");
    assert_eq!(report["pipeline"], "default");
    assert_eq!(report["selection"], "executed");
    assert_eq!(report["status"], "success");
    assert_eq!(report["context"]["provider"], "external-orchestrator");
    assert_eq!(report["context"]["event"], "pull_request");
    assert_eq!(report["context"]["ref_name"], "refs/heads/feature");
    assert_eq!(report["context"]["base_ref"], "refs/heads/main");
    assert_eq!(report["context"]["base_sha"], fixture.middle);
    assert_eq!(report["context"]["sha"], fixture.head);
    assert_eq!(
        report["context"]["changed_files"],
        serde_json::json!(["second.txt"])
    );
    assert!(report["context"].get("no_base").is_none());
    assert_eq!(report["context"]["metadata"]["correlation_id"], "corr-99");
    assert_eq!(report["context"]["metadata"]["attempt"], "2");
    Ok(())
}

#[test]
fn sha_mismatch_fails_pre_execution_without_writing_report() -> TestResult {
    let fixture = Fixture::new()?;
    let ctx = fixture.write_context(
        "ctx.json",
        &serde_json::json!({
            "version": "1",
            "provider": "external",
            "event": "push",
            "ref_name": "refs/heads/main",
            "sha": fixture.base,
            "base": { "kind": "no_base", "reason": "manual" }
        }),
    )?;
    let report_path = fixture.directory.path().join("report.json");
    let ctx_str = ctx.to_str().ok_or("non-utf8 path")?;
    let report_str = report_path.to_str().ok_or("non-utf8 path")?;

    let run = fixture.run_ci(
        &[],
        &["--context-file", ctx_str, "--report-output", report_str],
    )?;

    assert!(!run.succeeded, "expected SHA mismatch failure");
    assert!(run.ran.is_empty(), "no tasks should execute: {:?}", run.ran);
    assert!(
        !report_path.exists(),
        "pre-exec failure must write no report"
    );
    assert!(run.printed.contains(&fixture.base), "{}", run.printed);
    assert!(run.printed.contains(&fixture.head), "{}", run.printed);
    Ok(())
}

#[test]
fn dirty_worktree_rejected_by_default_and_ignored_when_allowed() -> TestResult {
    let fixture = Fixture::new()?;
    // Modify tracked file first.txt without committing
    fs::write(fixture.root().join("first.txt"), "uncommitted dirty edit")?;

    let ctx_clean = fixture.write_context(
        "ctx-clean.json",
        &serde_json::json!({
            "version": "1",
            "provider": "external",
            "event": "push",
            "ref_name": "refs/heads/main",
            "sha": fixture.head,
            "base": {
                "kind": "sha",
                "sha": fixture.middle,
                "mode": "revision"
            }
        }),
    )?;
    let report_clean = fixture.directory.path().join("report-clean.json");
    let run = fixture.run_ci(
        &[],
        &[
            "--context-file",
            ctx_clean.to_str().ok_or("non-utf8")?,
            "--report-output",
            report_clean.to_str().ok_or("non-utf8")?,
        ],
    )?;
    assert!(!run.succeeded, "expected dirty checkout rejection");
    assert_eq!(run.ran, [] as [&str; 0]);
    assert!(!report_clean.exists());

    // Now allow dirty checkout: uncommitted edit to first.txt must NOT trigger `first`.
    let ctx_dirty = fixture.write_context(
        "ctx-dirty.json",
        &serde_json::json!({
            "version": "1",
            "provider": "external",
            "event": "push",
            "ref_name": "refs/heads/main",
            "sha": fixture.head,
            "base": {
                "kind": "sha",
                "sha": fixture.middle,
                "mode": "revision"
            },
            "checkout": { "require_clean": false }
        }),
    )?;
    let report_dirty = fixture.directory.path().join("report-dirty.json");
    let run = fixture.run_ci(
        &[],
        &[
            "--context-file",
            ctx_dirty.to_str().ok_or("non-utf8")?,
            "--report-output",
            report_dirty.to_str().ok_or("non-utf8")?,
        ],
    )?;
    assert!(run.succeeded, "{}", run.printed);
    assert_eq!(run.ran, vec!["second"], "{}", run.printed);
    let report = read_json(&report_dirty)?;
    assert_eq!(
        report["context"]["changed_files"],
        serde_json::json!(["second.txt"])
    );
    Ok(())
}

#[test]
fn revision_vs_merge_base_comparison_modes() -> TestResult {
    let fixture = Fixture::new()?;
    // Create a diverged commit on top of `fixture.base` that changes `other.txt`
    // while `HEAD` (on main) is `fixture.middle` -> `fixture.head`.
    let repo = gix::open(fixture.root())?;
    let base_id = gix::ObjectId::from_hex(fixture.base.as_bytes())?;
    let base_tree_id = repo.find_commit(base_id)?.tree_id()?.detach();
    let mut editor = repo.edit_tree(base_tree_id)?;
    let other_blob = repo.write_blob(b"changed on diverged base branch")?;
    editor.upsert("other.txt", gix::object::tree::EntryKind::Blob, other_blob)?;
    let diverged_tree = editor.write()?;
    let diverged_base = repo
        .new_commit("diverged base change", diverged_tree, [base_id])?
        .id
        .to_string();
    repo.reference(
        "refs/heads/base-branch",
        gix::ObjectId::from_hex(diverged_base.as_bytes())?,
        PreviousValue::Any,
        "diverged base",
    )?;

    // merge_base(diverged_base, head) == fixture.base -> only first.txt & second.txt changed (NOT other.txt)
    let ctx_merge_base = fixture.write_context(
        "ctx-merge-base.json",
        &serde_json::json!({
            "version": "1",
            "provider": "external",
            "event": "pull_request",
            "ref_name": "refs/heads/main",
            "sha": fixture.head,
            "base": {
                "kind": "sha",
                "sha": diverged_base,
                "mode": "merge_base"
            }
        }),
    )?;
    let report_mb = fixture.directory.path().join("report-mb.json");
    let run_mb = fixture.run_ci(
        &[],
        &[
            "--context-file",
            ctx_merge_base.to_str().ok_or("non-utf8")?,
            "--report-output",
            report_mb.to_str().ok_or("non-utf8")?,
        ],
    )?;
    assert!(run_mb.succeeded, "{}", run_mb.printed);
    assert_eq!(run_mb.ran, vec!["first", "second"], "{}", run_mb.printed);

    // Clear markers before testing revision mode
    for task in TASKS {
        let marker = fixture.root().join(format!("{task}.ran"));
        if marker.exists() {
            fs::remove_file(marker)?;
        }
    }

    // revision mode compares diverged_base..head directly -> other.txt also differs!
    let ctx_rev = fixture.write_context(
        "ctx-rev.json",
        &serde_json::json!({
            "version": "1",
            "provider": "external",
            "event": "pull_request",
            "ref_name": "refs/heads/main",
            "sha": fixture.head,
            "base": {
                "kind": "sha",
                "sha": diverged_base,
                "mode": "revision"
            }
        }),
    )?;
    let report_rev = fixture.directory.path().join("report-rev.json");
    let run_rev = fixture.run_ci(
        &[],
        &[
            "--context-file",
            ctx_rev.to_str().ok_or("non-utf8")?,
            "--report-output",
            report_rev.to_str().ok_or("non-utf8")?,
        ],
    )?;
    assert!(run_rev.succeeded, "{}", run_rev.printed);
    assert_eq!(
        run_rev.ran,
        vec!["first", "second", "other"],
        "{}",
        run_rev.printed
    );
    Ok(())
}

#[test]
fn unresolvable_base_fail_vs_full_run_and_explicit_no_base() -> TestResult {
    let fixture = Fixture::new()?;

    // Default (fail) policy fails pre-execution with no report
    let ctx_fail = fixture.write_context(
        "ctx-fail.json",
        &serde_json::json!({
            "version": "1",
            "provider": "external",
            "event": "push",
            "ref_name": "refs/heads/main",
            "sha": fixture.head,
            "base": {
                "kind": "sha",
                "sha": NONEXISTENT_SHA,
                "mode": "revision"
            }
        }),
    )?;
    let report_fail = fixture.directory.path().join("report-fail.json");
    let run_fail = fixture.run_ci(
        &[],
        &[
            "--context-file",
            ctx_fail.to_str().ok_or("non-utf8")?,
            "--report-output",
            report_fail.to_str().ok_or("non-utf8")?,
        ],
    )?;
    assert!(!run_fail.succeeded);
    assert_eq!(run_fail.ran, [] as [&str; 0]);
    assert!(!report_fail.exists());

    // full_run policy runs whole pipeline and records context.no_base
    let ctx_full = fixture.write_context(
        "ctx-full.json",
        &serde_json::json!({
            "version": "1",
            "provider": "external",
            "event": "push",
            "ref_name": "refs/heads/main",
            "sha": fixture.head,
            "base": {
                "kind": "sha",
                "sha": NONEXISTENT_SHA,
                "mode": "revision",
                "on_unresolvable": "full_run"
            }
        }),
    )?;
    let report_full = fixture.directory.path().join("report-full.json");
    let run_full = fixture.run_ci(
        &[],
        &[
            "--context-file",
            ctx_full.to_str().ok_or("non-utf8")?,
            "--report-output",
            report_full.to_str().ok_or("non-utf8")?,
        ],
    )?;
    assert!(run_full.succeeded, "{}", run_full.printed);
    assert_eq!(run_full.ran, TASKS, "{}", run_full.printed);
    let parsed_full = read_json(&report_full)?;
    let no_base_msg = parsed_full["context"]["no_base"]
        .as_str()
        .ok_or("expected context.no_base string")?;
    assert!(
        no_base_msg.starts_with(&format!("base {NONEXISTENT_SHA} could not be resolved:")),
        "{no_base_msg}"
    );
    assert_eq!(parsed_full["selection"], "executed");

    // Clear markers and test explicit no_base
    for task in TASKS {
        fs::remove_file(fixture.root().join(format!("{task}.ran")))?;
    }
    let ctx_no_base = fixture.write_context(
        "ctx-no-base.json",
        &serde_json::json!({
            "version": "1",
            "provider": "external",
            "event": "schedule",
            "ref_name": "refs/heads/main",
            "sha": fixture.head,
            "base": {
                "kind": "no_base",
                "reason": "nightly scheduled build"
            }
        }),
    )?;
    let report_nb = fixture.directory.path().join("report-nb.json");
    let run_nb = fixture.run_ci(
        &[],
        &[
            "--context-file",
            ctx_no_base.to_str().ok_or("non-utf8")?,
            "--report-output",
            report_nb.to_str().ok_or("non-utf8")?,
        ],
    )?;
    assert!(run_nb.succeeded, "{}", run_nb.printed);
    assert_eq!(run_nb.ran, TASKS, "{}", run_nb.printed);
    let parsed_nb = read_json(&report_nb)?;
    assert_eq!(parsed_nb["context"]["no_base"], "nightly scheduled build");
    assert!(parsed_nb["context"].get("base_sha").is_none());
    assert_eq!(parsed_nb["selection"], "executed");
    Ok(())
}

#[test]
fn explicit_zero_work_emits_no_affected_tasks_report_and_exits_zero() -> TestResult {
    let fixture = Fixture::new()?;
    // Commit a change that affects NO tasks
    fs::write(
        fixture.root().join("unrelated.txt"),
        "only unrelated changed",
    )?;
    let zero_head = test_git::commit_all(&fixture.root(), "unrelated change")?;

    let ctx = fixture.write_context(
        "ctx-zero.json",
        &serde_json::json!({
            "version": "1",
            "provider": "external",
            "event": "push",
            "ref_name": "refs/heads/main",
            "sha": zero_head,
            "base": {
                "kind": "sha",
                "sha": fixture.head,
                "mode": "revision"
            },
            "metadata": { "job": "zero-work-check" }
        }),
    )?;
    let report_path = fixture.directory.path().join("zero-report.json");
    let ctx_str = ctx.to_str().ok_or("non-utf8")?;
    let report_str = report_path.to_str().ok_or("non-utf8")?;

    let run = fixture.run_ci(
        &[],
        &["--context-file", ctx_str, "--report-output", report_str],
    )?;
    assert!(run.succeeded, "{}", run.printed);
    assert!(run.ran.is_empty(), "expected zero tasks: {:?}", run.ran);

    let report = read_json(&report_path)?;
    assert_eq!(report["schema_version"], "1");
    assert_eq!(report["project_name"], "fixture");
    assert_eq!(report["pipeline"], "default");
    assert_eq!(report["status"], "success");
    assert_eq!(report["selection"], "no_affected_tasks");
    assert_eq!(report["tasks"], serde_json::json!([]));
    assert_eq!(
        report["context"]["changed_files"],
        serde_json::json!(["unrelated.txt"])
    );
    assert!(report["context"].get("no_base").is_none());
    assert_eq!(report["context"]["base_sha"], fixture.head);
    assert_eq!(report["context"]["metadata"]["job"], "zero-work-check");

    #[cfg(unix)]
    {
        let (fd_run, fd_payload) =
            fixture.run_ci_with_pipe_report_fd(&[], &["--context-file", ctx_str])?;
        assert!(fd_run.succeeded, "{}", fd_run.printed);
        assert_eq!(fd_run.ran, [] as [&str; 0]);
        let fd_report: serde_json::Value = serde_json::from_str(&fd_payload)?;
        assert_eq!(fd_report["status"], "success");
        assert_eq!(fd_report["selection"], "no_affected_tasks");
        assert_eq!(fd_report["tasks"], serde_json::json!([]));
        assert_eq!(
            fd_report["context"]["changed_files"],
            serde_json::json!(["unrelated.txt"])
        );
    }
    Ok(())
}

#[test]
fn failed_task_still_writes_strict_report_before_nonzero_exit() -> TestResult {
    let failing_project = r#"package cuenv
name: "failing-fixture"
let _tasks = tasks
ci: pipelines: default: tasks: [_tasks.first, _tasks.second, _tasks.other]
tasks: {
	first: {hermetic: false, command: "sh", args: ["-c", "printf ran > first.ran"], inputs: ["first.txt"]}
	second: {hermetic: false, command: "sh", args: ["-c", "printf ran > second.ran; exit 7"], inputs: ["second.txt"]}
	other: {hermetic: false, command: "sh", args: ["-c", "printf ran > other.ran"], inputs: ["other.txt"]}
}
"#;
    let fixture = Fixture::with_project(failing_project)?;
    let ctx = fixture.write_context(
        "ctx-failing.json",
        &serde_json::json!({
            "version": "1",
            "provider": "external",
            "event": "push",
            "ref_name": "refs/heads/main",
            "sha": fixture.head,
            "base": {
                "kind": "sha",
                "sha": fixture.middle,
                "mode": "revision"
            }
        }),
    )?;
    let report_path = fixture.directory.path().join("failed-report.json");
    let ctx_str = ctx.to_str().ok_or("non-utf8")?;
    let report_str = report_path.to_str().ok_or("non-utf8")?;

    let run = fixture.run_ci(
        &[],
        &["--context-file", ctx_str, "--report-output", report_str],
    )?;
    assert!(!run.succeeded, "expected non-zero exit for failing task");
    assert_eq!(run.ran, vec!["second"]);
    assert!(
        report_path.exists(),
        "failed pipeline must still write strict report before exiting non-zero"
    );

    let report = read_json(&report_path)?;
    assert_eq!(report["schema_version"], "1");
    assert_eq!(report["project_name"], "failing-fixture");
    assert_eq!(report["status"], "failed");
    assert_eq!(report["selection"], "executed");
    let tasks = report["tasks"].as_array().ok_or("tasks must be an array")?;
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0]["name"], "second");
    assert_eq!(tasks[0]["status"], "failed");
    Ok(())
}

#[test]
fn strict_report_write_failures_and_pre_exec_missing_pipeline_fail_closed() -> TestResult {
    let fixture = Fixture::new()?;
    let ctx = fixture.write_context(
        "ctx.json",
        &serde_json::json!({
            "version": "1",
            "provider": "external",
            "event": "push",
            "ref_name": "refs/heads/main",
            "sha": fixture.head,
            "base": {
                "kind": "sha",
                "sha": fixture.middle,
                "mode": "revision"
            }
        }),
    )?;
    let ctx_str = ctx.to_str().ok_or("non-utf8")?;

    // Missing pipeline exits non-zero and writes no report
    let missing_pipe_report = fixture.directory.path().join("missing-pipe.json");
    let run_missing = fixture.run_ci(
        &[],
        &[
            "--context-file",
            ctx_str,
            "--pipeline",
            "no-such-pipeline",
            "--report-output",
            missing_pipe_report.to_str().ok_or("non-utf8")?,
        ],
    )?;
    assert!(!run_missing.succeeded);
    assert!(!missing_pipe_report.exists());

    // Unwritable report path (nonexistent parent directory) fails the command strictly
    let unwritable = fixture
        .directory
        .path()
        .join("no-such-dir")
        .join("report.json");
    let run_unwritable = fixture.run_ci(
        &[],
        &[
            "--context-file",
            ctx_str,
            "--report-output",
            unwritable.to_str().ok_or("non-utf8")?,
        ],
    )?;
    assert!(
        !run_unwritable.succeeded,
        "unwritable strict report path must fail the command"
    );

    // Symlink report destination is refused without clobbering target
    #[cfg(unix)]
    {
        let target = fixture.directory.path().join("protected.json");
        fs::write(&target, "keep-me")?;
        let symlink = fixture.directory.path().join("symlink-report.json");
        std::os::unix::fs::symlink(&target, &symlink)?;
        let run_symlink = fixture.run_ci(
            &[],
            &[
                "--context-file",
                ctx_str,
                "--report-output",
                symlink.to_str().ok_or("non-utf8")?,
            ],
        )?;
        assert!(
            !run_symlink.succeeded,
            "symlink destination must be refused"
        );
        assert_eq!(fs::read_to_string(&target)?, "keep-me");
    }

    // Closed FD fails strictly
    #[cfg(unix)]
    {
        let run_closed_fd =
            fixture.run_ci(&[], &["--context-file", ctx_str, "--report-fd", "99"])?;
        assert!(!run_closed_fd.succeeded, "closed --report-fd must fail");
    }

    // Bad context file fails pre-execution and writes no report
    let bad_ctx = fixture.write_context(
        "ctx-bad.json",
        &serde_json::json!({
            "version": "1",
            "provider": "current",
            "event": "push",
            "ref_name": "refs/heads/main",
            "sha": fixture.head,
            "base": { "kind": "no_base", "reason": "manual" }
        }),
    )?;
    let bad_ctx_report = fixture.directory.path().join("bad-ctx-report.json");
    let run_bad_ctx = fixture.run_ci(
        &[],
        &[
            "--context-file",
            bad_ctx.to_str().ok_or("non-utf8")?,
            "--report-output",
            bad_ctx_report.to_str().ok_or("non-utf8")?,
        ],
    )?;
    assert!(!run_bad_ctx.succeeded);
    assert!(!bad_ctx_report.exists());
    Ok(())
}

#[test]
fn strict_report_rejects_multi_project_scope_without_path_filter() -> TestResult {
    let directory = tempfile::tempdir()?;
    let root = directory.path().join("checkout");
    fs::create_dir_all(root.join("cue.mod"))?;
    fs::write(root.join("cue.mod/module.cue"), MODULE)?;
    for name in ["proj-a", "proj-b"] {
        let dir = root.join(name);
        fs::create_dir_all(&dir)?;
        fs::write(
            dir.join("env.cue"),
            format!(
                r#"package cuenv
name: "{name}"
let _tasks = tasks
ci: pipelines: default: tasks: [_tasks.build]
tasks: build: {{hermetic: false, command: "sh", args: ["-c", "printf ran > build.ran"], inputs: ["src.txt"]}}
"#
            ),
        )?;
        fs::write(dir.join("src.txt"), "v1")?;
    }
    test_git::init_repository(&root)?;
    let base = test_git::commit_all(&root, "base")?;
    fs::write(root.join("proj-a/src.txt"), "v2")?;
    let head = test_git::commit_all(&root, "touch proj-a")?;

    let ctx_path = directory.path().join("ctx.json");
    fs::write(
        &ctx_path,
        serde_json::to_vec_pretty(&serde_json::json!({
            "version": "1",
            "provider": "external",
            "event": "push",
            "ref_name": "refs/heads/main",
            "sha": head,
            "base": {
                "kind": "sha",
                "sha": base,
                "mode": "revision"
            }
        }))?,
    )?;
    let report_path = directory.path().join("multi-report.json");

    let mut command = Command::new(env!("CARGO_BIN_EXE_cuenv"));
    command
        .current_dir(&root)
        .env("CUENV_STATE_DIR", directory.path().join("state"))
        .env("CUENV_CACHE_DIR", directory.path().join("cache"))
        .args([
            "ci",
            "--context-file",
            ctx_path.to_str().ok_or("non-utf8")?,
            "--report-output",
            report_path.to_str().ok_or("non-utf8")?,
        ]);
    let output = command.output()?;
    assert!(
        !output.status.success(),
        "strict report must reject multi-project scope: {}",
        text(&output)
    );
    assert!(
        !report_path.exists(),
        "multi-project scope error must not write a report"
    );
    assert!(
        !root.join("proj-a/build.ran").exists(),
        "tasks must not run when strict scope check fails"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn report_fd_is_cloexec_and_non_dumpable_so_child_tasks_cannot_access_it() -> TestResult {
    use std::io::Read;
    use std::os::fd::{AsRawFd, BorrowedFd};
    use std::os::unix::process::CommandExt;

    let (mut reader, writer) = std::io::pipe()?;
    let raw_write_fd = writer.as_raw_fd();

    // Task probes BOTH direct inherited FD access (blocked by FD_CLOEXEC)
    // and Linux /proc/$PPID/fd/<N> access (blocked by PR_SET_DUMPABLE=0 when non-root).
    let probe_script = format!(
        "if (printf 'spoof-fd' >&{fd}) 2>/dev/null; then \
            echo 'DIRECT_FD_ACCESSIBLE' > probe.out; exit 10; \
         fi; \
         if [ \"$(uname -s)\" = \"Linux\" ] && [ \"$(id -u)\" != \"0\" ]; then \
            if (printf 'spoof-proc' > \"/proc/$PPID/fd/{fd}\") 2>/dev/null; then \
                echo 'PROC_FD_ACCESSIBLE' > probe.out; exit 11; \
            fi; \
         fi; \
         echo 'BLOCKED' > probe.out",
        fd = raw_write_fd
    );
    let project = format!(
        r#"package cuenv
name: "fd-hardening"
let _tasks = tasks
ci: pipelines: default: tasks: [_tasks.first, _tasks.second, _tasks.other]
tasks: {{
	first: {{hermetic: false, command: "sh", args: ["-c", "printf ran > first.ran"], inputs: ["first.txt"]}}
	second: {{hermetic: false, command: "sh", args: ["-c", {script:?}], inputs: ["second.txt"]}}
	other: {{hermetic: false, command: "sh", args: ["-c", "printf ran > other.ran"], inputs: ["other.txt"]}}
}}
"#,
        script = probe_script
    );

    let fixture = Fixture::with_project(&project)?;
    let ctx = fixture.write_context(
        "ctx-fd.json",
        &serde_json::json!({
            "version": "1",
            "provider": "trusted-launcher",
            "event": "push",
            "ref_name": "refs/heads/main",
            "sha": fixture.head,
            "base": {
                "kind": "sha",
                "sha": fixture.middle,
                "mode": "revision"
            }
        }),
    )?;
    let ctx_str = ctx.to_str().ok_or("non-utf8")?;
    let fd_arg = raw_write_fd.to_string();

    let mut command =
        fixture.base_command(&[], &["--context-file", ctx_str, "--report-fd", &fd_arg]);
    command.stdout(std::process::Stdio::piped());
    command.stderr(std::process::Stdio::piped());

    #[expect(
        unsafe_code,
        reason = "pre_exec clears FD_CLOEXEC so cuenv inherits the pipe write end and must harden it itself"
    )]
    // SAFETY: Async-signal-safe fcntl via rustix on the open pipe FD.
    unsafe {
        command.pre_exec(move || {
            let borrowed = BorrowedFd::borrow_raw(raw_write_fd);
            rustix::io::fcntl_setfd(borrowed, rustix::io::FdFlags::empty())
                .map_err(std::io::Error::from)
        });
    }

    let child = command.spawn()?;
    drop(writer);

    let mut payload = String::new();
    reader.read_to_string(&mut payload)?;
    let output = child.wait_with_output()?;
    let printed = text(&output);

    assert!(output.status.success(), "{printed}");
    assert_eq!(
        fs::read_to_string(fixture.root().join("probe.out"))?.trim(),
        "BLOCKED",
        "{printed}"
    );
    assert!(
        !payload.contains("spoof"),
        "pipe must not contain spoofed bytes: {payload}"
    );
    let report: serde_json::Value = serde_json::from_str(&payload)?;
    assert_eq!(report["schema_version"], "1");
    assert_eq!(report["project_name"], "fd-hardening");
    assert_eq!(report["status"], "success");
    assert_eq!(report["selection"], "executed");
    assert_eq!(report["context"]["provider"], "trusted-launcher");
    Ok(())
}

#[cfg(unix)]
#[test]
fn events_fd_streams_the_planned_graph_each_task_and_the_end_of_the_run() -> TestResult {
    let fixture = Fixture::new()?;
    let ctx = fixture.write_context(
        "ctx.json",
        &serde_json::json!({
            "version": "1",
            "provider": "external-orchestrator",
            "event": "push",
            "ref_name": "refs/heads/main",
            "sha": fixture.head,
            "base": {"kind": "sha", "sha": fixture.middle, "mode": "revision"}
        }),
    )?;
    let ctx_str = ctx.to_str().ok_or("non-utf8 context path")?;
    let (run, stream) =
        fixture.run_ci_with_pipe_fd("--events-fd", &[], &["--context-file", ctx_str])?;
    assert!(run.succeeded, "{}", run.printed);
    assert_eq!(run.ran, vec!["second"], "{}", run.printed);

    let events: Vec<serde_json::Value> = stream
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    let named = |kind: &str, event: &str| {
        events
            .iter()
            .filter(|e| e["category"]["type"] == kind && e["category"]["data"]["event"] == event)
            .map(|e| e["category"]["data"]["data"].clone())
            .collect::<Vec<_>>()
    };

    let planned = named("Ci", "PipelinePlanned");
    assert_eq!(planned.len(), 1, "{stream}");
    assert_eq!(planned[0]["pipeline"], "default");
    assert_eq!(
        planned[0]["tasks"],
        serde_json::json!([{"name": "second", "selected": true}])
    );

    let reads = named("Ci", "PipelineReads");
    assert_eq!(reads.len(), 1, "{stream}");
    assert_eq!(reads[0]["pipeline"], "default");
    assert_eq!(reads[0]["manifest"]["format"], 1);
    assert_eq!(
        reads[0]["manifest"]["cuenv_version"],
        env!("CARGO_PKG_VERSION")
    );
    let paths = reads[0]["manifest"]["paths"]
        .as_array()
        .ok_or("no paths in the manifest")?;
    assert!(paths.iter().any(|path| path == "cue.mod/**"), "{stream}");

    assert!(
        named("Task", "Started")
            .iter()
            .any(|e| e["name"] == "second"),
        "{stream}"
    );
    assert!(
        named("Task", "Completed")
            .iter()
            .any(|e| e["name"] == "second" && e["success"] == true),
        "{stream}"
    );
    assert_eq!(named("Ci", "PipelineFinished").len(), 1, "{stream}");
    let last = events.last().ok_or("no events")?;
    assert_eq!(last["category"]["data"]["event"], "RunFinished", "{stream}");
    assert_eq!(last["category"]["data"]["data"]["success"], true);
    Ok(())
}

#[cfg(unix)]
#[test]
fn events_fd_refuses_a_standard_or_closed_descriptor() -> TestResult {
    let fixture = Fixture::new()?;
    for fd in ["1", "99"] {
        let run = fixture.run_ci(&[], &["--events-fd", fd])?;
        assert!(
            !run.succeeded,
            "--events-fd {fd} must fail: {}",
            run.printed
        );
        assert!(run.printed.contains("--events-fd"), "{}", run.printed);
        assert!(run.ran.is_empty(), "{}", run.printed);
    }
    Ok(())
}
