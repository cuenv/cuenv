//! Differential oracle trait and official Go `cue` CLI oracle implementation.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rescue_core::diag::Diagnostic;
use rescue_core::span::Span;
use serde_json::Value;

use crate::runner::{
    CaseOutcome, CaseSource, ConformanceError, CueCommand, TestCaseInput, TestCaseRunner,
    exec_command_with_timeout,
};

/// Classification of a differential comparison between candidate and reference runners.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum DiffKind {
    ExactMatch,
    JsonStructuralMatch,
    Skipped,
    ExitStatusMismatch,
    OutputMismatch,
    InvalidReferenceJson,
    InvalidCandidateJson,
}

/// Structured result of comparing a candidate [`CaseOutcome`] against a reference oracle.
#[derive(Clone, Debug, PartialEq)]
pub struct DiffResult {
    pub case_id: String,
    pub kind: DiffKind,
    pub matches: bool,
    pub candidate: CaseOutcome,
    pub reference: CaseOutcome,
    pub diff_summary: Option<String>,
    pub speedup_ratio: Option<f64>,
}

/// Differential reference oracle trait comparing candidate evaluator output against ground truth.
///
/// Supports static dispatch (`<O: DiffOracle, R: TestCaseRunner>`) on hot evaluation loops.
pub trait DiffOracle {
    /// Human-readable oracle name (e.g. `"go-cue-v0.18.0"`).
    fn oracle_name(&self) -> &str;

    /// Evaluates `case` using the reference oracle.
    fn run_reference(&self, case: &TestCaseInput) -> Result<CaseOutcome, ConformanceError>;

    /// Compares `candidate` output against `reference` output for `command`.
    fn compare_outcomes(
        &self,
        case_id: &str,
        command: CueCommand,
        candidate: &CaseOutcome,
        reference: &CaseOutcome,
    ) -> DiffResult;

    /// Evaluates `case` with both `runner` and `self` and computes their [`DiffResult`].
    fn diff_case<R: TestCaseRunner>(
        &self,
        runner: &R,
        case: &TestCaseInput,
    ) -> Result<DiffResult, ConformanceError> {
        let reference = self.run_reference(case)?;
        let candidate = runner.run_case(case)?;
        Ok(self.compare_outcomes(&case.id, case.command, &candidate, &reference))
    }
}

/// Differential oracle invoking the official Go `cue` CLI (`/go/bin/cue` by default).
#[derive(Clone, Debug)]
pub struct GoCueOracle {
    cue_bin: PathBuf,
}

impl GoCueOracle {
    /// Resolves `CUE_BIN` if set, otherwise `/go/bin/cue` if executable, else `"cue"` on `PATH`.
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
    pub fn bin_path(&self) -> &Path {
        &self.cue_bin
    }

    /// Queries `<cue> version`.
    pub fn version(&self) -> Result<String, ConformanceError> {
        let out = Command::new(&self.cue_bin).arg("version").output()?;
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    fn invoke_cli(
        &self,
        work_dir: &Path,
        command: CueCommand,
        target: &str,
        extra_args: &[String],
        timeout: Option<Duration>,
    ) -> Result<(CaseOutcome, bool), ConformanceError> {
        let mut cmd = Command::new(&self.cue_bin);
        cmd.current_dir(work_dir);
        cmd.args(command.cue_cli_args());
        for arg in extra_args {
            cmd.arg(arg);
        }
        if !target.is_empty() {
            cmd.arg(target);
        }

        let exec = exec_command_with_timeout(&mut cmd, timeout)?;
        let mut diagnostics = Vec::new();
        if !exec.passed && !exec.stderr.trim().is_empty() {
            diagnostics.push(Diagnostic::error(Span::dummy(), exec.stderr.trim().to_string()));
        }
        let failure_reason = if exec.timed_out {
            let ms = timeout.map_or(exec.elapsed_ms, |d| d.as_secs_f64() * 1000.0);
            Some(format!("timed out after {ms:.0} ms"))
        } else {
            (!exec.passed).then(|| {
                exec.stderr
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("non-zero exit code")
                    .trim()
                    .to_string()
            })
        };

        Ok((
            CaseOutcome {
                passed: exec.passed,
                skipped: false,
                exit_code: exec.exit_code,
                stdout: exec.stdout,
                stderr: exec.stderr,
                elapsed_ms: exec.elapsed_ms,
                diagnostics,
                failure_reason,
            },
            exec.timed_out,
        ))
    }

    /// Evaluates `case` with an optional child-process wall-clock `timeout`.
    ///
    /// Returns `(outcome, timed_out)`. When `timeout` elapses, the child process
    /// is killed cleanly and `timed_out` is `true`.
    pub fn run_reference_with_timeout(
        &self,
        case: &TestCaseInput,
        timeout: Option<Duration>,
    ) -> Result<(CaseOutcome, bool), ConformanceError> {
        match &case.source {
            CaseSource::DiskTarget { work_dir, target } => {
                self.invoke_cli(work_dir, case.command, target, &case.extra_args, timeout)
            }
            CaseSource::Txtar { archive, .. } => {
                if archive.directives.is_skipped_for(self.name())
                    || archive.cue_files().next().is_none()
                {
                    return Ok((
                        CaseOutcome::skipped("archive skipped or has no .cue files"),
                        false,
                    ));
                }
                let temp = TempCaseDir::new("txtar")?;
                for file in archive.input_files() {
                    temp.write_file(&file.name, file.data.as_bytes())?;
                }
                let target = if archive.cue_files().count() == 1
                    && !archive.files.iter().any(|f| f.name == "cue.mod/module.cue")
                {
                    let only = archive.cue_files().next().expect("count == 1");
                    format!("./{}", only.name)
                } else {
                    ".".to_string()
                };
                self.invoke_cli(temp.path(), case.command, &target, &case.extra_args, timeout)
            }
            CaseSource::InlineFiles { files, target, .. } => {
                let temp = TempCaseDir::new("inline")?;
                for (rel, content) in files {
                    temp.write_file(rel, content.as_bytes())?;
                }
                self.invoke_cli(temp.path(), case.command, target, &case.extra_args, timeout)
            }
        }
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
        case_id: &str,
        command: CueCommand,
        candidate: &CaseOutcome,
        reference: &CaseOutcome,
    ) -> DiffResult {
        let speedup_ratio = (candidate.elapsed_ms > 0.0)
            .then_some(reference.elapsed_ms / candidate.elapsed_ms);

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
            for (idx, (ev, av)) in ea.iter().zip(aa.iter()).enumerate() {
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
                    (None, Some(_)) => return Some(format!("{child}: unexpected key in candidate")),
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

struct TempCaseDir {
    path: PathBuf,
}

impl TempCaseDir {
    fn new(prefix: &str) -> std::io::Result<Self> {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "rescue-conformance-{prefix}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir)?;
        Ok(Self { path: dir })
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn write_file(&self, rel: &str, bytes: &[u8]) -> std::io::Result<()> {
        let dest = self.path.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(dest, bytes)
    }
}

impl Drop for TempCaseDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let case = TestCaseInput::txtar("inline_sum", arc, "out/json", CueCommand::ExportJson);
        let outcome = oracle.run_reference(&case).unwrap();
        assert!(outcome.passed, "stderr: {}", outcome.stderr);

        let expected = CaseOutcome::ok("{\"b\":\"hi\",\"a\":3}\n", 1.0);
        let diff = oracle.compare_outcomes("inline_sum", CueCommand::ExportJson, &expected, &outcome);
        assert!(diff.matches, "diff: {:?}", diff.diff_summary);
        assert_eq!(diff.kind, DiffKind::JsonStructuralMatch);

        // Verify disk fixture against intar-dev if present
        let intar_dir = Path::new("/home/antigravity/fixtures/intar-dev");
        if intar_dir.exists() {
            let disk_case = TestCaseInput::disk("intar_root", intar_dir, ".", CueCommand::ExportJson);
            let disk_out = oracle.run_reference(&disk_case).unwrap();
            assert!(disk_out.passed, "intar-dev export failed: {}", disk_out.stderr);
        }
    }
}
