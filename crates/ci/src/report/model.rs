//! Data types for completed CI pipeline reports.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

/// Current schema version for [`PipelineReport`].
pub const REPORT_SCHEMA_VERSION: &str = "1";

fn default_schema_version() -> String {
    REPORT_SCHEMA_VERSION.to_string()
}

/// How tasks were selected for a pipeline report.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReportSelection {
    /// One or more pipeline tasks were selected and executed.
    Executed,
    /// A valid base comparison found no affected tasks for this pipeline.
    NoAffectedTasks,
}

/// Final pipeline report for a completed execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipelineReport {
    /// Report schema version (defaults to `"1"`).
    #[serde(default = "default_schema_version")]
    pub schema_version: String,
    /// Report format / cuenv version.
    pub version: String,
    /// Project directory path display string.
    pub project: String,
    /// Stable CUE project name (`config.name`), when declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
    /// Pipeline name.
    pub pipeline: String,
    /// How tasks were selected for this report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<ReportSelection>,
    /// Execution context (CI provider, event, etc.).
    pub context: ContextReport,
    /// When the pipeline started.
    pub started_at: DateTime<Utc>,
    /// When the pipeline completed.
    pub completed_at: Option<DateTime<Utc>>,
    /// Total duration in milliseconds.
    pub duration_ms: Option<u64>,
    /// Overall pipeline status.
    pub status: PipelineStatus,
    /// Individual task reports.
    pub tasks: Vec<TaskReport>,
    /// Resolved pipeline annotations (key-value pairs surfaced in reports).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub annotations: HashMap<String, String>,
}

impl PipelineReport {
    /// Get the number of cache hits.
    #[must_use]
    pub fn cache_hits(&self) -> usize {
        self.tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Cached)
            .count()
    }
}

/// CI execution context information.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextReport {
    /// CI provider name (github, buildkite, etc.).
    pub provider: String,
    /// Event type (push, pull_request, etc.).
    pub event: String,
    /// Current ref name (branch or tag).
    pub ref_name: String,
    /// Base ref for comparison (for PRs).
    pub base_ref: Option<String>,
    /// Base commit SHA for comparison, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_sha: Option<String>,
    /// Git commit SHA.
    pub sha: String,
    /// List of changed files. Empty when the run had no base.
    pub changed_files: Vec<String>,
    /// Why the run was compared with nothing, when it had no base. Every
    /// task of the pipeline ran then, whatever `changed_files` holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_base: Option<String>,
    /// Opaque correlation metadata supplied by the CI context.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
}

/// Individual task execution report.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskReport {
    /// Task name.
    pub name: String,
    /// Task completion status.
    pub status: TaskStatus,
    /// Execution duration in milliseconds.
    pub duration_ms: u64,
    /// Process exit code (if applicable).
    pub exit_code: Option<i32>,
    /// Input files that matched.
    pub inputs_matched: Vec<String>,
    /// Cache key used.
    pub cache_key: Option<String>,
    /// Output files produced.
    pub outputs: Vec<String>,
    /// Resolved capture values from task output.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub captures: HashMap<String, String>,
}

/// Task completion status.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TaskStatus {
    /// Task completed successfully.
    Success,
    /// Task failed.
    Failed,
    /// Task was restored from cache.
    Cached,
    /// Task was skipped.
    Skipped,
}

/// Overall pipeline status.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum PipelineStatus {
    /// Pipeline is pending execution.
    Pending,
    /// Pipeline completed successfully.
    Success,
    /// Pipeline failed.
    Failed,
    /// Pipeline partially completed.
    Partial,
}

/// Opaque handle for a check run (provider specific).
#[derive(Debug, Clone)]
pub struct CheckHandle {
    /// Provider-specific identifier.
    pub id: String,
}
