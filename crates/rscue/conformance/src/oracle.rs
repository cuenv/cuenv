//! Differential oracle trait and official Go `cue` CLI oracle implementation.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::Value;

use crate::cli_runner::run_cli_case;
use crate::runner::{
    CaseOutcome, CaseSource, ConformanceError, CueCommand, TestCaseInput, TestCaseRunner,
};

/// Classification of a differential comparison between candidate and reference runners.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum DiffKind {
    /// The exact match variant.
    ExactMatch,
    /// The json structural match variant.
    JsonStructuralMatch,
    /// The skipped variant.
    Skipped,
    /// The exit status mismatch variant.
    ExitStatusMismatch,
    /// The output mismatch variant.
    OutputMismatch,
    /// The invalid reference json variant.
    InvalidReferenceJson,
    /// The invalid candidate json variant.
    InvalidCandidateJson,
}

/// Structured result of comparing a candidate [`CaseOutcome`] against a reference oracle.
#[derive(Clone, Debug, PartialEq)]
pub struct DiffResult {
    /// The case id.
    pub case_id: String,
    /// The kind.
    pub kind: DiffKind,
    /// The matches.
    pub matches: bool,
    /// The candidate.
    pub candidate: CaseOutcome,
    /// The reference.
    pub reference: CaseOutcome,
    /// The diff summary.
    pub diff_summary: Option<String>,
    /// The speedup ratio.
    pub speedup_ratio: Option<f64>,
}

/// Arguments for [`compare_outcomes`].
pub struct DiffOracleCompareOutcomesArgs<'a0, 'a1, 'a2> {
    /// The `case_id` argument.
    pub case_id: &'a0 str,
    /// The `command` argument.
    pub command: CueCommand,
    /// The `candidate` argument.
    pub candidate: &'a1 CaseOutcome,
    /// The `reference` argument.
    pub reference: &'a2 CaseOutcome,
}

/// Differential reference oracle trait comparing candidate evaluator output against ground truth.
///
/// Supports static dispatch (`<O: DiffOracle, R: TestCaseRunner>`) on hot evaluation loops.
pub trait DiffOracle {
    /// Human-readable oracle name (e.g. `"go-cue-v0.18.0"`).
    fn oracle_name(&self) -> &str;

    /// Evaluates `case` using the reference oracle.
    ///
    /// # Errors
    ///
    /// Returns an error if run reference fails.
    fn run_reference(&self, case: &TestCaseInput) -> Result<CaseOutcome, ConformanceError>;

    /// Compares `candidate` output against `reference` output for `command`.
    fn compare_outcomes(&self, args: DiffOracleCompareOutcomesArgs<'_, '_, '_>) -> DiffResult;

    /// Evaluates `case` with both `runner` and `self` and computes their [`DiffResult`].
    ///
    /// # Errors
    ///
    /// Returns an error if diff case fails.
    fn diff_case<R: TestCaseRunner>(
        &self,
        runner: &R,
        case: &TestCaseInput,
    ) -> Result<DiffResult, ConformanceError> {
        let reference = self.run_reference(case)?;
        let candidate = runner.run_case(case)?;
        Ok(self.compare_outcomes(DiffOracleCompareOutcomesArgs {
            case_id: &case.id,
            command: case.command,
            candidate: &candidate,
            reference: &reference,
        }))
    }
}

/// Differential oracle invoking the official Go `cue` CLI (`/go/bin/cue` by default).
#[derive(Clone, Debug)]
pub struct GoCueOracle {
    cue_bin: PathBuf,
}

impl GoCueOracle {
    /// Resolves `CUE_BIN` if set, otherwise `/go/bin/cue` if executable, else `"cue"` on `PATH`.
    #[must_use]
    pub fn discover() -> Self {
        if let Ok(explicit) = std::env::var("CUE_BIN")
            && !explicit.is_empty()
        {
            return Self::with_bin(explicit);
        }
        let default_bin = PathBuf::from("/go/bin/cue");
        if default_bin.exists() {
            return Self::with_bin(default_bin);
        }
        Self::with_bin("cue")
    }

    /// Creates a [`GoCueOracle`] backed by a specific `cue` executable path.
    pub fn with_bin(cue_bin: impl Into<PathBuf>) -> Self {
        Self {
            cue_bin: cue_bin.into(),
        }
    }

    /// Returns the path of the `cue` executable used by this oracle.
    #[must_use]
    pub fn bin_path(&self) -> &Path {
        &self.cue_bin
    }

    /// Queries `<cue> version`.
    ///
    /// # Errors
    ///
    /// Returns an error if version fails.
    pub fn version(&self) -> Result<String, ConformanceError> {
        let out = Command::new(&self.cue_bin).arg("version").output()?;
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// Evaluates `case` with an optional child-process wall-clock `timeout`.
    ///
    /// Returns `(outcome, timed_out)`. When `timeout` elapses, the child process
    /// is killed cleanly and `timed_out` is `true`.
    ///
    /// # Errors
    ///
    /// Returns an error if run reference with timeout fails.
    pub fn run_reference_with_timeout(
        &self,
        case: &TestCaseInput,
        timeout: Option<Duration>,
    ) -> Result<(CaseOutcome, bool), ConformanceError> {
        if let CaseSource::Txtar { archive, .. } = &case.source
            && (archive.directives.is_skipped_for(self.name())
                || archive.cue_files().next().is_none())
        {
            return Ok((
                CaseOutcome::skipped("archive skipped or has no .cue files"),
                false,
            ));
        }
        run_cli_case(&self.cue_bin, case, timeout)
    }
}

impl Default for GoCueOracle {
    fn default() -> Self {
        Self::discover()
    }
}

impl TestCaseRunner for GoCueOracle {
    fn name(&self) -> &str {
        "go-cue"
    }

    fn run_case(&self, case: &TestCaseInput) -> Result<CaseOutcome, ConformanceError> {
        self.run_reference(case)
    }
}

impl DiffOracle for GoCueOracle {
    fn oracle_name(&self) -> &str {
        "go-cue"
    }

    fn run_reference(&self, case: &TestCaseInput) -> Result<CaseOutcome, ConformanceError> {
        Ok(self.run_reference_with_timeout(case, None)?.0)
    }

    fn compare_outcomes(
        &self,
        DiffOracleCompareOutcomesArgs {
            case_id,
            command,
            candidate,
            reference,
        }: DiffOracleCompareOutcomesArgs<'_, '_, '_>,
    ) -> DiffResult {
        let speedup_ratio =
            (candidate.elapsed_ms > 0.0).then_some(reference.elapsed_ms / candidate.elapsed_ms);

        if candidate.skipped || reference.skipped {
            return DiffResult {
                case_id: case_id.to_string(),
                kind: DiffKind::Skipped,
                matches: true,
                candidate: candidate.clone(),
                reference: reference.clone(),
                diff_summary: candidate
                    .failure_reason
                    .clone()
                    .or_else(|| reference.failure_reason.clone()),
                speedup_ratio,
            };
        }

        if candidate.passed != reference.passed {
            return DiffResult {
                case_id: case_id.to_string(),
                kind: DiffKind::ExitStatusMismatch,
                matches: false,
                candidate: candidate.clone(),
                reference: reference.clone(),
                diff_summary: Some(format!(
                    "exit status mismatch: candidate passed={} (code {}), reference passed={} (code {})",
                    candidate.passed, candidate.exit_code, reference.passed, reference.exit_code
                )),
                speedup_ratio,
            };
        }

        // When both failed, failure parity holds (stderr text formats may differ cleanly).
        if !reference.passed {
            return DiffResult {
                case_id: case_id.to_string(),
                kind: DiffKind::ExactMatch,
                matches: true,
                candidate: candidate.clone(),
                reference: reference.clone(),
                diff_summary: None,
                speedup_ratio,
            };
        }

        if command == CueCommand::ExportJson {
            let ref_json: Value = match serde_json::from_str(&reference.stdout) {
                Ok(v) => v,
                Err(e) => {
                    return DiffResult {
                        case_id: case_id.to_string(),
                        kind: DiffKind::InvalidReferenceJson,
                        matches: false,
                        candidate: candidate.clone(),
                        reference: reference.clone(),
                        diff_summary: Some(format!("invalid reference JSON: {e}")),
                        speedup_ratio,
                    };
                }
            };
            let cand_json: Value = match serde_json::from_str(&candidate.stdout) {
                Ok(v) => v,
                Err(e) => {
                    return DiffResult {
                        case_id: case_id.to_string(),
                        kind: DiffKind::InvalidCandidateJson,
                        matches: false,
                        candidate: candidate.clone(),
                        reference: reference.clone(),
                        diff_summary: Some(format!("invalid candidate JSON: {e}")),
                        speedup_ratio,
                    };
                }
            };
            if let Some(diff) = json_diff("$", &ref_json, &cand_json) {
                return DiffResult {
                    case_id: case_id.to_string(),
                    kind: DiffKind::OutputMismatch,
                    matches: false,
                    candidate: candidate.clone(),
                    reference: reference.clone(),
                    diff_summary: Some(diff),
                    speedup_ratio,
                };
            }
            return DiffResult {
                case_id: case_id.to_string(),
                kind: DiffKind::JsonStructuralMatch,
                matches: true,
                candidate: candidate.clone(),
                reference: reference.clone(),
                diff_summary: None,
                speedup_ratio,
            };
        }

        let norm_cand = candidate.stdout.trim();
        let norm_ref = reference.stdout.trim();
        if norm_cand == norm_ref {
            DiffResult {
                case_id: case_id.to_string(),
                kind: DiffKind::ExactMatch,
                matches: true,
                candidate: candidate.clone(),
                reference: reference.clone(),
                diff_summary: None,
                speedup_ratio,
            }
        } else {
            DiffResult {
                case_id: case_id.to_string(),
                kind: DiffKind::OutputMismatch,
                matches: false,
                candidate: candidate.clone(),
                reference: reference.clone(),
                diff_summary: Some(format!(
                    "output mismatch:\n--- reference ---\n{norm_ref}\n--- candidate ---\n{norm_cand}"
                )),
                speedup_ratio,
            }
        }
    }
}

/// Computes a human-readable path diff between two JSON trees, returning `None` if equal.
pub fn json_diff(path: &str, expected: &Value, actual: &Value) -> Option<String> {
    match (expected, actual) {
        (Value::Null, Value::Null) => None,
        (Value::Bool(a), Value::Bool(b)) if a == b => None,
        (Value::Number(a), Value::Number(b)) if a == b => None,
        (Value::String(a), Value::String(b)) if a == b => None,
        (Value::Array(ea), Value::Array(aa)) => {
            if ea.len() != aa.len() {
                return Some(format!(
                    "{path}: array length mismatch (expected {}, got {})",
                    ea.len(),
                    aa.len()
                ));
            }
            let pairs = ea.iter().zip(aa.iter()).enumerate();
            for (idx, (ev, av)) in pairs {
                let child = format!("{path}[{idx}]");
                if let Some(diff) = json_diff(&child, ev, av) {
                    return Some(diff);
                }
            }
            None
        }
        (Value::Object(eo), Value::Object(ao)) => {
            let keys: BTreeSet<&str> = eo
                .keys()
                .map(String::as_str)
                .chain(ao.keys().map(String::as_str))
                .collect();
            for key in keys {
                let child = format!("{path}.{key}");
                match (eo.get(key), ao.get(key)) {
                    (Some(ev), Some(av)) => {
                        if let Some(diff) = json_diff(&child, ev, av) {
                            return Some(diff);
                        }
                    }
                    (Some(_), None) => return Some(format!("{child}: missing key in candidate")),
                    (None, Some(_)) => {
                        return Some(format!("{child}: unexpected key in candidate"));
                    }
                    (None, None) => {}
                }
            }
            None
        }
        _ => Some(format!(
            "{path}: value mismatch (expected {expected}, got {actual})"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::{TestCaseInputDiskArgs, TestCaseInputTxtarArgs};
    use crate::txtar::TxtarArchive;

    #[test]
    fn json_structural_diff_detects_exact_and_mismatch() {
        let a: Value = serde_json::json!({"b": [1, 2], "a": "ok"});
        let b: Value = serde_json::json!({"a": "ok", "b": [1, 2]});
        assert_eq!(json_diff("$", &a, &b), None);

        let c: Value = serde_json::json!({"a": "ok", "b": [1, 3]});
        let diff = json_diff("$", &a, &c).unwrap();
        assert!(diff.contains("$.b[1]"), "unexpected diff: {diff}");
    }

    #[test]
    fn go_cue_oracle_runs_inline_and_disk_if_installed() {
        let oracle = GoCueOracle::discover();
        if !oracle.bin_path().exists() {
            return;
        }
        let ver = oracle.version().unwrap();
        assert!(ver.contains("cue version"), "got version: {ver}");

        let arc = TxtarArchive::parse("-- in.cue --\na: 1 + 2\nb: \"hi\"\n");
        let case = TestCaseInput::txtar(TestCaseInputTxtarArgs {
            id: "inline_sum",
            archive: arc,
            section: "out/json",
            command: CueCommand::ExportJson,
        });
        let outcome = oracle.run_reference(&case).unwrap();
        assert!(outcome.passed, "stderr: {}", outcome.stderr);

        let expected = CaseOutcome::ok("{\"b\":\"hi\",\"a\":3}\n", 1.0);
        let diff = oracle.compare_outcomes(DiffOracleCompareOutcomesArgs {
            case_id: "inline_sum",
            command: CueCommand::ExportJson,
            candidate: &expected,
            reference: &outcome,
        });
        assert!(diff.matches, "diff: {:?}", diff.diff_summary);
        assert_eq!(diff.kind, DiffKind::JsonStructuralMatch);

        // Verify disk fixture against intar-dev if present
        let intar_dir = Path::new("/home/antigravity/fixtures/intar-dev");
        if intar_dir.exists() {
            let disk_case = TestCaseInput::disk(TestCaseInputDiskArgs {
                id: "intar_root",
                work_dir: intar_dir,
                target: ".",
                command: CueCommand::ExportJson,
            });
            let disk_out = oracle.run_reference(&disk_case).unwrap();
            assert!(
                disk_out.passed,
                "intar-dev export failed: {}",
                disk_out.stderr
            );
        }
    }
}
