//! GitHub Actions Workflow Generator
//!
//! Generates static GitHub Actions workflow files from cuenv's intermediate
//! representation (IR). Unlike Buildkite's dynamic pipelines, GitHub Actions
//! requires committed workflow files in `.github/workflows/`.
//!
//! # Example
//!
//! ```
//! use cuenv_github::workflow::GitHubActionsEmitter;
//! use cuenv_ci::emitter::Emitter;
//! use cuenv_ci::ir::IntermediateRepresentation;
//!
//! let emitter = GitHubActionsEmitter::new()
//!     .with_runner("ubuntu-latest")
//!     .with_nix()
//!     .with_cachix("my-cache");
//!
//! let ir = IntermediateRepresentation::new("build");
//! // Single workflow output (implements Emitter trait).
//! let yaml = emitter.emit(&ir)?;
//! assert!(!yaml.is_empty());
//!
//! // Multi-workflow output for projects with multiple pipelines
//! let workflows = emitter.emit_workflows(&ir)?;
//! assert!(workflows.keys().any(|filename| filename.ends_with(".yml")));
//! # Ok::<(), cuenv_ci::emitter::EmitterError>(())
//! ```

pub mod emitter;
pub mod hestia;
pub mod jobs;
pub mod release;
pub mod schema;
pub mod stage_renderer;

pub use emitter::{
    CommandWorkflow, FollowUpJob, GitHubActionsEmitter, GitHubTokenPolicy, ReleaseWorkflowBuilder,
    TokenScope,
};
pub use hestia::{HESTIA_GC_WORKFLOW_FILENAME, build_hestia_gc_workflow};
pub use jobs::{
    ArtifactAggregationJobOptions, CuenvBootstrapJobOptions, CuenvSetup, MatrixJobOptions,
    SimpleJobOptions, TaskExecution,
};
pub use schema::*;
pub use stage_renderer::{GitHubStageRenderer, transform_secret_ref};
