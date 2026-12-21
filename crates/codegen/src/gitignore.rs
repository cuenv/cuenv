//! The `cuenv codegen` section of `.gitignore`.

use crate::sync::{SyncOptions, SyncRequest};
use cuenv_core::Result;
use cuenv_ignore::{FileStatus, IgnoreFiles, IgnoreSection, WriteMode};
use std::path::Path;

/// Sync the `cuenv codegen` `.gitignore` section, returning any paths that
/// drifted. Drift is only reported in check mode (dry-run previews are not
/// failures), mirroring the per-file drift semantics.
pub fn sync_entries(
    output_lines: &mut Vec<String>,
    request: &SyncRequest<'_>,
) -> Result<Vec<String>> {
    let project_root = request.project_root;
    let options = request.options;
    let patterns: Vec<String> = request
        .codegen_config
        .files
        .iter()
        .filter(|(_, file_def)| file_def.gitignore)
        .map(|(path, _)| path.clone())
        .collect();

    if patterns.is_empty() && !has_codegen_section(project_root)? {
        return Ok(Vec::new());
    }

    let result = IgnoreFiles::builder()
        .directory(project_root)
        .dry_run(write_mode(options))
        .section(IgnoreSection::new("cuenv codegen").patterns(patterns))
        .generate()
        .map_err(|e| cuenv_core::Error::configuration(e.to_string()))?;

    let mut drift_paths = Vec::new();
    for file in result.files {
        match file.status {
            FileStatus::Created | FileStatus::Updated => {
                output_lines.push(format!("  Updated: {}", file.filename));
            }
            FileStatus::Unchanged => {
                output_lines.push(format!("  OK: {}", file.filename));
            }
            FileStatus::WouldCreate | FileStatus::WouldUpdate => {
                let action = if options.should_check() {
                    "Out of sync"
                } else {
                    "Would update"
                };
                output_lines.push(format!("  {action}: {}", file.filename));
                if options.should_check() {
                    drift_paths.push(file.filename);
                }
            }
        }
    }

    Ok(drift_paths)
}

fn write_mode(options: SyncOptions) -> WriteMode {
    if options.dry_run.is_dry_run() || options.should_check() {
        WriteMode::DryRun
    } else {
        WriteMode::Write
    }
}

fn has_codegen_section(project_root: &Path) -> Result<bool> {
    let path = project_root.join(".gitignore");
    match std::fs::read_to_string(&path) {
        Ok(content) => Ok(content.lines().any(|line| line == "# BEGIN cuenv codegen")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(cuenv_core::Error::io_with_path("read .gitignore", path, e)),
    }
}
