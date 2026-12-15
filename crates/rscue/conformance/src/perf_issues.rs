//! Trait-first scaling and regression harness for upstream `cue-lang/cue` issues
//! opened by `rawkode`:
//! - `#4512` (`fanin`, `embedded`, `union`): exponential re-evaluation / false cycles
//! - `#4513` (`forward` vs `reverse`): order-dependent sharing in closed structs
//! - `#4540` (`inline` vs `inline-rev` vs `named`): inline union exponential blowup
//! - `#4548` (`let`-conflict suite): 11 cases where `let` conflicts must be preserved

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use crate::GoCueOracle;
use crate::oracle::{DiffOracle, DiffResult};
use crate::rscue_runner::{RscueBinaryRunner, RscueEvalRunner};
use crate::runner::{
    CaseOutcome, CaseSource, ConformanceError, CueCommand, TestCaseInput, TestCaseRunner,
};

/// Default depths used for `#4512` `fanin` and `embedded` scaling curves.
pub const ISSUE_4512_CHAIN_DEPTHS: &[usize] = &[4, 8, 12, 16, 20, 30, 40];
/// Default depths used for `#4512` `union` scaling curves.
pub const ISSUE_4512_UNION_DEPTHS: &[usize] = &[4, 8, 12, 16, 20, 30];
/// Default depths used for `#4513` declaration-order scaling curves.
pub const ISSUE_4513_ORDER_DEPTHS: &[usize] = &[8, 12, 20, 35, 50];
/// Default depths used for `#4540` inline-union scaling curves.
pub const ISSUE_4540_DEPTHS: &[usize] = &[4, 8, 12, 20, 50, 100];
/// Single-depth slice for non-scaling regression cases (`#4548`).
const SINGLE_DEPTH: &[usize] = &[1];

/// Static-dispatch specification of an upstream CUE performance or regression scenario.
pub trait PerfScenario {
    /// Short stable identifier (e.g. `"4512/fanin"`, `"4540/inline"`).
    fn id(&self) -> &str;

    /// Upstream GitHub issue URL for documentation and reporting.
    fn issue_url(&self) -> &str;

    /// Concise human-readable description of the scenario.
    fn description(&self) -> &str;

    /// Default depth ladder for scaling measurements.
    fn default_depths(&self) -> &[usize];

    /// Generates the standalone CUE source for `depth`.
    fn generate_source(&self, depth: usize) -> String;

    /// Primary CUE command matching the upstream reproducer (e.g. `CueCommand::Vet`).
    fn command(&self) -> CueCommand;

    /// Whether evaluation/validation is expected to succeed (`true`) or reject (`false`).
    fn expect_success(&self) -> bool;

    /// Whether JSON export parity vs Go `cue` should be checked at small depth (`d=4`).
    fn check_export_parity(&self) -> bool;

    /// Extra CLI flags passed for [`Self::command`] (defaults to `["-c=false"]` for `vet`).
    fn extra_args(&self) -> &'static [&'static str] {
        match self.command() {
            CueCommand::Vet => &["-c=false"],
            _ => &[],
        }
    }

    /// Relative `.cue` filename used when materializing inline files.
    fn source_filename(&self) -> &'static str {
        "repro.cue"
    }

    /// Builds a [`TestCaseInput`] at `depth` for [`Self::command`].
    fn build_case(&self, depth: usize) -> TestCaseInput {
        let filename = self.source_filename();
        TestCaseInput {
            id: format!("{}/d={depth}", self.id()),
            command: self.command(),
            source: CaseSource::InlineFiles {
                name: format!("{}_d{depth}", self.id()),
                files: vec![(filename.to_string(), self.generate_source(depth))],
                target: format!("./{filename}"),
            },
            extra_args: self.extra_args().iter().map(|s| (*s).to_string()).collect(),
            include_tests: false,
        }
    }

    /// Builds a [`CueCommand::ExportJson`] [`TestCaseInput`] at `depth` for parity verification.
    fn build_export_case(&self, depth: usize) -> TestCaseInput {
        let filename = self.source_filename();
        TestCaseInput {
            id: format!("{}/d={depth}/export", self.id()),
            command: CueCommand::ExportJson,
            source: CaseSource::InlineFiles {
                name: format!("{}_d{depth}_export", self.id()),
                files: vec![(filename.to_string(), self.generate_source(depth))],
                target: format!("./{filename}"),
            },
            extra_args: Vec::new(),
            include_tests: false,
        }
    }
}

/// Single timing and status observation for a [`PerfScenario`] at a given `depth`.
#[derive(Clone, Debug, PartialEq)]
pub struct ScalingMeasurement {
    /// The scenario id.
    pub scenario_id: String,
    /// The runner name.
    pub runner_name: String,
    /// The depth.
    pub depth: usize,
    /// The elapsed ms.
    pub elapsed_ms: f64,
    /// The passed.
    pub passed: bool,
    /// The timed out.
    pub timed_out: bool,
    /// The stdout bytes.
    pub stdout_bytes: usize,
    /// The failure reason.
    pub failure_reason: Option<String>,
}

/// Static-dispatch runner trait measuring bounded-timeout scaling curves across depths.
pub trait ScalingRunner: TestCaseRunner {
    /// Human-readable runner label for scaling tables (`"rscue-evaluator"`, `"rscue-cli"`, `"go-cue"`).
    fn runner_name(&self) -> &str;

    /// Executes `scenario` at `depth`, enforcing `timeout`.
    ///
    /// # Errors
    ///
    /// Returns an error if measure depth fails.
    fn measure_depth<S: PerfScenario>(
        &self,
        scenario: &S,
        depth: usize,
        timeout: Duration,
    ) -> Result<ScalingMeasurement, ConformanceError>;

    /// Measures every depth in `depths` sequentially.
    ///
    /// # Errors
    ///
    /// Returns an error if measure curve fails.
    fn measure_curve<S: PerfScenario>(
        &self,
        scenario: &S,
        depths: &[usize],
        timeout: Duration,
    ) -> Result<Vec<ScalingMeasurement>, ConformanceError> {
        let mut out = Vec::with_capacity(depths.len());
        for &depth in depths {
            out.push(self.measure_depth(scenario, depth, timeout)?);
        }
        Ok(out)
    }

    /// Computes raw wall-clock growth ratio (`last.elapsed_ms / first.elapsed_ms`) over a curve.
    ///
    /// Returns `None` if `curve` has fewer than 2 points, any point timed out, or `first.elapsed_ms <= 0`.
    fn growth_ratio(&self, curve: &[ScalingMeasurement]) -> Option<f64> {
        let first = curve.first()?;
        let last = curve.last()?;
        if curve.len() < 2 || curve.iter().any(|m| m.timed_out) || first.elapsed_ms <= 0.0 {
            return None;
        }
        Some(last.elapsed_ms / first.elapsed_ms)
    }

    /// Computes depth-normalized growth ratio `(last_ms / first_ms) / (last_depth / first_depth)`.
    ///
    /// Linear `O(d)` scaling yields `<= 1.0..1.5`; exponential blowup yields orders of magnitude more.
    #[expect(
        clippy::cast_precision_loss,
        reason = "float and counter conversions here are intentional and bounded"
    )]
    fn normalized_growth_ratio(&self, curve: &[ScalingMeasurement]) -> Option<f64> {
        let first = curve.first()?;
        let last = curve.last()?;
        if first.depth == 0 || last.depth <= first.depth {
            return None;
        }
        let raw = self.growth_ratio(curve)?;
        let depth_ratio = last.depth as f64 / first.depth as f64;
        Some(raw / depth_ratio)
    }
}

impl ScalingRunner for RscueEvalRunner {
    fn runner_name(&self) -> &str {
        "rscue-evaluator"
    }

    fn measure_depth<S: PerfScenario>(
        &self,
        scenario: &S,
        depth: usize,
        timeout: Duration,
    ) -> Result<ScalingMeasurement, ConformanceError> {
        let case = scenario.build_case(depth);
        let t0 = Instant::now();
        let outcome = self.run_case(&case)?;
        let wall = t0.elapsed();
        let elapsed_ms = if outcome.elapsed_ms > 0.0 {
            outcome.elapsed_ms
        } else {
            wall.as_secs_f64() * 1000.0
        };
        let timed_out = wall > timeout;
        let passed = outcome.passed && !timed_out;
        let failure_reason = if timed_out {
            Some(format!(
                "exceeded timeout {:.0} ms (took {elapsed_ms:.1} ms)",
                timeout.as_secs_f64() * 1000.0
            ))
        } else {
            outcome.failure_reason
        };
        Ok(ScalingMeasurement {
            scenario_id: scenario.id().to_string(),
            runner_name: self.runner_name().to_string(),
            depth,
            elapsed_ms,
            passed,
            timed_out,
            stdout_bytes: outcome.stdout.len(),
            failure_reason,
        })
    }
}

impl ScalingRunner for RscueBinaryRunner {
    fn runner_name(&self) -> &str {
        "rscue-cli"
    }

    fn measure_depth<S: PerfScenario>(
        &self,
        scenario: &S,
        depth: usize,
        timeout: Duration,
    ) -> Result<ScalingMeasurement, ConformanceError> {
        let case = scenario.build_case(depth);
        let (outcome, timed_out) = self.run_case_with_timeout(&case, Some(timeout))?;
        Ok(ScalingMeasurement {
            scenario_id: scenario.id().to_string(),
            runner_name: self.runner_name().to_string(),
            depth,
            elapsed_ms: outcome.elapsed_ms,
            passed: outcome.passed && !timed_out,
            timed_out,
            stdout_bytes: outcome.stdout.len(),
            failure_reason: outcome.failure_reason,
        })
    }
}

impl ScalingRunner for GoCueOracle {
    fn runner_name(&self) -> &str {
        "go-cue"
    }

    fn measure_depth<S: PerfScenario>(
        &self,
        scenario: &S,
        depth: usize,
        timeout: Duration,
    ) -> Result<ScalingMeasurement, ConformanceError> {
        let case = scenario.build_case(depth);
        let (outcome, timed_out) = self.run_reference_with_timeout(&case, Some(timeout))?;
        Ok(ScalingMeasurement {
            scenario_id: scenario.id().to_string(),
            runner_name: self.runner_name().to_string(),
            depth,
            elapsed_ms: outcome.elapsed_ms,
            passed: outcome.passed && !timed_out,
            timed_out,
            stdout_bytes: outcome.stdout.len(),
            failure_reason: outcome.failure_reason,
        })
    }
}

/// Arguments for [`measure_curve_with_cutoff`].
pub struct MeasureCurveWithCutoffArgs<'a0, 'a1, 'a2, S: PerfScenario, R: ScalingRunner> {
    /// The `runner` argument.
    pub runner: &'a0 R,
    /// The `scenario` argument.
    pub scenario: &'a1 S,
    /// The `depths` argument.
    pub depths: &'a2 [usize],
    /// The `timeout` argument.
    pub timeout: Duration,
}

/// Measures `depths` in ascending order, stopping external runs once a depth hits `timeout`
/// and recording larger depths as timed out without burning repeated timeout waits.
///
/// # Errors
///
/// Returns an error if measure curve with cutoff fails.
pub fn measure_curve_with_cutoff<S: PerfScenario, R: ScalingRunner>(
    MeasureCurveWithCutoffArgs {
        runner,
        scenario,
        depths,
        timeout,
    }: MeasureCurveWithCutoffArgs<'_, '_, '_, S, R>,
) -> Result<Vec<ScalingMeasurement>, ConformanceError> {
    let mut out = Vec::with_capacity(depths.len());
    let mut timed_out_at: Option<usize> = None;
    let limit_ms = timeout.as_secs_f64() * 1000.0;

    for &depth in depths {
        if let Some(hit_depth) = timed_out_at {
            out.push(ScalingMeasurement {
                scenario_id: scenario.id().to_string(),
                runner_name: runner.runner_name().to_string(),
                depth,
                elapsed_ms: limit_ms,
                passed: false,
                timed_out: true,
                stdout_bytes: 0,
                failure_reason: Some(format!("skipped after timeout at d={hit_depth}")),
            });
            continue;
        }
        let m = runner.measure_depth(scenario, depth, timeout)?;
        if m.timed_out {
            timed_out_at = Some(depth);
        }
        out.push(m);
    }
    Ok(out)
}

/// Arguments for [`measure_depth_median`].
pub struct MeasureDepthMedianArgs<'a0, 'a1, S: PerfScenario, R: ScalingRunner> {
    /// The `runner` argument.
    pub runner: &'a0 R,
    /// The `scenario` argument.
    pub scenario: &'a1 S,
    /// The `depth` argument.
    pub depth: usize,
    /// The `timeout` argument.
    pub timeout: Duration,
    /// The `warmup` argument.
    pub warmup: usize,
    /// The `samples` argument.
    pub samples: usize,
}

/// Runs `warmup` unmeasured iterations followed by `samples` measured iterations and returns
/// the median-elapsed [`ScalingMeasurement`].
///
/// # Errors
///
/// Returns an error if measure depth median fails.
pub fn measure_depth_median<S: PerfScenario, R: ScalingRunner>(
    MeasureDepthMedianArgs {
        runner,
        scenario,
        depth,
        timeout,
        warmup,
        samples,
    }: MeasureDepthMedianArgs<'_, '_, S, R>,
) -> Result<ScalingMeasurement, ConformanceError> {
    let sample_count = samples.max(1);
    for _ in 0..warmup {
        let m = runner.measure_depth(scenario, depth, timeout)?;
        if m.timed_out {
            return Ok(m);
        }
    }
    let mut runs = Vec::with_capacity(sample_count);
    for _ in 0..sample_count {
        let m = runner.measure_depth(scenario, depth, timeout)?;
        let timed_out = m.timed_out;
        runs.push(m);
        if timed_out {
            break;
        }
    }
    runs.sort_by(|a, b| a.elapsed_ms.total_cmp(&b.elapsed_ms));
    Ok(runs.swap_remove(runs.len() / 2))
}

/// Arguments for [`verify_export_parity_at_depth`].
pub struct VerifyExportParityAtDepthArgs<
    'a0,
    'a1,
    'a2,
    S: PerfScenario,
    R: TestCaseRunner,
    O: DiffOracle,
> {
    /// The `scenario` argument.
    pub scenario: &'a0 S,
    /// The `depth` argument.
    pub depth: usize,
    /// The `runner` argument.
    pub runner: &'a1 R,
    /// The `oracle` argument.
    pub oracle: &'a2 O,
}

/// Verifies JSON export structural parity between `runner` and `oracle` at `depth`.
///
/// # Errors
///
/// Returns an error if verify export parity at depth fails.
pub fn verify_export_parity_at_depth<S: PerfScenario, R: TestCaseRunner, O: DiffOracle>(
    VerifyExportParityAtDepthArgs {
        scenario,
        depth,
        runner,
        oracle,
    }: VerifyExportParityAtDepthArgs<'_, '_, '_, S, R, O>,
) -> Result<DiffResult, ConformanceError> {
    let case = scenario.build_export_case(depth);
    oracle.diff_case(runner, &case)
}

/// Formats a compact single-measurement cell (`"1.23 ms"` or `">1500 ms (TO)"` or `"ERR"`).
#[must_use]
pub fn format_measurement_cell(m: Option<&ScalingMeasurement>) -> String {
    match m {
        None => "-".to_string(),
        Some(m) if m.timed_out => format!(">{:.0} ms (TO)", m.elapsed_ms),
        Some(m) if !m.passed => format!("ERR ({:.1} ms)", m.elapsed_ms),
        Some(m) => format!("{:.2} ms", m.elapsed_ms),
    }
}

/// Arguments for [`format_scaling_table`].
pub struct FormatScalingTableArgs<'a0, 'a1, 'a2, 'a3> {
    /// The `scenario_id` argument.
    pub scenario_id: &'a0 str,
    /// The `eval_curve` argument.
    pub eval_curve: &'a1 [ScalingMeasurement],
    /// The `cli_curve` argument.
    pub cli_curve: Option<&'a2 [ScalingMeasurement]>,
    /// The `go_curve` argument.
    pub go_curve: Option<&'a3 [ScalingMeasurement]>,
}

/// Renders an aligned ASCII/Markdown table comparing `rscue-evaluator`, `rscue-cli`, and `go-cue`
/// across a scenario's depths.
#[must_use]
pub fn format_scaling_table(
    FormatScalingTableArgs {
        scenario_id,
        eval_curve,
        cli_curve,
        go_curve,
    }: FormatScalingTableArgs<'_, '_, '_, '_>,
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Scenario: {scenario_id}");
    let _ = writeln!(
        out,
        "  {:>5} | {:>14} | {:>14} | {:>16} | {:>10}",
        "Depth", "rscue-evaluator", "rscue-cli", "go-cue", "Speedup"
    );
    let _ = writeln!(
        out,
        "  {:-<5}-+-{:-<14}-+-{:-<14}-+-{:-<16}-+-{:-<10}",
        "", "", "", "", ""
    );

    for (idx, eval_m) in eval_curve.iter().enumerate() {
        let cli_m = cli_curve.and_then(|c| c.get(idx));
        let go_m = go_curve.and_then(|c| c.get(idx));
        let speedup = match go_m {
            Some(g) if g.timed_out => {
                format!(">{:.1}x", g.elapsed_ms / eval_m.elapsed_ms.max(0.01))
            }
            Some(g) if g.passed && eval_m.passed && eval_m.elapsed_ms > 0.0 => {
                format!("{:.2}x", g.elapsed_ms / eval_m.elapsed_ms)
            }
            _ => "-".to_string(),
        };
        let _ = writeln!(
            out,
            "  {:>5} | {:>14} | {:>14} | {:>16} | {:>10}",
            eval_m.depth,
            format_measurement_cell(Some(eval_m)),
            format_measurement_cell(cli_m),
            format_measurement_cell(go_m),
            speedup,
        );
    }
    out
}

/// `cue-lang/cue#4512` reproducer 1: typed diamond fan-in DAG (`a{i}, b{i}` depending on `[a{i-1}, b{i-1}]`).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Issue4512FanInScenario;

impl PerfScenario for Issue4512FanInScenario {
    fn id(&self) -> &str {
        "4512/fanin"
    }

    fn issue_url(&self) -> &str {
        "https://github.com/cue-lang/cue/issues/4512"
    }

    fn description(&self) -> &str {
        "Typed diamond fan-in DAG (#T: {cmd: string, deps?: [...#T]})"
    }

    fn default_depths(&self) -> &[usize] {
        ISSUE_4512_CHAIN_DEPTHS
    }

    fn generate_source(&self, depth: usize) -> String {
        let mut src = String::from(
            "#T: {cmd: string, deps?: [...#T]}\n\
             tasks: [string]: #T\n\
             tasks: {\n\
             \ta0: {cmd: \"x\"}\n\
             \tb0: {cmd: \"x\"}\n",
        );
        for i in 1..=depth {
            let prev = i - 1;
            let _ = writeln!(src, "\ta{i}: {{cmd: \"x\", deps: [a{prev}, b{prev}]}}");
            let _ = writeln!(src, "\tb{i}: {{cmd: \"x\", deps: [a{prev}, b{prev}]}}");
        }
        src.push_str("}\n");
        src
    }

    fn command(&self) -> CueCommand {
        CueCommand::Vet
    }

    fn expect_success(&self) -> bool {
        true
    }

    fn check_export_parity(&self) -> bool {
        true
    }
}

/// `cue-lang/cue#4512` reproducer 2: chain whose `#T` definition embeds a `cmd`/`script` disjunction.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Issue4512EmbeddedScenario;

impl PerfScenario for Issue4512EmbeddedScenario {
    fn id(&self) -> &str {
        "4512/embedded"
    }

    fn issue_url(&self) -> &str {
        "https://github.com/cue-lang/cue/issues/4512"
    }

    fn description(&self) -> &str {
        "Typed chain whose #T definition embeds a cmd/script disjunction"
    }

    fn default_depths(&self) -> &[usize] {
        ISSUE_4512_CHAIN_DEPTHS
    }

    fn generate_source(&self, depth: usize) -> String {
        let mut src = String::from(
            "#T: {\n\
             \tcmd?:    string\n\
             \tscript?: string\n\
             \t({cmd!: string, script?: _|_} | {script!: string, cmd?: _|_})\n\
             \tdeps?: [...#T]\n\
             }\n\
             tasks: [string]: #T\n\
             tasks: {\n\
             \tn0: {cmd: \"x\"}\n",
        );
        for i in 1..=depth {
            let prev = i - 1;
            let _ = writeln!(src, "\tn{i}: {{cmd: \"x\", deps: [n{prev}]}}");
        }
        src.push_str("}\n");
        src
    }

    fn command(&self) -> CueCommand {
        CueCommand::Vet
    }

    fn expect_success(&self) -> bool {
        true
    }

    fn check_export_parity(&self) -> bool {
        true
    }
}

/// `cue-lang/cue#4512` reproducer 3: reduced `cuenv` schema with `#Task | #Group | #Sequence`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Issue4512UnionScenario;

impl PerfScenario for Issue4512UnionScenario {
    fn id(&self) -> &str {
        "4512/union"
    }

    fn issue_url(&self) -> &str {
        "https://github.com/cue-lang/cue/issues/4512"
    }

    fn description(&self) -> &str {
        "Reduced cuenv schema with #Task/#Group/#Sequence union and disjunctive task pattern"
    }

    fn default_depths(&self) -> &[usize] {
        ISSUE_4512_UNION_DEPTHS
    }

    fn generate_source(&self, depth: usize) -> String {
        let mut src = String::from(
            "#Task: {\n\
             \ttype?:   _|_\n\
             \tcmd?:    string\n\
             \tscript?: string\n\
             \t({cmd!: string, script?: _|_} | {script!: string, cmd?: _|_})\n\
             \tenv?: [string]: string | {secret: string}\n\
             \tdeps?: [...#Node]\n\
             }\n\
             #Group: {\n\
             \ttype: \"group\"\n\
             \tdeps?: [...#Node]\n\
             \t[!~\"^(type|deps)$\"]: #Task | #Group\n\
             }\n\
             #Sequence: [...#Node]\n\
             #Node: #Task | #Group | #Sequence\n\
             tasks: [string]: ((#Task | #Group) & {_kind: \"task\"}) | #Sequence\n\
             tasks: {\n\
             \tn0: {cmd: \"x\"}\n",
        );
        for i in 1..=depth {
            let prev = i - 1;
            let _ = writeln!(src, "\tn{i}: {{cmd: \"x\", deps: [n{prev}]}}");
        }
        src.push_str("}\n");
        src
    }

    fn command(&self) -> CueCommand {
        CueCommand::Vet
    }

    fn expect_success(&self) -> bool {
        true
    }

    fn check_export_parity(&self) -> bool {
        true
    }
}

/// `cue-lang/cue#4513` reproducer: declaration-order dependence (`pipelines` before vs after `tasks`)
/// inside a recursively closed `#Project`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Issue4513OrderScenario {
    /// The forward.
    pub forward: bool,
}

impl Issue4513OrderScenario {
    /// `pipelines` declared before `tasks` (triggers exponential blowup in unfixed Go `cue`).
    #[must_use]
    pub const fn forward() -> Self {
        Self { forward: true }
    }

    /// `pipelines` declared after `tasks` (control).
    #[must_use]
    pub const fn reverse() -> Self {
        Self { forward: false }
    }
}

impl Default for Issue4513OrderScenario {
    fn default() -> Self {
        Self::forward()
    }
}

impl PerfScenario for Issue4513OrderScenario {
    fn id(&self) -> &str {
        if self.forward {
            "4513/forward"
        } else {
            "4513/reverse"
        }
    }

    fn issue_url(&self) -> &str {
        "https://github.com/cue-lang/cue/issues/4513"
    }

    fn description(&self) -> &str {
        if self.forward {
            "Closed #Project with pipelines declared before tasks (forward reference)"
        } else {
            "Closed #Project with pipelines declared after tasks (reverse order control)"
        }
    }

    fn default_depths(&self) -> &[usize] {
        ISSUE_4513_ORDER_DEPTHS
    }

    fn generate_source(&self, depth: usize) -> String {
        let mut src = String::from(
            "#Task: {\n\
             \tcmd?:    string\n\
             \tscript?: string\n\
             \t({cmd!: string, script?: _|_} | {script!: string, cmd?: _|_})\n\
             \tdeps?: [...]\n\
             }\n\
             #Group: {type: \"group\", deps?: [...]}\n\
             #Project: close({\n\
             \tpipelines?: [string]: close({tasks?: [...]})\n\
             \ttasks?: [string]: #Task | #Group\n\
             })\n\
             p: #Project & {\n",
        );
        if self.forward {
            let _ = writeln!(src, "\tpipelines: main: \"tasks\": [tasks.n{depth}]");
        }
        src.push_str("\ttasks: {\n\t\tn0: {cmd: \"x\"}\n");
        for i in 1..=depth {
            let prev = i - 1;
            let _ = writeln!(src, "\t\tn{i}: {{cmd: \"x\", deps: [n{prev}]}}");
        }
        src.push_str("\t}\n");
        if !self.forward {
            let _ = writeln!(src, "\tpipelines: main: \"tasks\": [tasks.n{depth}]");
        }
        src.push_str("}\n");
        src
    }

    fn command(&self) -> CueCommand {
        CueCommand::Vet
    }

    fn expect_success(&self) -> bool {
        true
    }

    fn check_export_parity(&self) -> bool {
        true
    }
}

/// `cue-lang/cue#4540` reproducer: inline definition union (`#Task | #Group`) vs named `#Node`,
/// in forward or reversed declaration order.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Issue4540InlineUnionScenario {
    /// The inline.
    pub inline: bool,
    /// The reversed.
    pub reversed: bool,
}

impl Issue4540InlineUnionScenario {
    #[must_use]
    /// Returns the fn.
    pub const fn inline() -> Self {
        Self {
            inline: true,
            reversed: false,
        }
    }

    #[must_use]
    /// Returns the fn.
    pub const fn inline_reversed() -> Self {
        Self {
            inline: true,
            reversed: true,
        }
    }

    #[must_use]
    /// Returns the fn.
    pub const fn named() -> Self {
        Self {
            inline: false,
            reversed: false,
        }
    }

    #[must_use]
    /// Returns the fn.
    pub const fn named_reversed() -> Self {
        Self {
            inline: false,
            reversed: true,
        }
    }
}

impl Default for Issue4540InlineUnionScenario {
    fn default() -> Self {
        Self::inline()
    }
}

impl PerfScenario for Issue4540InlineUnionScenario {
    fn id(&self) -> &str {
        match (self.inline, self.reversed) {
            (true, false) => "4540/inline",
            (true, true) => "4540/inline-rev",
            (false, false) => "4540/named",
            (false, true) => "4540/named-rev",
        }
    }

    fn issue_url(&self) -> &str {
        "https://github.com/cue-lang/cue/issues/4540"
    }

    fn description(&self) -> &str {
        match (self.inline, self.reversed) {
            (true, false) => "Inline union tasks: [string]: (#Task | #Group), forward chain",
            (true, true) => "Inline union tasks: [string]: (#Task | #Group), reversed chain",
            (false, false) => "Named #Node control tasks: [string]: #Node, forward chain",
            (false, true) => "Named #Node control tasks: [string]: #Node, reversed chain",
        }
    }

    fn default_depths(&self) -> &[usize] {
        ISSUE_4540_DEPTHS
    }

    fn generate_source(&self, depth: usize) -> String {
        let pattern_rhs = if self.inline {
            "(#Task | #Group)"
        } else {
            "#Node"
        };
        let mut src = format!(
            "package cuenv\n\n\
             #Task: {{cmd: string, deps?: [...#Node]}}\n\
             #Group: {{type: \"group\"}}\n\
             #Node: #Task | #Group\n\n\
             tasks: [string]: {pattern_rhs}\n\
             tasks: {{\n"
        );
        if self.reversed {
            for i in (1..=depth).rev() {
                let prev = i - 1;
                let _ = writeln!(src, "\tn{i}: {{cmd: \"x\", deps: [n{prev}]}}");
            }
            src.push_str("\tn0: {cmd: \"x\"}\n");
        } else {
            src.push_str("\tn0: {cmd: \"x\"}\n");
            for i in 1..=depth {
                let prev = i - 1;
                let _ = writeln!(src, "\tn{i}: {{cmd: \"x\", deps: [n{prev}]}}");
            }
        }
        src.push_str("}\n");
        src
    }

    fn command(&self) -> CueCommand {
        CueCommand::Vet
    }

    fn expect_success(&self) -> bool {
        true
    }

    fn check_export_parity(&self) -> bool {
        true
    }
}

/// Single test case from `cue-lang/cue#4548` (`let` conflict lost when read by an expression).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Issue4548Case {
    /// The id.
    pub id: &'static str,
    /// The filename.
    pub filename: &'static str,
    /// The source.
    pub source: &'static str,
    /// The command.
    pub command: CueCommand,
    /// `true` for the 6 cases where Go `cue v0.18.0` silently drops the conflict.
    pub go_v018_misses_conflict: bool,
}

impl PerfScenario for Issue4548Case {
    fn id(&self) -> &str {
        self.id
    }

    fn issue_url(&self) -> &str {
        Issue4548LetConflictSuite::ISSUE_URL
    }

    fn description(&self) -> &str {
        self.filename
    }

    fn default_depths(&self) -> &[usize] {
        SINGLE_DEPTH
    }

    fn generate_source(&self, _depth: usize) -> String {
        self.source.to_string()
    }

    fn command(&self) -> CueCommand {
        self.command
    }

    fn expect_success(&self) -> bool {
        false
    }

    fn check_export_parity(&self) -> bool {
        false
    }

    fn extra_args(&self) -> &'static [&'static str] {
        match self.command {
            CueCommand::Vet => &["-c"],
            _ => &[],
        }
    }

    fn source_filename(&self) -> &'static str {
        self.filename
    }
}

/// Result of running a single [`Issue4548Case`] against a [`TestCaseRunner`].
#[derive(Clone, Debug, PartialEq)]
pub struct Issue4548CaseResult {
    /// The case.
    pub case: Issue4548Case,
    /// The outcome.
    pub outcome: CaseOutcome,
    /// The rejected with conflict.
    pub rejected_with_conflict: bool,
}

/// Complete 11-case regression suite from `cue-lang/cue#4548`.
#[derive(Clone, Debug)]
pub struct Issue4548LetConflictSuite {
    cases: [Issue4548Case; 11],
}

impl Issue4548LetConflictSuite {
    /// The issue url constant.
    pub const ISSUE_URL: &'static str = "https://github.com/cue-lang/cue/issues/4548";

    /// Constructs the canonical 11 `let`-conflict cases from `cue-lang/cue#4548`.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            cases: [
                Issue4548Case {
                    id: "4548/compare.cue",
                    filename: "compare.cue",
                    source: "o: \"zzz\"\nlet M = o & \"x\"\ny: M == \"x\"\n",
                    command: CueCommand::ExportJson,
                    go_v018_misses_conflict: true,
                },
                Issue4548Case {
                    id: "4548/reversed.cue",
                    filename: "reversed.cue",
                    source: "o: \"zzz\"\nlet M = \"x\" & o\ny: M == \"x\"\n",
                    command: CueCommand::ExportJson,
                    go_v018_misses_conflict: true,
                },
                Issue4548Case {
                    id: "4548/interpolation.cue",
                    filename: "interpolation.cue",
                    source: "o: \"zzz\"\nlet M = o & \"x\"\ny: \"\\(M)\"\n",
                    command: CueCommand::ExportJson,
                    go_v018_misses_conflict: true,
                },
                Issue4548Case {
                    id: "4548/number.cue",
                    filename: "number.cue",
                    source: "o: 1\nlet M = o & 2\ny: M == 2\n",
                    command: CueCommand::ExportJson,
                    go_v018_misses_conflict: true,
                },
                Issue4548Case {
                    id: "4548/condition.cue",
                    filename: "condition.cue",
                    source: "o: \"zzz\"\nlet M = o & \"x\"\ny: {if M == \"x\" {a: 1}}\n",
                    command: CueCommand::ExportJson,
                    go_v018_misses_conflict: true,
                },
                Issue4548Case {
                    id: "4548/clause.cue",
                    filename: "clause.cue",
                    source: "o: \"zzz\"\nfor k, v in {a: o} let i = v & \"x\" if i == \"x\" {(k): 1}\n",
                    command: CueCommand::ExportJson,
                    go_v018_misses_conflict: true,
                },
                Issue4548Case {
                    id: "4548/direct.cue",
                    filename: "direct.cue",
                    source: "o: \"zzz\"\nlet M = o & \"x\"\ny: M\n",
                    command: CueCommand::ExportJson,
                    go_v018_misses_conflict: false,
                },
                Issue4548Case {
                    id: "4548/field.cue",
                    filename: "field.cue",
                    source: "o: \"zzz\"\n_m: o & \"x\"\ny: _m == \"x\"\n",
                    command: CueCommand::ExportJson,
                    go_v018_misses_conflict: false,
                },
                Issue4548Case {
                    id: "4548/inline.cue",
                    filename: "inline.cue",
                    source: "o: \"zzz\"\ny: (o & \"x\") == \"x\"\n",
                    command: CueCommand::ExportJson,
                    go_v018_misses_conflict: false,
                },
                Issue4548Case {
                    id: "4548/literal.cue",
                    filename: "literal.cue",
                    source: "let M = \"zzz\" & \"x\"\ny: M == \"x\"\n",
                    command: CueCommand::ExportJson,
                    go_v018_misses_conflict: false,
                },
                Issue4548Case {
                    id: "4548/letfield.cue",
                    filename: "letfield.cue",
                    source: "o: \"zzz\"\nlet M = {v: o & \"x\"}\ny: M.v == \"x\"\n",
                    command: CueCommand::ExportJson,
                    go_v018_misses_conflict: false,
                },
            ],
        }
    }

    /// Returns all 11 canonical `cue export` cases in issue order.
    #[must_use]
    pub fn cases(&self) -> &[Issue4548Case] {
        &self.cases
    }

    /// Additional `eval` and `vet -c` subcommands checked for `compare.cue` in `#4548`.
    #[must_use]
    pub fn compare_extra_commands(&self) -> [Issue4548Case; 2] {
        let base = self.cases[0];
        [
            Issue4548Case {
                id: "4548/compare.cue:eval",
                command: CueCommand::Eval,
                ..base
            },
            Issue4548Case {
                id: "4548/compare.cue:vet",
                command: CueCommand::Vet,
                ..base
            },
        ]
    }

    /// Runs all 11 export cases against `runner` using static dispatch.
    ///
    /// # Errors
    ///
    /// Returns an error if run all fails.
    pub fn run_all<R: TestCaseRunner>(
        &self,
        runner: &R,
    ) -> Result<Vec<Issue4548CaseResult>, ConformanceError> {
        let mut results = Vec::with_capacity(self.cases.len());
        for &case in &self.cases {
            results.push(self.run_single(runner, case)?);
        }
        Ok(results)
    }

    /// Runs a single [`Issue4548Case`] against `runner` and checks for `"conflicting values"`.
    ///
    /// # Errors
    ///
    /// Returns an error if run single fails.
    pub fn run_single<R: TestCaseRunner>(
        &self,
        runner: &R,
        case: Issue4548Case,
    ) -> Result<Issue4548CaseResult, ConformanceError> {
        let input = case.build_case(1);
        let outcome = runner.run_case(&input)?;
        let has_conflict_text = outcome.stderr.contains("conflicting values")
            || outcome
                .failure_reason
                .as_deref()
                .is_some_and(|r| r.contains("conflicting values"))
            || outcome
                .diagnostics
                .iter()
                .any(|d| d.message.contains("conflicting values"));
        let rejected_with_conflict = !outcome.passed && has_conflict_text;
        Ok(Issue4548CaseResult {
            case,
            outcome,
            rejected_with_conflict,
        })
    }
}

impl Default for Issue4548LetConflictSuite {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scenario_sources_match_reproducers() {
        let fanin = Issue4512FanInScenario;
        let fanin_src = fanin.generate_source(3);
        assert!(fanin_src.contains("#T: {cmd: string, deps?: [...#T]}"));
        assert!(fanin_src.contains("a3: {cmd: \"x\", deps: [a2, b2]}"));
        assert!(fanin_src.contains("b3: {cmd: \"x\", deps: [a2, b2]}"));
        assert_eq!(fanin.command(), CueCommand::Vet);
        assert_eq!(fanin.extra_args(), &["-c=false"]);

        let embedded = Issue4512EmbeddedScenario;
        let emb_src = embedded.generate_source(4);
        assert!(emb_src.contains("({cmd!: string, script?: _|_} | {script!: string, cmd?: _|_})"));
        assert!(emb_src.contains("n4: {cmd: \"x\", deps: [n3]}"));

        let union = Issue4512UnionScenario;
        let union_src = union.generate_source(2);
        assert!(union_src.contains("((#Task | #Group) & {_kind: \"task\"}) | #Sequence"));
        assert!(union_src.contains("n2: {cmd: \"x\", deps: [n1]}"));

        let fwd = Issue4513OrderScenario::forward();
        let rev = Issue4513OrderScenario::reverse();
        let fwd_src = fwd.generate_source(5);
        let rev_src = rev.generate_source(5);
        assert!(
            fwd_src.find("pipelines:").unwrap() < fwd_src.find("tasks: {").unwrap(),
            "forward must declare pipelines before tasks"
        );
        assert!(
            rev_src.find("pipelines:").unwrap() > rev_src.find("tasks: {").unwrap(),
            "reverse must declare pipelines after tasks"
        );

        let inline = Issue4540InlineUnionScenario::inline();
        let inline_rev = Issue4540InlineUnionScenario::inline_reversed();
        let named = Issue4540InlineUnionScenario::named();
        assert!(
            inline
                .generate_source(4)
                .contains("tasks: [string]: (#Task | #Group)")
        );
        assert!(named.generate_source(4).contains("tasks: [string]: #Node"));
        let rev_4540 = inline_rev.generate_source(4);
        assert!(rev_4540.find("n4:").unwrap() < rev_4540.find("n0:").unwrap());

        let suite = Issue4548LetConflictSuite::new();
        assert_eq!(suite.cases().len(), 11);
        assert_eq!(
            suite
                .cases()
                .iter()
                .filter(|c| c.go_v018_misses_conflict)
                .count(),
            6
        );
    }

    #[test]
    fn growth_ratio_calculations_handle_timeouts_and_normal_curves() {
        let runner = RscueEvalRunner::new();
        let curve = vec![
            ScalingMeasurement {
                scenario_id: "x".into(),
                runner_name: "rscue-evaluator".into(),
                depth: 4,
                elapsed_ms: 1.0,
                passed: true,
                timed_out: false,
                stdout_bytes: 0,
                failure_reason: None,
            },
            ScalingMeasurement {
                scenario_id: "x".into(),
                runner_name: "rscue-evaluator".into(),
                depth: 40,
                elapsed_ms: 10.0,
                passed: true,
                timed_out: false,
                stdout_bytes: 0,
                failure_reason: None,
            },
        ];
        assert_eq!(runner.growth_ratio(&curve), Some(10.0));
        assert_eq!(runner.normalized_growth_ratio(&curve), Some(1.0));

        let mut timed_out_curve = curve;
        timed_out_curve[1].timed_out = true;
        assert_eq!(runner.growth_ratio(&timed_out_curve), None);
        assert_eq!(runner.normalized_growth_ratio(&timed_out_curve), None);
    }
}
