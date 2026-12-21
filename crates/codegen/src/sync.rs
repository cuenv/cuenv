//! Bringing a project directory in line with its codegen configuration.

use crate::content::{format_content, validate_lint};
use crate::gitignore;
use cuenv_core::{DryRun, Result};
use cuenv_manifest::manifest::{CodegenConfig, FileMode};
use similar::TextDiff;
use std::path::{Path, PathBuf};

/// Options controlling codegen sync behavior.
#[derive(Clone, Copy, Debug)]
pub struct SyncOptions {
    /// Show what would be generated without writing files.
    pub dry_run: DryRun,
    /// Check if files are in sync without making changes.
    pub check: bool,
    /// Show diff for files that would change.
    pub diff: bool,
}

impl SyncOptions {
    /// Whether files are only inspected: `--check` and `--diff` both report
    /// drift and never write.
    #[must_use]
    pub const fn should_check(self) -> bool {
        self.check || self.diff
    }
}

/// A request to sync the files of one project's codegen configuration.
#[derive(Debug)]
pub struct SyncRequest<'request> {
    /// Directory the generated file paths are relative to.
    pub project_root: &'request Path,
    /// Project name, used for logging.
    pub project_name: &'request str,
    /// The files to sync.
    pub codegen_config: &'request CodegenConfig,
    /// Sync options.
    pub options: SyncOptions,
}

/// Result of a codegen sync operation.
#[derive(Debug)]
pub struct SyncResult {
    /// Human-readable output, one line per file (plus any `--diff` hunks).
    pub output: String,
    /// Files that were actually written to disk.
    pub written_files: Vec<PathBuf>,
    /// Paths that check mode found missing or stale. Empty unless drift was
    /// detected (which only happens in check mode). Callers build the
    /// check-mode error directly from these paths, so they never have to
    /// re-parse `output`.
    pub drift_paths: Vec<String>,
}

/// Result of syncing a single codegen file.
///
/// `Written` and `Drift` are mutually exclusive: drift is only ever detected in
/// check/diff mode (where nothing is written), and writes only happen outside
/// those modes. Modelling this as an enum keeps the impossible
/// "written and drifted" state unrepresentable.
enum FileOutcome {
    /// The file was written to disk.
    Written,
    /// Check/diff mode found the file missing or stale.
    Drift,
    /// Nothing to do (already in sync, scaffold exists, or dry-run preview).
    Unchanged,
}

struct FileRequest<'request> {
    output_lines: &'request mut Vec<String>,
    output_path: &'request Path,
    file_path: &'request str,
    content: &'request str,
}

struct WriteRequest<'request> {
    output_path: &'request Path,
    file_path: &'request str,
    content: &'request str,
    mode: &'request str,
}

/// Sync the generated files, and the `.gitignore` entries for them, for a
/// single project.
///
/// # Errors
///
/// Returns an error if a file's lint check or formatting fails, or if reading
/// or writing a file fails.
pub fn sync_files(request: &SyncRequest<'_>) -> Result<SyncResult> {
    let project_root = request.project_root;
    let codegen_config = request.codegen_config;
    let options = request.options;

    let mut output_lines = Vec::new();
    let mut written_files = Vec::new();
    let mut drift_paths = Vec::new();

    for (file_path, file_def) in &codegen_config.files {
        let output_path = project_root.join(file_path);
        validate_lint(file_path, file_def)?;
        let content = format_content(file_def)?;
        let mut file_request = FileRequest {
            output_lines: &mut output_lines,
            output_path: &output_path,
            file_path,
            content: &content,
        };

        let outcome = match file_def.mode {
            FileMode::Managed => sync_managed_file(&mut file_request, options)?,
            FileMode::Scaffold => sync_scaffold_file(&mut file_request, options)?,
        };
        match outcome {
            FileOutcome::Written => written_files.push(output_path),
            FileOutcome::Drift => drift_paths.push(file_path.clone()),
            FileOutcome::Unchanged => {}
        }
    }

    drift_paths.extend(gitignore::sync_entries(&mut output_lines, request)?);

    tracing::info!(
        project = request.project_name,
        files = codegen_config.files.len(),
        written = written_files.len(),
        "Codegen sync complete"
    );

    Ok(SyncResult {
        output: output_lines.join("\n"),
        written_files,
        drift_paths,
    })
}

/// Sync a managed codegen file (always overwritten to match expected content)
///
/// Returns whether the file was written or drift was detected.
fn sync_managed_file(request: &mut FileRequest<'_>, options: SyncOptions) -> Result<FileOutcome> {
    if options.should_check() {
        if request.output_path.exists() {
            let contents = std::fs::read_to_string(request.output_path).map_err(|e| {
                cuenv_core::Error::io_with_path(
                    "read generated file",
                    request.output_path.to_path_buf(),
                    e,
                )
            })?;
            if contents == request.content {
                request
                    .output_lines
                    .push(format!("  OK: {}", request.file_path));
                Ok(FileOutcome::Unchanged)
            } else {
                request
                    .output_lines
                    .push(format!("  Out of sync: {}", request.file_path));
                maybe_push_diff(request, Some(&contents), options);
                Ok(FileOutcome::Drift)
            }
        } else {
            request
                .output_lines
                .push(format!("  Missing: {}", request.file_path));
            maybe_push_diff(request, None, options);
            Ok(FileOutcome::Drift)
        }
    } else if options.dry_run.is_dry_run() {
        if request.output_path.exists() {
            request
                .output_lines
                .push(format!("  Would update: {}", request.file_path));
        } else {
            request
                .output_lines
                .push(format!("  Would create: {}", request.file_path));
        }
        Ok(FileOutcome::Unchanged)
    } else {
        let write_request = WriteRequest {
            output_path: request.output_path,
            file_path: request.file_path,
            content: request.content,
            mode: "managed",
        };
        write_file(&write_request)?;
        request
            .output_lines
            .push(format!("  Generated: {}", request.file_path));
        Ok(FileOutcome::Written)
    }
}

/// Sync a scaffold codegen file (only created if it doesn't exist)
///
/// Returns whether the file was written or drift was detected.
fn sync_scaffold_file(request: &mut FileRequest<'_>, options: SyncOptions) -> Result<FileOutcome> {
    if request.output_path.exists() {
        if !options.dry_run.is_dry_run() && !options.should_check() {
            tracing::debug!(
                "Skipping {} (scaffold mode, file exists)",
                request.file_path
            );
        }
        request
            .output_lines
            .push(format!("  Skipped (exists): {}", request.file_path));
        Ok(FileOutcome::Unchanged)
    } else if options.should_check() {
        request
            .output_lines
            .push(format!("  Missing scaffold: {}", request.file_path));
        maybe_push_diff(request, None, options);
        Ok(FileOutcome::Drift)
    } else if options.dry_run.is_dry_run() {
        request
            .output_lines
            .push(format!("  Would scaffold: {}", request.file_path));
        Ok(FileOutcome::Unchanged)
    } else {
        let write_request = WriteRequest {
            output_path: request.output_path,
            file_path: request.file_path,
            content: request.content,
            mode: "scaffold",
        };
        write_file(&write_request)?;
        request
            .output_lines
            .push(format!("  Scaffolded: {}", request.file_path));
        Ok(FileOutcome::Written)
    }
}

/// Write a codegen file to disk, creating parent directories as needed
fn write_file(request: &WriteRequest<'_>) -> Result<()> {
    let WriteRequest {
        output_path,
        file_path,
        content,
        mode,
    } = *request;
    tracing::debug!(
        file_path = %file_path,
        output_path = %output_path.display(),
        content_len = content.len(),
        "Writing {mode} codegen file"
    );
    if let Some(parent) = output_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            tracing::error!(
                parent = %parent.display(),
                error = %e,
                "Failed to create parent directory"
            );
            cuenv_core::Error::io_with_path(
                format!("create parent directory for {mode} file: {file_path}"),
                parent.to_path_buf(),
                e,
            )
        })?;
    }
    std::fs::write(output_path, content).map_err(|e| {
        tracing::error!(
            output_path = %output_path.display(),
            error = %e,
            "Failed to write {mode} file"
        );
        cuenv_core::Error::io_with_path(
            format!("write {mode} file: {file_path}"),
            output_path.to_path_buf(),
            e,
        )
    })?;
    Ok(())
}

fn maybe_push_diff(request: &mut FileRequest<'_>, existing: Option<&str>, options: SyncOptions) {
    if !options.diff {
        return;
    }
    let current = existing.unwrap_or("");
    if current == request.content {
        return;
    }
    request.output_lines.push(format_unified_diff(
        request.file_path,
        current,
        request.content,
    ));
}

fn format_unified_diff(path: &str, current: &str, expected: &str) -> String {
    let diff = TextDiff::from_lines(current, expected);
    let from = format!("a/{path}");
    let to = format!("b/{path}");
    diff.unified_diff().header(&from, &to).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use cuenv_manifest::manifest::{FormatConfig, ProjectFile};
    use std::collections::HashMap;

    const WRITE: SyncOptions = SyncOptions {
        dry_run: DryRun::No,
        check: false,
        diff: false,
    };

    const CHECK: SyncOptions = SyncOptions {
        dry_run: DryRun::No,
        check: true,
        diff: false,
    };

    fn project_file(content: &str, language: &str) -> ProjectFile {
        ProjectFile {
            content: content.to_string(),
            language: language.to_string(),
            mode: FileMode::Managed,
            format: FormatConfig::default(),
            gitignore: false,
            lint: None,
        }
    }

    fn config(files: impl IntoIterator<Item = (&'static str, ProjectFile)>) -> CodegenConfig {
        CodegenConfig {
            files: files
                .into_iter()
                .map(|(path, file)| (path.to_string(), file))
                .collect::<HashMap<_, _>>(),
            context: serde_json::Value::Null,
        }
    }

    fn sync(root: &Path, codegen_config: &CodegenConfig, options: SyncOptions) -> SyncResult {
        sync_files(&SyncRequest {
            project_root: root,
            project_name: "test",
            codegen_config,
            options,
        })
        .expect("sync")
    }

    #[test]
    fn diff_counts_as_check() {
        let options = SyncOptions {
            dry_run: DryRun::No,
            check: false,
            diff: true,
        };
        assert!(options.should_check());
    }

    #[test]
    fn check_mode_marks_missing_managed_file_as_drift() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let codegen_config = config([("generated.json", project_file(r#"{"ok":true}"#, "json"))]);

        let result = sync(temp_dir.path(), &codegen_config, CHECK);

        assert_ne!(result.drift_paths, [] as [String; 0]);
        assert!(result.output.contains("Missing: generated.json"));
    }

    #[test]
    fn check_mode_marks_stale_managed_file_as_drift() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(temp_dir.path().join("generated.txt"), "old").expect("write stale file");
        let codegen_config = config([("generated.txt", project_file("new", "text"))]);

        let result = sync(temp_dir.path(), &codegen_config, CHECK);

        assert_ne!(result.drift_paths, [] as [String; 0]);
        assert!(result.output.contains("Out of sync: generated.txt"));
    }

    #[test]
    fn write_mode_formats_json_content_with_file_format_config() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let mut file = project_file(r#"{"name":"test"}"#, "json");
        file.format.indent_size = Some(4);
        let codegen_config = config([("generated.json", file)]);

        sync(temp_dir.path(), &codegen_config, WRITE);
        let content =
            std::fs::read_to_string(temp_dir.path().join("generated.json")).expect("read json");

        assert!(content.contains("\n    \"name\""));
    }

    #[test]
    fn write_mode_updates_gitignore_for_enabled_files() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let mut ignored = project_file("ignored", "text");
        ignored.gitignore = true;
        let tracked = project_file("tracked", "text");
        let codegen_config = config([("ignored.txt", ignored), ("tracked.txt", tracked)]);

        sync(temp_dir.path(), &codegen_config, WRITE);
        let gitignore =
            std::fs::read_to_string(temp_dir.path().join(".gitignore")).expect("read gitignore");

        assert!(gitignore.contains("# BEGIN cuenv codegen"));
        assert!(gitignore.contains("ignored.txt"));
        assert!(!gitignore.contains("tracked.txt"));
    }

    #[test]
    fn check_mode_marks_missing_gitignore_entry_as_drift() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let mut ignored = project_file("ignored", "text");
        ignored.gitignore = true;
        std::fs::write(temp_dir.path().join("ignored.txt"), "ignored").expect("write file");
        let codegen_config = config([("ignored.txt", ignored)]);

        let result = sync(temp_dir.path(), &codegen_config, CHECK);

        assert_ne!(result.drift_paths, [] as [String; 0]);
        assert!(result.output.contains("Out of sync: .gitignore"));
    }

    #[test]
    fn check_mode_marks_stale_gitignore_section_as_drift() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            temp_dir.path().join(".gitignore"),
            "# BEGIN cuenv codegen\nold.txt\n# END cuenv codegen\n",
        )
        .expect("write gitignore");
        std::fs::write(temp_dir.path().join("tracked.txt"), "tracked").expect("write file");
        let codegen_config = config([("tracked.txt", project_file("tracked", "text"))]);

        let result = sync(temp_dir.path(), &codegen_config, CHECK);

        assert_ne!(result.drift_paths, [] as [String; 0]);
        assert!(result.output.contains("Out of sync: .gitignore"));
    }

    #[test]
    fn scaffold_file_is_created_once_and_never_overwritten() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let mut file = project_file("first", "text");
        file.mode = FileMode::Scaffold;
        let codegen_config = config([("src/main.txt", file)]);

        let first = sync(temp_dir.path(), &codegen_config, WRITE);
        assert!(first.output.contains("Scaffolded: src/main.txt"));
        assert_eq!(first.written_files.len(), 1);

        std::fs::write(temp_dir.path().join("src/main.txt"), "user edit").expect("edit");
        let second = sync(temp_dir.path(), &codegen_config, WRITE);

        assert!(second.output.contains("Skipped (exists): src/main.txt"));
        assert_eq!(second.written_files, [] as [PathBuf; 0]);
        assert_eq!(
            std::fs::read_to_string(temp_dir.path().join("src/main.txt")).expect("read"),
            "user edit"
        );
    }

    #[test]
    fn dry_run_writes_nothing() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let codegen_config = config([("generated.txt", project_file("new", "text"))]);

        let result = sync(
            temp_dir.path(),
            &codegen_config,
            SyncOptions {
                dry_run: DryRun::Yes,
                check: false,
                diff: false,
            },
        );

        assert!(result.output.contains("Would create: generated.txt"));
        assert_eq!(result.written_files, [] as [PathBuf; 0]);
        assert!(!temp_dir.path().join("generated.txt").exists());
    }

    #[test]
    fn diff_mode_renders_unified_diff_for_stale_file() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(temp_dir.path().join("generated.txt"), "old\n").expect("write stale file");
        let codegen_config = config([("generated.txt", project_file("new\n", "text"))]);

        let result = sync(
            temp_dir.path(),
            &codegen_config,
            SyncOptions {
                dry_run: DryRun::No,
                check: false,
                diff: true,
            },
        );

        assert!(result.output.contains("--- a/generated.txt"));
        assert!(result.output.contains("+new"));
        assert_eq!(result.drift_paths, ["generated.txt"]);
    }
}
