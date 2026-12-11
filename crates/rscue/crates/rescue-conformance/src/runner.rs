//! Conformance test runner traits, outcome types, and parallel suite execution.

use std::path::{Path, PathBuf};
use std::time::Instant;

use rayon::prelude::*;
use rescue_core::diag::Diagnostic;
use rescue_core::vfs::{FileSystem, MemoryFileSystem, OsFileSystem};
use thiserror::Error;

use crate::txtar::TxtarArchive;

/// CUE evaluation command or mode being tested.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum CueCommand {
    ExportJson,
    ExportYaml,
    Eval,
    Vet,
    Parse,
}

impl CueCommand {
    /// Returns the official Go `cue` CLI subcommand and flags for this mode.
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
    DiskTarget { work_dir: PathBuf, target: String },
    /// In-memory `txtar` archive evaluated in an isolated [`MemoryFileSystem`].
    Txtar {
        name: String,
        archive: TxtarArchive,
        section: String,
    },
    /// Inline CUE source snippets keyed by relative path.
    InlineFiles {
        name: String,
        files: Vec<(String, String)>,
        target: String,
    },
}

/// Complete specification of a conformance test case.
#[derive(Clone, Debug)]
pub struct TestCaseInput {
    pub id: String,
    pub command: CueCommand,
    pub source: CaseSource,
    pub extra_args: Vec<String>,
    pub include_tests: bool,
}

impl TestCaseInput {
    /// Creates a disk-backed conformance case targeting `target` inside `work_dir`.
    pub fn disk(
        id: impl Into<String>,
        work_dir: impl Into<PathBuf>,
        target: impl Into<String>,
        command: CueCommand,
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
        id: impl Into<String>,
        archive: TxtarArchive,
        section: impl Into<String>,
        command: CueCommand,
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
    pub passed: bool,
    pub skipped: bool,
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub elapsed_ms: f64,
    pub diagnostics: Vec<Diagnostic>,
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
    Execution {
        runner: String,
        case_id: String,
        message: String,
    },
    #[error("I/O error during conformance execution: {0}")]
    Io(#[from] std::io::Error),
    #[error("VFS error: {0}")]
    Vfs(#[from] rescue_core::vfs::VfsError),
}

/// Trait implemented by any CUE evaluator/runner under conformance testing.
///
/// Designed for static dispatch (`<R: TestCaseRunner>`) in hot test loops.
pub trait TestCaseRunner {
    /// Human-readable identifier of this runner (e.g. `"go-cue"`, `"rescue"`).
    fn name(&self) -> &str;

    /// Executes a single [`TestCaseInput`].
    fn run_case(&self, case: &TestCaseInput) -> Result<CaseOutcome, ConformanceError>;

    /// Executes a [`TxtarArchive`] checking/producing golden section `section`.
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
        let case = TestCaseInput::txtar(id, archive.clone(), section, cmd);
        self.run_case(&case)
    }

    /// Helper verifying filesystem access via `rescue_core::vfs::FileSystem`.
    fn count_cue_files<F: FileSystem>(&self, fs: &F, dir: &Path) -> usize {
        fs.read_dir(dir)
            .map(|entries| {
                entries
                    .into_iter()
                    .filter(|e| e.is_file && e.file_name.ends_with(".cue"))
                    .count()
            })
            .unwrap_or(0)
    }
}

/// Per-case summary recorded in [`SuiteReport`].
#[derive(Clone, Debug)]
pub struct SuiteCaseResult {
    pub id: String,
    pub outcome: CaseOutcome,
}

/// Aggregated report for a suite of conformance test cases.
#[derive(Clone, Debug, Default)]
pub struct SuiteReport {
    pub runner_name: String,
    pub total: usize,
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
    pub total_elapsed_ms: f64,
    pub results: Vec<SuiteCaseResult>,
}

/// Executes `cases` in parallel across CPU cores using `rayon` and static dispatch.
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

/// Placeholder [`TestCaseRunner`] for `rescue` until Wave 2–4 crates (`rescue-hir` &
/// `rescue-eval`) are wired in. Verifies VFS / disk readability via `rescue_core::vfs`.
#[derive(Copy, Clone, Debug, Default)]
pub struct RescueStubRunner;

impl TestCaseRunner for RescueStubRunner {
    fn name(&self) -> &str {
        "rescue-stub"
    }

    fn run_case(&self, case: &TestCaseInput) -> Result<CaseOutcome, ConformanceError> {
        let t0 = Instant::now();
        let file_count = match &case.source {
            CaseSource::DiskTarget { work_dir, .. } => self.count_cue_files(&OsFileSystem, work_dir),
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
                "rescue evaluator not yet wired (discovered {file_count} top-level .cue files)"
            )),
        })
    }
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
                    .map(|(fs, root)| self.count_cue_files(&fs, &root))
                    .unwrap_or(0),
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
            TestCaseInput::txtar("c1", arc_ok.clone(), "out/eval", CueCommand::Eval),
            TestCaseInput::txtar("c2", arc_ok, "out/eval", CueCommand::Eval),
        ];
        let report = run_suite_parallel(&runner, &cases).unwrap();
        assert_eq!(report.total, 2);
        assert_eq!(report.passed, 2);
        assert_eq!(report.failed, 0);
        assert_eq!(report.results[0].outcome.stdout, "files=1");
    }
}
