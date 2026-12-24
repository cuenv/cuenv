//! Codegen sync operations.

use crate::commands::CommandExecutor;
use crate::commands::exec::ProjectEnvironmentRequest;
use crate::commands::sync::formatters::{
    self, FormatMode, FormatterContext, FormatterEnvironments,
};
use cuenv_core::Result;
use cuenv_core::manifest::{Formatters, Project};
use std::path::{Path, PathBuf};
use tracing::instrument;

pub use cuenv_codegen::SyncOptions as CodegenSyncOptions;

/// Request for syncing codegen for a single path.
#[derive(Debug)]
pub struct CodegenSyncRequest<'request> {
    /// Path to the CUE module or project directory.
    pub path: &'request str,
    /// CUE package name to evaluate.
    pub package: &'request str,
    /// Sync options.
    pub options: CodegenSyncOptions,
}

struct CodegenSyncContext<'context> {
    dir_path: &'context Path,
    path: &'context str,
    package: &'context str,
    options: CodegenSyncOptions,
    executor: &'context CommandExecutor,
}

/// Load Project configuration from CUE using module-wide evaluation.
fn load_project_config(path: &Path, executor: &CommandExecutor) -> Result<Project> {
    let (instance, _module_root) = load_instance_at_path(path, executor)?;
    instance.deserialize()
}

/// Load a CUE instance at the given path using module-wide evaluation.
/// Returns the instance and the module root path.
///
/// Uses the executor's cached module evaluation.
fn load_instance_at_path(
    path: &Path,
    executor: &CommandExecutor,
) -> Result<(cuenv_core::module::Instance, PathBuf)> {
    let target_path = path
        .canonicalize()
        .map_err(|e| cuenv_core::Error::io_with_path("canonicalize path", path.to_path_buf(), e))?;

    tracing::debug!("Using cached module evaluation from executor");
    let module = executor.module(&target_path)?;
    let relative_path = crate::commands::relative_path_from_root(&module.root, &target_path);

    let instance = module.get(&relative_path).ok_or_else(|| {
        cuenv_core::Error::configuration(format!(
            "No CUE instance found at path: {} (relative: {})",
            target_path.display(),
            relative_path.display()
        ))
    })?;

    Ok((instance.clone(), module.root.clone()))
}

/// Execute the sync codegen command for a single project.
///
/// Syncs codegen-generated files for the project at the specified path.
///
/// Uses the executor's cached module evaluation.
///
/// # Errors
///
/// Returns an error if CUE evaluation fails or file operations fail.
#[instrument(name = "sync_codegen", skip(executor))]
pub async fn execute_sync_codegen(
    request: CodegenSyncRequest<'_>,
    executor: &CommandExecutor,
) -> Result<String> {
    tracing::info!("Starting sync codegen command");

    let dir_path = Path::new(request.path);
    let context = CodegenSyncContext {
        dir_path,
        path: request.path,
        package: request.package,
        options: request.options,
        executor,
    };
    execute_sync_codegen_local(&context).await
}

/// Sync codegen for the local project only
async fn execute_sync_codegen_local(context: &CodegenSyncContext<'_>) -> Result<String> {
    let dir_path = context.dir_path;
    let options = context.options;
    let executor = context.executor;
    let manifest: Project = load_project_config(dir_path, executor)?;

    let Some(codegen_config) = &manifest.codegen else {
        return Ok("No codegen configuration found in this project.".to_string());
    };

    // Formatters rewrite files in place, so each generated file is formatted
    // as a copy before anything is compared or written. The formatted content
    // is what a sync writes and what `--check` and `--diff` compare, so the
    // two always agree. A dry run runs no formatter: there is no environment
    // to resolve for it.
    let formatter = match &manifest.formatters {
        Some(formatters_config) if !options.dry_run.is_dry_run() => {
            let environments = FormatterEnvironments::resolve(
                ProjectEnvironmentRequest {
                    path: context.path,
                    package: context.package,
                    environment_override: None,
                },
                &formatters::enabled_formatter_commands(formatters_config),
                executor,
            )
            .await?;
            Some(StagedFormatter {
                project_root: dir_path,
                formatters: formatters_config,
                environments,
            })
        }
        _ => None,
    };

    let sync_result = cuenv_codegen::sync_files(&cuenv_codegen::SyncRequest {
        project_root: dir_path,
        project_name: &manifest.name,
        codegen_config,
        options,
        formatter: formatter
            .as_ref()
            .map(|formatter| formatter as &dyn cuenv_codegen::ContentFormatter),
    })?;

    if !sync_result.drift_paths.is_empty() {
        let drift_list = sync_result
            .drift_paths
            .iter()
            .map(|path| format!("  {path}"))
            .collect::<Vec<_>>()
            .join("\n");
        // Keep the per-file output (including `--diff` hunks) ahead of the
        // drift summary; it is the only place the diffs are rendered.
        let details = if sync_result.output.is_empty() {
            String::new()
        } else {
            format!("{}\n\n", sync_result.output)
        };
        return Err(cuenv_core::Error::configuration(format!(
            "{details}Generated files are out of sync. Run 'cuenv sync codegen' to update:\n{drift_list}"
        )));
    }

    Ok(sync_result.output)
}

/// Runs the project's formatters on a generated file's content.
///
/// The content is written to a scratch directory inside the project, so the
/// formatter finds the same configuration files it would beside the real
/// file, formatted there, and read back. The real file is never touched.
struct StagedFormatter<'formatter> {
    project_root: &'formatter Path,
    formatters: &'formatter Formatters,
    environments: FormatterEnvironments,
}

impl std::fmt::Debug for StagedFormatter<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StagedFormatter")
            .field("project_root", &self.project_root)
            .finish_non_exhaustive()
    }
}

impl cuenv_codegen::ContentFormatter for StagedFormatter<'_> {
    fn format(&self, path: &str, content: &str) -> Result<String> {
        let scratch = tempfile::Builder::new()
            .prefix(".cuenv-format-")
            .tempdir_in(self.project_root)
            .map_err(|e| {
                cuenv_core::Error::io_with_path(
                    "create formatting directory",
                    self.project_root.to_path_buf(),
                    e,
                )
            })?;
        let staged = scratch.path().join(path);
        if let Some(parent) = staged.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                cuenv_core::Error::io_with_path("stage generated file", parent.to_path_buf(), e)
            })?;
        }
        std::fs::write(&staged, content).map_err(|e| {
            cuenv_core::Error::io_with_path("stage generated file", staged.clone(), e)
        })?;
        formatters::format_generated_files(
            &[staged.as_path()],
            self.formatters,
            &FormatterContext {
                project_root: scratch.path(),
                dry_run: cuenv_core::DryRun::No,
                mode: FormatMode::Fix,
                environments: &self.environments,
            },
        )?;
        std::fs::read_to_string(&staged)
            .map_err(|e| cuenv_core::Error::io_with_path("read formatted file", staged, e))
    }
}
