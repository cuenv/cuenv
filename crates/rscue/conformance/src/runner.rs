//! Conformance test runner traits, outcome types, and parallel suite execution.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use rayon::prelude::*;
use rscue_core::diag::Diagnostic;
use rscue_core::vfs::{FileSystem, MemoryFileSystem, OsFileSystem};
use thiserror::Error;

use crate::txtar::TxtarArchive;

/// CUE evaluation command or mode being tested.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum CueCommand {
    /// The export json variant.
    ExportJson,
    /// The export yaml variant.
    ExportYaml,
    /// The eval variant.
    Eval,
    /// The vet variant.
    Vet,
    /// The parse variant.
    Parse,
}

impl CueCommand {
    /// Returns the official Go `cue` CLI subcommand and flags for this mode.
    #[must_use]
    #[expect(
        clippy::match_same_arms,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    pub fn cue_cli_args(self) -> &'static [&'static str] {
        match self {
            Self::ExportJson => &["export", "--out", "json"],
            Self::ExportYaml => &["export", "--out", "yaml"],
            Self::Eval => &["eval"],
            Self::Vet => &["vet"],
            Self::Parse => &["eval"],
        }
    }
}

/// Source input for a conformance test case.
#[derive(Clone, Debug)]
pub enum CaseSource {
    /// On-disk CUE module / working directory and package or file target.
    DiskTarget {
        /// The work dir.
        work_dir: PathBuf,
        /// The target.
        target: String,
    },
    /// In-memory `txtar` archive evaluated in an isolated [`MemoryFileSystem`].
    Txtar {
        /// The name.
        name: String,
        /// The archive.
        archive: TxtarArchive,
        /// The section.
        section: String,
    },
    /// Inline CUE source snippets keyed by relative path.
    InlineFiles {
        /// The name.
        name: String,
        /// The files.
        files: Vec<(String, String)>,
        /// The target.
        target: String,
    },
}

/// Complete specification of a conformance test case.
#[derive(Clone, Debug)]
pub struct TestCaseInput {
    /// The id.
    pub id: String,
    /// The command.
    pub command: CueCommand,
    /// The source.
    pub source: CaseSource,
    /// The extra args.
    pub extra_args: Vec<String>,
    /// The include tests.
    pub include_tests: bool,
}

/// Arguments for [`disk`].
pub struct TestCaseInputDiskArgs<Impl0: Into<String>, Impl1: Into<PathBuf>, Impl2: Into<String>> {
    /// The `id` argument.
    pub id: Impl0,
    /// The `work_dir` argument.
    pub work_dir: Impl1,
    /// The `target` argument.
    pub target: Impl2,
    /// The `command` argument.
    pub command: CueCommand,
}

/// Arguments for [`txtar`].
pub struct TestCaseInputTxtarArgs<Impl0: Into<String>, Impl1: Into<String>> {
    /// The `id` argument.
    pub id: Impl0,
    /// The `archive` argument.
    pub archive: TxtarArchive,
    /// The `section` argument.
    pub section: Impl1,
    /// The `command` argument.
    pub command: CueCommand,
}

impl TestCaseInput {
    /// Creates a disk-backed conformance case targeting `target` inside `work_dir`.
    pub fn disk(
        TestCaseInputDiskArgs {
            id,
            work_dir,
            target,
            command,
        }: TestCaseInputDiskArgs<impl Into<String>, impl Into<PathBuf>, impl Into<String>>,
    ) -> Self {
        Self {
            id: id.into(),
            command,
            source: CaseSource::DiskTarget {
                work_dir: work_dir.into(),
                target: target.into(),
            },
            extra_args: Vec::new(),
            include_tests: false,
        }
    }

    /// Creates a conformance case backed by a [`TxtarArchive`].
    pub fn txtar(
        TestCaseInputTxtarArgs {
            id,
            archive,
            section,
            command,
        }: TestCaseInputTxtarArgs<impl Into<String>, impl Into<String>>,
    ) -> Self {
        let id = id.into();
        Self {
            id: id.clone(),
            command,
            source: CaseSource::Txtar {
                name: id,
                archive,
                section: section.into(),
            },
            extra_args: Vec::new(),
            include_tests: false,
        }
    }

    /// Materializes inline/txtar inputs into a [`MemoryFileSystem`] rooted at `/case`.
    #[must_use]
    pub fn materialize_vfs(&self) -> Option<(MemoryFileSystem, PathBuf)> {
        let fs = MemoryFileSystem::new();
        let root = PathBuf::from("/case");
        match &self.source {
            CaseSource::DiskTarget { .. } => None,
            CaseSource::Txtar { archive, .. } => {
                archive.materialize_into_vfs(&root, &fs);
                Some((fs, root))
            }
            CaseSource::InlineFiles { files, .. } => {
                fs.add_dir(&root);
                for (rel, body) in files {
                    fs.add_file(root.join(rel), body.as_bytes());
                }
                Some((fs, root))
            }
        }
    }
}

/// Outcome produced by executing a single conformance test case.
#[derive(Clone, Debug, PartialEq)]
pub struct CaseOutcome {
    /// The passed.
    pub passed: bool,
    /// The skipped.
    pub skipped: bool,
    /// The exit code.
    pub exit_code: i32,
    /// The stdout.
    pub stdout: String,
    /// The stderr.
    pub stderr: String,
    /// The elapsed ms.
    pub elapsed_ms: f64,
    /// The diagnostics.
    pub diagnostics: Vec<Diagnostic>,
    /// The failure reason.
    pub failure_reason: Option<String>,
}

impl CaseOutcome {
    /// Constructs a passing outcome.
    pub fn ok(stdout: impl Into<String>, elapsed_ms: f64) -> Self {
        Self {
            passed: true,
            skipped: false,
            exit_code: 0,
            stdout: stdout.into(),
            stderr: String::new(),
            elapsed_ms,
            diagnostics: Vec::new(),
            failure_reason: None,
        }
    }

    /// Constructs a skipped outcome.
    pub fn skipped(reason: impl Into<String>) -> Self {
        Self {
            passed: true,
            skipped: true,
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
            elapsed_ms: 0.0,
            diagnostics: Vec::new(),
            failure_reason: Some(reason.into()),
        }
    }
}

/// Errors emitted by [`TestCaseRunner`] or [`crate::oracle::DiffOracle`] implementations.
#[derive(Debug, Error)]
pub enum ConformanceError {
    #[error("runner '{runner}' could not execute case '{case_id}': {message}")]
    /// The execution variant.
    Execution {
        /// The runner.
        runner: String,
        /// The case id.
        case_id: String,
        /// The message.
        message: String,
    },
    #[error("I/O error during conformance execution: {0}")]
    /// The io variant.
    Io(#[from] std::io::Error),
    #[error("VFS error: {0}")]
    /// The vfs variant.
    Vfs(#[from] rscue_core::vfs::VfsError),
}

/// Trait implemented by any CUE evaluator/runner under conformance testing.
///
/// Designed for static dispatch (`<R: TestCaseRunner>`) in hot test loops.
pub trait TestCaseRunner {
    /// Human-readable identifier of this runner (e.g. `"go-cue"`, `"rscue"`).
    fn name(&self) -> &str;

    /// Executes a single [`TestCaseInput`].
    ///
    /// # Errors
    ///
    /// Returns an error if run case fails.
    fn run_case(&self, case: &TestCaseInput) -> Result<CaseOutcome, ConformanceError>;

    /// Executes a [`TxtarArchive`] checking/producing golden section `section`.
    ///
    /// # Errors
    ///
    /// Returns an error if run txtar fails.
    fn run_txtar(
        &self,
        id: &str,
        archive: &TxtarArchive,
        section: &str,
    ) -> Result<CaseOutcome, ConformanceError> {
        if archive.directives.is_skipped_for(self.name()) {
            return Ok(CaseOutcome::skipped(format!(
                "archive skipped for {}",
                self.name()
            )));
        }
        let cmd = match section {
            "json" | "out/json" | "export" | "out/export" => CueCommand::ExportJson,
            "yaml" | "out/yaml" => CueCommand::ExportYaml,
            "compile" | "out/compile" => CueCommand::Parse,
            _ => CueCommand::Eval,
        };
        let case = TestCaseInput::txtar(TestCaseInputTxtarArgs {
            id,
            archive: archive.clone(),
            section,
            command: cmd,
        });
        self.run_case(&case)
    }

    /// Helper verifying filesystem access via `rscue_core::vfs::FileSystem`.
    fn count_cue_files<F: FileSystem>(&self, fs: &F, dir: &Path) -> usize {
        fs.read_dir(dir).map_or(0, |entries| {
            entries
                .into_iter()
                .filter(|e| {
                    e.is_file
                        && std::path::Path::new(&e.file_name)
                            .extension()
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("cue"))
                })
                .count()
        })
    }
}

/// Per-case summary recorded in [`SuiteReport`].
#[derive(Clone, Debug)]
pub struct SuiteCaseResult {
    /// The id.
    pub id: String,
    /// The outcome.
    pub outcome: CaseOutcome,
}

/// Aggregated report for a suite of conformance test cases.
#[derive(Clone, Debug, Default)]
pub struct SuiteReport {
    /// The runner name.
    pub runner_name: String,
    /// The total.
    pub total: usize,
    /// The passed.
    pub passed: usize,
    /// The failed.
    pub failed: usize,
    /// The skipped.
    pub skipped: usize,
    /// The total elapsed ms.
    pub total_elapsed_ms: f64,
    /// The results.
    pub results: Vec<SuiteCaseResult>,
}

/// Executes `cases` in parallel across CPU cores using `rayon` and static dispatch.
///
/// # Errors
///
/// Returns an error if run suite parallel fails.
pub fn run_suite_parallel<R: TestCaseRunner + Sync>(
    runner: &R,
    cases: &[TestCaseInput],
) -> Result<SuiteReport, ConformanceError> {
    let t0 = Instant::now();
    let per_case: Vec<SuiteCaseResult> = cases
        .par_iter()
        .map(|case| {
            let outcome = runner.run_case(case)?;
            Ok(SuiteCaseResult {
                id: case.id.clone(),
                outcome,
            })
        })
        .collect::<Result<Vec<_>, ConformanceError>>()?;

    let mut report = SuiteReport {
        runner_name: runner.name().to_string(),
        total: per_case.len(),
        total_elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
        ..Default::default()
    };
    for res in &per_case {
        if res.outcome.skipped {
            report.skipped += 1;
        } else if res.outcome.passed {
            report.passed += 1;
        } else {
            report.failed += 1;
        }
    }
    report.results = per_case;
    Ok(report)
}

/// Placeholder [`TestCaseRunner`] for `rscue` until Wave 2–4 crates (`rscue-hir` &
/// `rscue-evaluator`) are wired in. Verifies VFS / disk readability via `rscue_core::vfs`.
#[derive(Copy, Clone, Debug, Default)]
pub struct RscueStubRunner;

impl TestCaseRunner for RscueStubRunner {
    fn name(&self) -> &str {
        "rscue-stub"
    }

    fn run_case(&self, case: &TestCaseInput) -> Result<CaseOutcome, ConformanceError> {
        let t0 = Instant::now();
        let file_count = match &case.source {
            CaseSource::DiskTarget { work_dir, .. } => {
                self.count_cue_files(&OsFileSystem, work_dir)
            }
            _ => {
                if let Some((vfs, root)) = case.materialize_vfs() {
                    self.count_cue_files(&vfs, &root)
                } else {
                    0
                }
            }
        };
        Ok(CaseOutcome {
            passed: false,
            skipped: true,
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
            elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
            diagnostics: Vec::new(),
            failure_reason: Some(format!(
                "rscue evaluator not yet wired (discovered {file_count} top-level .cue files)"
            )),
        })
    }
}

/// Result of executing a child CLI process with an optional wall-clock timeout.
#[derive(Clone, Debug)]
pub(crate) struct ChildExecResult {
    pub exit_code: i32,
    pub passed: bool,
    pub stdout: String,
    pub stderr: String,
    pub elapsed_ms: f64,
    pub timed_out: bool,
}

/// Executes `cmd`, draining stdout/stderr asynchronously and killing the child if `timeout` elapses.
pub(crate) fn exec_command_with_timeout(
    cmd: &mut Command,
    timeout: Option<Duration>,
) -> Result<ChildExecResult, ConformanceError> {
    let Some(limit) = timeout else {
        let t0 = Instant::now();
        let output = cmd.output()?;
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        return Ok(ChildExecResult {
            exit_code: output.status.code().unwrap_or(-1),
            passed: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            elapsed_ms,
            timed_out: false,
        });
    };

    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let t0 = Instant::now();
    let mut child = cmd.spawn()?;
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();

    std::thread::scope(|scope| {
        let out_handle = scope.spawn(move || {
            let mut buf = Vec::new();
            if let Some(ref mut pipe) = stdout_pipe {
                let _ = pipe.read_to_end(&mut buf);
            }
            buf
        });
        let err_handle = scope.spawn(move || {
            let mut buf = Vec::new();
            if let Some(ref mut pipe) = stderr_pipe {
                let _ = pipe.read_to_end(&mut buf);
            }
            buf
        });

        let wait_res: Result<(i32, bool, bool, f64), std::io::Error> = loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
                    break Ok((
                        status.code().unwrap_or(-1),
                        status.success(),
                        false,
                        elapsed_ms,
                    ));
                }
                Ok(None) => {
                    let elapsed = t0.elapsed();
                    if elapsed >= limit {
                        let _ = child.kill();
                        let _ = child.wait();
                        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
                        break Ok((-1, false, true, elapsed_ms));
                    }
                    let remaining = limit.saturating_sub(elapsed);
                    let step = if elapsed < Duration::from_millis(20) {
                        Duration::from_micros(250)
                    } else if elapsed < Duration::from_millis(100) {
                        Duration::from_millis(1)
                    } else {
                        Duration::from_millis(5)
                    };
                    std::thread::sleep(step.min(remaining));
                }
                Err(err) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(err);
                }
            }
        };

        let out_bytes = out_handle.join().unwrap_or_default();
        let err_bytes = err_handle.join().unwrap_or_default();
        let (exit_code, passed, timed_out, elapsed_ms) = wait_res?;

        Ok(ChildExecResult {
            exit_code,
            passed,
            stdout: String::from_utf8_lossy(&out_bytes).into_owned(),
            stderr: String::from_utf8_lossy(&err_bytes).into_owned(),
            elapsed_ms,
            timed_out,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockEchoRunner;

    impl TestCaseRunner for MockEchoRunner {
        fn name(&self) -> &str {
            "mock-echo"
        }

        fn run_case(&self, case: &TestCaseInput) -> Result<CaseOutcome, ConformanceError> {
            let count = match &case.source {
                CaseSource::DiskTarget { work_dir, .. } => {
                    self.count_cue_files(&OsFileSystem, work_dir)
                }
                _ => case
                    .materialize_vfs()
                    .map_or(0, |(fs, root)| self.count_cue_files(&fs, &root)),
            };
            Ok(CaseOutcome::ok(format!("files={count}"), 0.1))
        }
    }

    #[test]
    fn parallel_suite_execution_and_skip_directives() {
        let arc_ok = TxtarArchive::parse("-- in.cue --\na: 1\n-- out/eval --\na: 1\n");
        let arc_skip = TxtarArchive::parse("#skip-mock-echo\n-- in.cue --\na: 1\n");

        let runner = MockEchoRunner;
        assert!(
            runner
                .run_txtar("skip_case", &arc_skip, "out/eval")
                .unwrap()
                .skipped
        );

        let cases = vec![
            TestCaseInput::txtar(TestCaseInputTxtarArgs {
                id: "c1",
                archive: arc_ok.clone(),
                section: "out/eval",
                command: CueCommand::Eval,
            }),
            TestCaseInput::txtar(TestCaseInputTxtarArgs {
                id: "c2",
                archive: arc_ok,
                section: "out/eval",
                command: CueCommand::Eval,
            }),
        ];
        let report = run_suite_parallel(&runner, &cases).unwrap();
        assert_eq!(report.total, 2);
        assert_eq!(report.passed, 2);
        assert_eq!(report.failed, 0);
        assert_eq!(report.results[0].outcome.stdout, "files=1");
    }

    #[test]
    fn child_exec_respects_timeout_and_captures_fast_output() {
        let mut fast = Command::new("sh");
        fast.args(["-c", "printf ok"]);
        let ok = exec_command_with_timeout(&mut fast, Some(Duration::from_secs(2))).unwrap();
        assert!(ok.passed);
        assert!(!ok.timed_out);
        assert_eq!(ok.stdout, "ok");

        let mut slow = Command::new("sh");
        slow.args(["-c", "sleep 2"]);
        let timed = exec_command_with_timeout(&mut slow, Some(Duration::from_millis(60))).unwrap();
        assert!(!timed.passed);
        assert!(timed.timed_out);
        assert!(timed.elapsed_ms >= 50.0);
    }
}
