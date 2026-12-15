//! Typed loader and query helpers for `/home/antigravity/fixtures/baseline.json`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Default path to the generated Go `cue` baseline inventory.
pub const DEFAULT_BASELINE_PATH: &str = "/home/antigravity/fixtures/baseline.json";

/// Errors returned while loading or querying [`BaselineReport`].
#[derive(Debug, Error)]
pub enum BaselineError {
    #[error("failed to read baseline inventory '{}': {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse baseline JSON '{}': {source}", path.display())]
    Parse {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

/// Complete Go `cue` baseline inventory across reference repositories.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BaselineReport {
    pub cue_version: String,
    pub generated_at: String,
    pub total_wall_seconds: f64,
    pub cached_cuenv_modules: Vec<String>,
    pub repos: BTreeMap<String, RepoBaseline>,
}

/// Per-repository package evaluation inventory.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RepoBaseline {
    pub repo: String,
    pub path: PathBuf,
    pub packages: Vec<PackageBaseline>,
    #[serde(default)]
    pub tartan_types: Option<TartanTypesBaseline>,
    #[serde(default)]
    pub schema_compat: Option<SchemaCompatBaseline>,
}

/// Evaluation results for a single package target inside a repository.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PackageBaseline {
    pub target: String,
    pub packages: Vec<String>,
    pub export: CommandOutcome,
    pub eval: CommandOutcome,
    pub vet: CommandOutcome,
    pub failure_category: Option<String>,
    #[serde(default)]
    pub module_root: Option<PathBuf>,
}

/// Result and timing of a single `cue` CLI invocation.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CommandOutcome {
    pub ok: bool,
    pub exit_code: i32,
    pub elapsed_ms: f64,
    pub stdout_bytes: usize,
    pub error_summary: Option<String>,
}

/// `tartan/cue/types` valid & invalid testdata results.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TartanTypesBaseline {
    pub module_root: PathBuf,
    pub valid_cases: Vec<TartanCaseBaseline>,
    pub invalid_cases: Vec<TartanCaseBaseline>,
    pub test_sh_ok: bool,
    pub test_sh_summary: String,
}

/// Individual `tartan` test case outcome.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TartanCaseBaseline {
    pub file: String,
    pub ok: bool,
    pub exit_code: i32,
    pub elapsed_ms: f64,
    pub stdout_bytes: usize,
    pub error_summary: Option<String>,
    #[serde(default)]
    pub rejected_as_expected: Option<bool>,
}

/// `cuenv` schema compatibility testdata results.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SchemaCompatBaseline {
    pub accept: Vec<CompatCaseBaseline>,
    pub reject: Vec<CompatCaseBaseline>,
}

/// Individual `cuenv` schema-compat test case outcome.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CompatCaseBaseline {
    pub target: String,
    pub ok: bool,
    pub exit_code: i32,
    pub elapsed_ms: f64,
    pub stdout_bytes: usize,
    pub error_summary: Option<String>,
    #[serde(default)]
    pub rejected_as_expected: Option<bool>,
}

/// Concrete target descriptor derived from a [`BaselineReport`].
#[derive(Clone, Debug, PartialEq)]
pub struct BaselineTarget {
    pub repo: String,
    pub work_dir: PathBuf,
    pub target: String,
    pub go_export_ms: f64,
    pub go_stdout_bytes: usize,
}

impl BaselineReport {
    /// Loads the baseline report from [`DEFAULT_BASELINE_PATH`].
    pub fn load_default() -> Result<Self, BaselineError> {
        Self::load_from_path(DEFAULT_BASELINE_PATH)
    }

    /// Loads the baseline report from a custom JSON file path.
    pub fn load_from_path(path: impl AsRef<Path>) -> Result<Self, BaselineError> {
        let path_ref = path.as_ref();
        let raw = std::fs::read_to_string(path_ref).map_err(|source| BaselineError::Io {
            path: path_ref.to_path_buf(),
            source,
        })?;
        serde_json::from_str(&raw).map_err(|source| BaselineError::Parse {
            path: path_ref.to_path_buf(),
            source,
        })
    }

    /// Returns all package targets where Go `cue export --out json` succeeded.
    #[must_use]
    pub fn passing_export_targets(&self) -> Vec<BaselineTarget> {
        let mut out = Vec::new();
        for (repo_name, repo) in &self.repos {
            for pkg in &repo.packages {
                if pkg.export.ok {
                    let work_dir = match &pkg.module_root {
                        Some(sub) => repo.path.join(sub),
                        None => repo.path.clone(),
                    };
                    out.push(BaselineTarget {
                        repo: repo_name.clone(),
                        work_dir,
                        target: pkg.target.clone(),
                        go_export_ms: pkg.export.elapsed_ms,
                        go_stdout_bytes: pkg.export.stdout_bytes,
                    });
                }
            }
        }
        out
    }

    /// Returns all package targets where Go `cue export --out json` failed, paired with reason.
    #[must_use]
    pub fn failing_export_targets(&self) -> Vec<(BaselineTarget, Option<String>)> {
        let mut out = Vec::new();
        for (repo_name, repo) in &self.repos {
            for pkg in &repo.packages {
                if !pkg.export.ok {
                    let work_dir = match &pkg.module_root {
                        Some(sub) => repo.path.join(sub),
                        None => repo.path.clone(),
                    };
                    out.push((
                        BaselineTarget {
                            repo: repo_name.clone(),
                            work_dir,
                            target: pkg.target.clone(),
                            go_export_ms: pkg.export.elapsed_ms,
                            go_stdout_bytes: pkg.export.stdout_bytes,
                        },
                        pkg.failure_category.clone(),
                    ));
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_default_baseline_if_present() {
        let path = Path::new(DEFAULT_BASELINE_PATH);
        if !path.exists() {
            return;
        }
        let report = BaselineReport::load_from_path(path).expect("baseline.json should parse");
        assert!(report.cue_version.contains("cue version"));
        assert!(report.repos.contains_key("rawkode-academy"));
        assert!(report.repos.contains_key("cuenv"));
        assert!(report.repos.contains_key("intar-dev"));

        let passing = report.passing_export_targets();
        assert!(
            passing.len() >= 130,
            "expected >= 130 passing export targets, got {}",
            passing.len()
        );
        let failing = report.failing_export_targets();
        assert!(!failing.is_empty());
    }
}
