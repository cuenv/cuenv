//! Conformance test suite, `txtar` archive harness, Go `cue` differential
//! oracle, and Criterion benchmark drivers for `rscue`.

pub mod baseline;
mod cli_runner;
pub mod oracle;
pub mod perf_issues;
pub mod rscue_runner;
pub mod runner;
pub mod txtar;

pub use baseline::{
    BaselineError, BaselineReport, BaselineTarget, CommandOutcome, PackageBaseline, RepoBaseline,
};
pub use oracle::{DiffKind, DiffOracle, DiffResult, GoCueOracle, json_diff};
pub use perf_issues::{
    ISSUE_4512_CHAIN_DEPTHS, ISSUE_4512_UNION_DEPTHS, ISSUE_4513_ORDER_DEPTHS,
    ISSUE_4540_DEPTHS, Issue4512EmbeddedScenario, Issue4512FanInScenario, Issue4512UnionScenario,
    Issue4513OrderScenario, Issue4540InlineUnionScenario, Issue4548Case, Issue4548CaseResult,
    Issue4548LetConflictSuite, PerfScenario, ScalingMeasurement, ScalingRunner,
    format_measurement_cell, format_scaling_table, measure_curve_with_cutoff,
    measure_depth_median, verify_export_parity_at_depth,
};
pub use rscue_runner::{RscueBinaryRunner, RscueEvalRunner, all_baseline_export_cases};
pub use runner::{
    CaseOutcome, CaseSource, ConformanceError, CueCommand, RscueStubRunner, SuiteCaseResult,
    SuiteReport, TestCaseInput, TestCaseRunner, run_suite_parallel,
};
pub use txtar::{TxtarArchive, TxtarDirectives, TxtarError, TxtarFile, load_txtar_dir};
