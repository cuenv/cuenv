//! CI Pipeline Runner Module
//!
//! Executes CI pipelines locally or in CI environments with:
//! - Parallel task execution with bounded concurrency
//! - Progress reporting (terminal or GitHub Check Runs)
//! - Clear rejection for unsupported local runner flags

use super::args::CiArgs;
use crate::providers::{self, ProviderOptions};
use cuenv_ci::executor::{ReportSink, RunCiRequest, TaskSelection};
use cuenv_ci::{discovery, executor};
use cuenv_core::Result;

/// Execute runner mode - run the pipeline.
///
/// # Arguments
/// * `args` - CLI arguments
///
/// # Errors
///
/// Returns error if pipeline execution fails.
pub async fn execute_runner(args: &CiArgs) -> Result<()> {
    let provider = providers::resolve_ci_provider(ProviderOptions {
        context_file: args.context_file.clone(),
        from_ref: args.from.clone(),
    })?;
    let effective_path = resolve_path_filter(&args.path)?;
    let report_sink = resolve_report_sink(args);

    executor::run_ci(RunCiRequest {
        provider,
        dry_run: if args.dry_run {
            cuenv_core::DryRun::Yes
        } else {
            cuenv_core::DryRun::No
        },
        task_selection: if args.all {
            TaskSelection::All
        } else {
            TaskSelection::Affected
        },
        specific_pipeline: args.pipeline.clone(),
        environment: args.environment.clone(),
        path_filter: effective_path,
        max_parallel: args.effective_jobs(),
        shard: args.shard,
        plan_output: args.plan_format.map(|format| executor::PlanOutput {
            format: format.into(),
            destination: args.output.clone(),
        }),
        report_sink,
    })
    .await
}

fn resolve_report_sink(args: &CiArgs) -> ReportSink {
    if let Some(path) = &args.report_output {
        return ReportSink::StrictFile(path.clone());
    }
    #[cfg(unix)]
    if let Some(fd) = args.report_fd {
        return ReportSink::StrictFd(fd);
    }
    ReportSink::Default
}

/// Resolve the path filter to be relative to the module root.
///
/// When the user specifies `--path .`, this should mean "the current directory"
/// relative to the module root, not "no filter".
fn resolve_path_filter(path: &str) -> Result<Option<String>> {
    let cwd =
        std::env::current_dir().map_err(|e| cuenv_core::Error::io("get current directory", e))?;

    let Some(module_root) = discovery::find_cue_module_root(&cwd) else {
        // If we can't find the module root, let run_ci handle it (will fail with proper error)
        return Ok(Some(path.to_string()));
    };

    // Canonicalize both paths for reliable comparison
    let cwd_canon = cwd.canonicalize().map_err(|e| {
        cuenv_core::Error::io_with_path("canonicalize current directory", cwd.clone(), e)
    })?;

    let module_root_canon = module_root.canonicalize().map_err(|e| {
        cuenv_core::Error::io_with_path("canonicalize module root", module_root.clone(), e)
    })?;

    // If at the module root, "." means "all projects" (no filter)
    if cwd_canon == module_root_canon && path == "." {
        return Ok(None);
    }

    // If path is ".", resolve it to cwd relative to module root
    if path == "." {
        let relative = cwd_canon.strip_prefix(&module_root_canon).map_err(|_| {
            cuenv_core::Error::configuration(format!(
                "Current directory '{}' is not inside module root '{}'",
                cwd.display(),
                module_root.display()
            ))
        })?;
        return Ok(Some(relative.to_string_lossy().to_string()));
    }

    // For explicit paths, resolve relative to cwd, then relative to module root
    let absolute_path = if std::path::Path::new(path).is_absolute() {
        std::path::PathBuf::from(path)
    } else {
        cwd.join(path)
    };

    if !absolute_path.exists() {
        return Err(cuenv_core::Error::configuration(format!(
            "Path '{}' does not exist",
            path
        )));
    }

    let absolute_canon = absolute_path.canonicalize().map_err(|e| {
        cuenv_core::Error::io_with_path("canonicalize path", absolute_path.clone(), e)
    })?;

    let relative = absolute_canon
        .strip_prefix(&module_root_canon)
        .map_err(|_| {
            cuenv_core::Error::configuration(format!(
                "Path '{}' is not inside module root '{}'",
                path,
                module_root.display()
            ))
        })?;

    // Return the path relative to module root
    Ok(Some(relative.to_string_lossy().to_string()))
}
