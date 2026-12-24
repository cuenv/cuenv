//! Task execution engine for cuenv (RFC-0006 phase 3a).
//!
//! Owns graph building, scheduling, process management, caching, and
//! command resolution — extracted from `cuenv-core`, which keeps the task
//! DTOs (re-exported from `cuenv-manifest`), `TaskError`, the `AffectedBy`
//! impls, and the pure output-reference parsing shared with module
//! evaluation.
//!
//! The task DTO types (`Task`, `TaskGroup`, `TaskNode`, `Tasks`, ...) are
//! re-exported here for convenience, mirroring the former
//! `cuenv_core::tasks` module surface.

pub mod cache;
pub mod cache_budget;
pub mod cache_setup;
pub mod captures;
pub mod changed_files;
mod command;
mod command_ext;
pub mod env;
pub mod exec_root;
pub mod executor;
pub mod graph;
pub mod graph_walk;
mod group_dependencies;
mod hermetic_home;
/// Task lookup and resolution across workspaces
pub mod index;
pub mod interrupt;
pub mod output_ledger;
pub mod output_refs;
pub mod output_roots;
pub mod output_stamps;
mod output_transaction;
mod process;
pub mod process_registry;
pub mod remote_cache;
mod result;
pub mod sandbox;
pub mod scope;
mod shell;
pub mod task_lock;
mod workspace;

#[cfg(test)]
pub(crate) mod test_utils;

// Re-export the task DTOs from the leaf manifest crate, mirroring the
// former cuenv_core::tasks surface.
pub use cuenv_manifest::tasks::*;

// The task-domain error stays in cuenv-core (core::Error composes it).
pub use cuenv_core::TaskError;

pub use changed_files::ChangeScope;
pub use command_ext::TaskCommandExt;
pub use executor::*;
pub use graph::*;
pub use index::{IndexedTask, TaskIndex, TaskPath, WorkspaceTask};
pub use output_refs::{
    OutputRefResolver, TaskOutputField, TaskOutputRef, has_output_refs, process_output_refs,
};
pub use process::supervise_tasks_with;
pub use process_registry::global_registry;
pub use result::CacheSource;
pub use scope::{
    ExternalTaskName, ProjectSource, RootProject, ScopeProject, SourcedProject, TaskOwner,
    TaskScope,
};
pub use shell::TaskCommandSpec;
