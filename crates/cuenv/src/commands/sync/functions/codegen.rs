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

/// How formatters treat generated files: `--check` and `--diff` only inspect
/// them, so neither may rewrite a file in place.
fn format_mode(options: CodegenSyncOptions) -> FormatMode {
    if options.should_check() {
        FormatMode::Check
    } else {
        FormatMode::Fix
    }
}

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

    let sync_result = cuenv_codegen::sync_files(&cuenv_codegen::SyncRequest {
        project_root: dir_path,
        project_name: &manifest.name,
        codegen_config,
        options,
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

    // Run formatters on files that were actually written, or all configured files in check/dry-run.
    let files_to_format: Vec<PathBuf> = if options.dry_run.is_dry_run() || options.should_check() {
        // In dry-run and check mode, inspect all configured files.
        codegen_config
            .files
            .keys()
            .map(|p| dir_path.join(p))
            .collect()
    } else {
        // Format only the files that were actually written
        sync_result.written_files.clone()
    };

    let format_result = match &manifest.formatters {
        Some(formatters_config) if !files_to_format.is_empty() => {
            format_codegen_files(
                CodegenFormatRequest {
                    context,
                    files: &files_to_format,
                },
                formatters_config,
            )
            .await?
        }
        _ => String::new(),
    };

    // Combine results
    if format_result.is_empty() {
        Ok(sync_result.output)
    } else {
        Ok(format!("{}\n\n{format_result}", sync_result.output))
    }
}

struct CodegenFormatRequest<'request> {
    context: &'request CodegenSyncContext<'request>,
    files: &'request [PathBuf],
}

/// Run the configured formatters on codegen files in the project environment.
async fn format_codegen_files(
    request: CodegenFormatRequest<'_>,
    formatters_config: &Formatters,
) -> Result<String> {
    let CodegenFormatRequest { context, files } = request;
    let options = context.options;

    // Formatters do not run in dry-run mode, so there is no environment to resolve.
    let environments = if options.dry_run.is_dry_run() {
        FormatterEnvironments::inherited()
    } else {
        FormatterEnvironments::resolve(
            ProjectEnvironmentRequest {
                path: context.path,
                package: context.package,
                environment_override: None,
            },
            &formatters::enabled_formatter_commands(formatters_config),
            context.executor,
        )
        .await?
    };

    let mode = format_mode(options);
    let file_refs: Vec<&Path> = files.iter().map(PathBuf::as_path).collect();
    formatters::format_generated_files(
        &file_refs,
        formatters_config,
        &FormatterContext {
            project_root: context.dir_path,
            dry_run: options.dry_run,
            mode,
            environments: &environments,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use cuenv_core::DryRun;

    const WRITE: CodegenSyncOptions = CodegenSyncOptions {
        dry_run: DryRun::No,
        check: false,
        diff: false,
    };

    #[test]
    fn diff_formats_in_check_mode_without_rewriting() {
        let options = CodegenSyncOptions {
            diff: true,
            ..WRITE
        };
        assert_eq!(format_mode(options), FormatMode::Check);
    }

    #[test]
    fn check_formats_in_check_mode() {
        let options = CodegenSyncOptions {
            check: true,
            ..WRITE
        };
        assert_eq!(format_mode(options), FormatMode::Check);
    }

    #[test]
    fn write_formats_in_fix_mode() {
        assert_eq!(format_mode(WRITE), FormatMode::Fix);
    }
}
