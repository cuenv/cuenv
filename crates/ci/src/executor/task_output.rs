//! The outcome of one CI task.

use std::collections::HashMap;

/// Output from task execution
#[derive(Debug, Clone)]
pub struct TaskOutput {
    /// Task ID
    pub task_id: String,
    /// Process exit code
    pub exit_code: i32,
    /// Captured stdout
    pub stdout: String,
    /// Captured stderr
    pub stderr: String,
    /// Whether the task succeeded
    pub success: bool,
    /// Whether result was from cache
    pub from_cache: bool,
    /// Execution duration in milliseconds
    pub duration_ms: u64,
    /// Resolved capture values extracted from output
    pub captures: HashMap<String, String>,
}

impl cuenv_task_exec::graph_walk::WalkOutcome for TaskOutput {
    fn is_success(&self) -> bool {
        self.success
    }
}

impl TaskOutput {
    /// Create a cached result (no actual execution)
    #[must_use]
    pub fn from_cache(task_id: String, duration_ms: u64) -> Self {
        Self {
            task_id,
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
            success: true,
            from_cache: true,
            duration_ms,
            captures: HashMap::new(),
        }
    }

    /// Create a dry-run result
    #[must_use]
    pub fn dry_run(task_id: String) -> Self {
        Self {
            task_id,
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
            success: true,
            from_cache: false,
            duration_ms: 0,
            captures: HashMap::new(),
        }
    }
}
