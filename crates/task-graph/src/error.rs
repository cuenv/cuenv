//! Error types for task graph operations.

use std::fmt;

/// Result type for task graph operations.
pub type Result<T> = std::result::Result<T, Error>;

/// Errors that can occur during task graph operations.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Error {
    /// A dependency cycle was detected in the graph.
    CycleDetected {
        /// Human-readable description of the cycle.
        message: String,
    },

    /// A task depends on another task that doesn't exist.
    MissingDependency {
        /// The task that has the missing dependency.
        task: String,
        /// The name of the missing dependency.
        dependency: String,
    },

    /// Multiple missing dependencies were found.
    MissingDependencies {
        /// List of (task, missing_dependency) pairs.
        missing: Vec<(String, String)>,
    },

    /// Failed to perform topological sort.
    TopologicalSortFailed {
        /// Reason for the failure.
        reason: String,
    },

    /// A task names a cleanup that cannot run as one.
    InvalidCleanup {
        /// The first task that names the cleanup.
        task: String,
        /// The cleanup it names.
        cleanup: String,
        /// Why the cleanup cannot run.
        reason: String,
    },

    /// A node name is used by different kinds (e.g., task and image both named "api").
    DuplicateNodeName {
        /// The colliding name.
        name: String,
        /// The kind of the existing node.
        existing_kind: String,
        /// The kind of the new node being added.
        new_kind: String,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CycleDetected { message } => {
                write!(f, "Cycle detected in task graph: {message}")
            }
            Self::MissingDependency { task, dependency } => {
                write!(f, "Task '{task}' depends on missing task '{dependency}'")
            }
            Self::MissingDependencies { missing } => {
                let list = missing
                    .iter()
                    .map(|(task, dep)| format!("Task '{task}' depends on missing task '{dep}'"))
                    .collect::<Vec<_>>()
                    .join(", ");
                write!(f, "Missing dependencies: {list}")
            }
            Self::TopologicalSortFailed { reason } => {
                write!(f, "Failed to sort tasks topologically: {reason}")
            }
            Self::InvalidCleanup {
                task,
                cleanup,
                reason,
            } => {
                write!(f, "Task '{task}' names cleanup '{cleanup}': {reason}")
            }
            Self::DuplicateNodeName {
                name,
                existing_kind,
                new_kind,
            } => {
                write!(
                    f,
                    "Node name '{name}' is already used by a {existing_kind}; cannot add as {new_kind}"
                )
            }
        }
    }
}

impl std::error::Error for Error {}
