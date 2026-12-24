//! Task DTO types matching the CUE schema.
//!
//! # Task API v2
//!
//! Users annotate tasks with their type to unlock specific semantics:
//! - [`Task`]: Single command or script
//! - [`TaskGroup`]: Parallel execution (all children run concurrently)
//! - Sequences (`Vec<TaskNode>`): Sequential execution (steps run in order)
//!
//! Execution behavior (command resolution, affected-detection, graph
//! building) lives in `cuenv-core`; this module holds the serde types and
//! pure accessors only.

mod cache_policy;
mod capture_types;
mod changed_files;
mod dependency;
mod group;
mod hermetic;
mod inputs;
mod lock;
mod node;
mod output_style;
mod params;
mod resolver;
mod retry;
mod script_file;
mod shell;
mod task;

pub use cache_policy::{TaskCacheMode, TaskCachePolicy};
pub use capture_types::{CaptureSource, TaskCapture, TaskCaptureRef};
pub use changed_files::{CHANGED_FILES_PREFIX, ChangedFilesArg, has_changed_files};
pub use dependency::{DependencyKind, TaskDependency};
pub use group::TaskGroup;
pub use hermetic::{Hermetic, HermeticOptions, Sandbox};
pub use inputs::{
    FilesAnchor, FilesReference, Input, InputPattern, MappedInput, Mapping, SourceLocation,
    TaskDirectory, TaskDirectoryBase, TaskOutput, anchored_path_problem, literal_path_prefix,
};
pub use lock::TaskLock;
pub use node::{TaskNode, Tasks};
pub use output_style::OutputStyle;
pub use params::{ParamDef, ParamType, ResolvedArgs, TaskParams};
pub use retry::RetryConfig;
pub use script_file::ScriptFile;
pub use shell::{ScriptShell, Shell, ShellOptionToggle, ShellOptions};
pub use task::Task;
