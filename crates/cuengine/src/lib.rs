//! CUE evaluation on rscue
//!
//! This crate evaluates CUE modules and packages in process, with the Rust
//! evaluator of this workspace: no Go toolchain, no foreign calls. It loads
//! the instances of a module, evaluates each in turn, and returns their JSON
//! together with the source positions and references callers ask for.

pub mod error;
mod module;
mod native;

/// Module evaluation on rscue, without the evaluation timeout.
#[doc(hidden)]
pub use native::evaluate_module as evaluate_module_native;

pub use error::{CueEngineError, Diagnostic, DiagnosticKind, FailedInstance, Result};
pub use module::{
    AncestorInstance, DEFAULT_MODULE_EVAL_TIMEOUT, EVAL_TIMEOUT_ENV_VAR, FieldMeta,
    ImportedInstance, InstanceFailures, InstanceSources, InstanceText, ModuleDeclaration,
    ModuleDependencyVersion, ModuleEvalOptions, ModuleResult, PackageScope, SkippedDirectories,
    SkippedDirectory, SkippedReason, SourcesRequest, UnifySource, evaluate_cue_file,
    evaluate_cue_package, evaluate_cue_package_typed, evaluate_module, evaluation_timeout,
    instance_sources, instance_sources_with, module_declaration, module_dependency_version,
};
