//! Conformance test suite, `txtar` archive harness, Go `cue` differential
//! oracle, and Criterion benchmark drivers for `rescue`.

pub mod baseline;
pub mod oracle;
pub mod rescue_runner;
pub mod runner;
pub mod txtar;

pub use baseline::{
    BaselineError, BaselineReport, BaselineTarget, CommandOutcome, PackageBaseline, RepoBaseline,
};
pub use oracle::{DiffKind, DiffOracle, DiffResult, GoCueOracle, json_diff};
pub use rescue_runner::{RescueBinaryRunner, RescueEvalRunner, all_baseline_export_cases};
pub use runner::{
    CaseOutcome, CaseSource, ConformanceError, CueCommand, RescueStubRunner, SuiteCaseResult,
    SuiteReport, TestCaseInput, TestCaseRunner, run_suite_parallel,
};
pub use txtar::{TxtarArchive, TxtarDirectives, TxtarError, TxtarFile, load_txtar_dir};
