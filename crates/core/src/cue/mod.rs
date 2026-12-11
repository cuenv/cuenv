//! CUE utilities and pure-Rust CUE evaluation engine powered by `rscue`.

pub mod discovery;

mod directories;
mod engine;
pub mod error;
mod export;
mod metadata;
mod paths;
mod sources;
mod task_names;
mod types;
mod vfs;

#[cfg(test)]
mod tests;

pub use engine::{
    evaluate_cue_file, evaluate_cue_package, evaluate_cue_package_typed, evaluate_module,
    evaluation_timeout, get_bridge_version,
};
pub use error::{
    CueEngineError, Diagnostic, DiagnosticKind, FailedInstance, FrozenWorkerFailure, Result,
};
pub use sources::{instance_sources, instance_sources_with, module_dependency_version};
pub use types::{
    AncestorInstance, DEFAULT_MODULE_EVAL_TIMEOUT, EVAL_TIMEOUT_ENV_VAR, FieldMeta,
    ImportedInstance, InstanceFailures, InstanceSources, InstanceText, ModuleDependencyVersion,
    ModuleEvalOptions, ModuleResult, PackageScope, SkippedDirectories, SkippedDirectory,
    SkippedReason, SourcesRequest, UnifySource,
};
