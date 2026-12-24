//! CI Pipeline Execution Module
//!
//! Provides three modalities for CI pipeline management:
//!
//! 1. **Unified Runner** (`cuenv ci --pipeline <name>`)
//!    - Runs pipelines locally or in CI environments identically
//!    - Local parallel process execution with bounded concurrency
//!    - Reports to GitHub Check Runs with live updates
//!
//! 2. **Dynamic Export** (`cuenv ci --pipeline <name> --export <format>`)
//!    - Generates pipeline YAML to stdout or file
//!    - Supports: buildkite, gitlab, github-actions, circleci
//!
//! 3. **Static Sync** (via `cuenv sync ci`)
//!    - Generates workflow files with thin/expanded modes
//!    - Configurable per-pipeline in env.cue

mod args;
#[cfg(unix)]
mod events;
mod exporter;
mod runner;

pub use args::{CiArgs, ExportFormat};

use cuenv_core::Result;

/// The only package CI evaluates.
const DEFAULT_CI_PACKAGE: &str = "cuenv";

/// Execute CI command based on arguments.
///
/// Routes to either:
/// - Export mode: Generate pipeline YAML
/// - Runner mode: Execute pipeline locally/in CI
///
/// # Errors
///
/// Returns error if pipeline execution fails, export fails, or configuration is invalid.
pub async fn execute_ci(args: CiArgs) -> Result<()> {
    // Discovery, configuration, imports, triggers and the generated workflows
    // all read the `cuenv` package, so no other package can be honoured.
    // Refuse it before anything is selected, run or written, rather than run
    // the `cuenv` projects while saying another package was asked for.
    if args.package != DEFAULT_CI_PACKAGE {
        return Err(cuenv_core::Error::configuration(format!(
            "`cuenv ci` evaluates the `{DEFAULT_CI_PACKAGE}` package only; `--package {}` is not supported",
            args.package
        )));
    }
    // Harden any inherited --report-fd immediately before CUE evaluation,
    // autosync recovery, hooks, or tasks can spawn child processes.
    #[cfg(unix)]
    if let Some(fd) = args.report_fd {
        cuenv_ci::executor::harden_report_fd(fd)?;
    }
    #[cfg(unix)]
    let events = match args.events_fd {
        Some(fd) => events::EventStream::start(cuenv_ci::executor::prepare_events_fd(fd)?),
        None => None,
    };

    // CI evaluates every project on its own; bring scripts.gen.cue, which is
    // not committed, up to date first.
    if let Ok(cwd) = std::env::current_dir() {
        super::autosync::recover_module(&cwd, "cuenv");
    }

    // Export mode: generate pipeline YAML
    if let Some(format) = args.export {
        return exporter::execute_export(&args, format).await;
    }

    // Runner mode: execute pipeline
    let result = runner::execute_runner(&args).await;
    #[cfg(unix)]
    if let Some(events) = events {
        events.finish(events::RunOutcome::of(&result)).await;
    }
    result
}
