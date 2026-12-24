//! Bringing a project directory in line with its codegen configuration.

use crate::content::{format_content, validate_lint};
use crate::destination::{self, Destination};
use crate::gitignore;
use crate::publish::{self, Publication};
use cuenv_core::{DryRun, Result};
use cuenv_manifest::manifest::{CodegenConfig, FileMode};
use similar::TextDiff;
use std::collections::BTreeMap;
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

/// Formats generated content the way the project's formatters would.
///
/// The result is what every mode compares and writes, so a file is in sync
/// exactly when it is the formatted output, and `--check` agrees with what a
/// sync wrote.
pub trait ContentFormatter: std::fmt::Debug {
    /// The formatted `content` of the file at the project-relative `path`.
    ///
    /// # Errors
    ///
    /// Returns an error if a formatter cannot run or rejects the content.
    fn format(&self, path: &str, content: &str) -> Result<String>;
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
    /// Formats each file's content before it is compared or written.
    pub formatter: Option<&'request dyn ContentFormatter>,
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

/// One file of the configuration, validated and rendered, with what is on
/// disk for it.
struct Planned<'config> {
    key: &'config str,
    destination: Destination,
    mode: FileMode,
    content: String,
    /// `None` when nothing exists there yet.
    existing: Option<String>,
}

/// Validates every destination and renders every file before anything is
/// touched, in path order, so one bad file stops the run with nothing written
/// and the result does not depend on hash order.
fn plan<'config>(request: &SyncRequest<'config>) -> Result<Vec<Planned<'config>>> {
    let mut planned: BTreeMap<PathBuf, Planned<'config>> = BTreeMap::new();
    for (key, file_def) in &request.codegen_config.files {
        let destination = destination::resolve(request.project_root, key)?;
        validate_lint(key, file_def)?;
        let mut content = format_content(file_def)?;
        let existing = match std::fs::read_to_string(&destination.path) {
            Ok(text) => Some(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                return Err(cuenv_core::Error::io_with_path(
                    "read generated file",
                    destination.path.clone(),
                    e,
                ));
            }
        };
        // An existing scaffold is the user's now; it is not formatted.
        let owned = file_def.mode == FileMode::Managed || existing.is_none();
        if owned && let Some(formatter) = request.formatter {
            content = formatter.format(key, &content)?;
        }
        let entry = Planned {
            key: key.as_str(),
            mode: file_def.mode,
            content,
            existing,
            destination,
        };
        if let Some(other) = planned.insert(entry.destination.relative.clone(), entry) {
            return Err(cuenv_core::Error::configuration(format!(
                "'{}' and '{key}' both generate {}",
                other.key,
                other.destination.relative.display()
            )));
        }
    }
    Ok(planned.into_values().collect())
}

/// Sync the generated files, and the `.gitignore` entries for them, for a
/// single project.
///
/// Nothing is written unless every file is valid, and the files are published
/// together: a failure part-way restores what was already replaced.
///
/// # Errors
///
/// Returns an error if a destination leaves the project, a file's lint check
/// or formatting fails, or reading or writing a file fails.
pub fn sync_files(request: &SyncRequest<'_>) -> Result<SyncResult> {
    let options = request.options;
    let planned = plan(request)?;

    let mut output_lines = Vec::new();
    let mut drift_paths = Vec::new();
    let mut publications = Vec::new();

    for file in &planned {
        let outcome = match file.mode {
            FileMode::Managed => managed_outcome(file, options),
            FileMode::Scaffold => scaffold_outcome(file, options),
        };
        output_lines.push(outcome.line);
        if let Some(diff) = outcome.diff {
            output_lines.push(diff);
        }
        if outcome.drift {
            drift_paths.push(file.key.to_string());
        }
        if outcome.write {
            publications.push(Publication {
                path: &file.destination.path,
                label: file.key,
                content: &file.content,
            });
        }
    }

    let published = publish::publish(&publications)?;
    match gitignore::sync_entries(&mut output_lines, request) {
        Ok(drift) => drift_paths.extend(drift),
        Err(error) => {
            published.roll_back();
            return Err(error);
        }
    }
    let written_files: Vec<PathBuf> = publications
        .iter()
        .map(|publication| publication.path.to_path_buf())
        .collect();

    tracing::info!(
        project = request.project_name,
        files = request.codegen_config.files.len(),
        written = written_files.len(),
        "Codegen sync complete"
    );

    Ok(SyncResult {
        output: output_lines.join("\n"),
        written_files,
        drift_paths,
    })
}

/// What one file contributes to the run.
struct Outcome {
    line: String,
    diff: Option<String>,
    drift: bool,
    write: bool,
}

impl Outcome {
    fn line(line: String) -> Self {
        Self {
            line,
            diff: None,
            drift: false,
            write: false,
        }
    }
}

/// A managed file always matches the configuration.
fn managed_outcome(file: &Planned<'_>, options: SyncOptions) -> Outcome {
    let key = file.key;
    if options.should_check() {
        return match &file.existing {
            Some(existing) if *existing == file.content => Outcome::line(format!("  OK: {key}")),
            Some(existing) => Outcome {
                line: format!("  Out of sync: {key}"),
                diff: unified_diff(file, Some(existing), options),
                drift: true,
                write: false,
            },
            None => Outcome {
                line: format!("  Missing: {key}"),
                diff: unified_diff(file, None, options),
                drift: true,
                write: false,
            },
        };
    }
    if options.dry_run.is_dry_run() {
        return Outcome::line(if file.existing.is_some() {
            format!("  Would update: {key}")
        } else {
            format!("  Would create: {key}")
        });
    }
    Outcome {
        write: true,
        ..Outcome::line(format!("  Generated: {key}"))
    }
}

/// A scaffold is created once and then left to the user.
fn scaffold_outcome(file: &Planned<'_>, options: SyncOptions) -> Outcome {
    let key = file.key;
    if file.existing.is_some() {
        return Outcome::line(format!("  Skipped (exists): {key}"));
    }
    if options.should_check() {
        return Outcome {
            line: format!("  Missing scaffold: {key}"),
            diff: unified_diff(file, None, options),
            drift: true,
            write: false,
        };
    }
    if options.dry_run.is_dry_run() {
        return Outcome::line(format!("  Would scaffold: {key}"));
    }
    Outcome {
        write: true,
        ..Outcome::line(format!("  Scaffolded: {key}"))
    }
}

fn unified_diff(
    file: &Planned<'_>,
    existing: Option<&str>,
    options: SyncOptions,
) -> Option<String> {
    if !options.diff {
        return None;
    }
    let current = existing.unwrap_or("");
    (current != file.content).then(|| format_unified_diff(file.key, current, &file.content))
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
            formatter: None,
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

    fn try_sync(
        root: &Path,
        codegen_config: &CodegenConfig,
        options: SyncOptions,
    ) -> Result<SyncResult> {
        sync_files(&SyncRequest {
            project_root: root,
            project_name: "test",
            codegen_config,
            options,
            formatter: None,
        })
    }

    #[test]
    fn a_destination_outside_the_project_stops_the_run_before_any_write() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let root = temp_dir.path().join("project");
        std::fs::create_dir(&root).expect("project");
        for escaping in [
            "../escaped.txt",
            "/tmp/cuenv-escaped.txt",
            "a/../../escaped.txt",
        ] {
            let codegen_config = config([
                ("fine.txt", project_file("fine", "text")),
                (escaping, project_file("bad", "text")),
            ]);

            let error = try_sync(&root, &codegen_config, WRITE).unwrap_err();

            assert!(error.to_string().contains(escaping), "{error}");
            assert!(
                !root.join("fine.txt").exists(),
                "{escaping}: nothing is written"
            );
            assert!(!temp_dir.path().join("escaped.txt").exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symbolic_link_out_of_the_project_is_not_written_through() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let root = temp_dir.path().join("project");
        let outside = temp_dir.path().join("outside");
        std::fs::create_dir_all(&root).expect("project");
        std::fs::create_dir_all(&outside).expect("outside");
        std::os::unix::fs::symlink(&outside, root.join("out")).expect("symlink");
        let codegen_config = config([("out/file.txt", project_file("data", "text"))]);

        assert!(try_sync(&root, &codegen_config, WRITE).is_err());
        assert!(!outside.join("file.txt").exists());
    }

    #[test]
    fn an_invalid_file_leaves_every_other_file_as_it_was() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(temp_dir.path().join("a.txt"), "old").expect("seed");
        let codegen_config = config([
            ("a.txt", project_file("new", "text")),
            ("b.json", project_file("{not json", "json")),
            ("c.txt", project_file("c", "text")),
        ]);

        assert!(try_sync(temp_dir.path(), &codegen_config, WRITE).is_err());

        assert_eq!(
            std::fs::read_to_string(temp_dir.path().join("a.txt")).expect("a"),
            "old"
        );
        assert!(!temp_dir.path().join("c.txt").exists());
    }

    #[test]
    fn two_names_for_one_destination_are_refused() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let codegen_config = config([
            ("a/out.txt", project_file("one", "text")),
            ("./a/out.txt", project_file("two", "text")),
        ]);

        let error = try_sync(temp_dir.path(), &codegen_config, WRITE).unwrap_err();

        assert!(error.to_string().contains("both generate"), "{error}");
    }

    /// Wraps the content, standing in for a formatter that rewrites it.
    #[derive(Debug)]
    struct Wrapping;

    impl ContentFormatter for Wrapping {
        fn format(&self, _path: &str, content: &str) -> Result<String> {
            Ok(format!("// formatted\n{content}\n"))
        }
    }

    /// Write, then check and diff: the formatted output is what is compared,
    /// so a sync is followed by a clean check.
    #[test]
    fn write_then_check_agrees_when_the_content_is_formatted() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let codegen_config = config([("demo.rs", project_file("fn main(){}", "rust"))]);
        let run = |options| {
            sync_files(&SyncRequest {
                project_root: temp_dir.path(),
                project_name: "test",
                codegen_config: &codegen_config,
                options,
                formatter: Some(&Wrapping),
            })
            .expect("sync")
        };

        run(WRITE);
        let written = std::fs::read_to_string(temp_dir.path().join("demo.rs")).expect("read");
        assert!(written.starts_with("// formatted\n"));

        let checked = run(CHECK);
        assert_eq!(checked.drift_paths, [] as [String; 0], "{}", checked.output);
        let diffed = run(SyncOptions {
            diff: true,
            ..CHECK
        });
        assert_eq!(diffed.drift_paths, [] as [String; 0]);
    }

    #[test]
    fn an_existing_scaffold_is_not_formatted_or_reported() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let mut file = project_file("fn main(){}", "rust");
        file.mode = FileMode::Scaffold;
        std::fs::write(temp_dir.path().join("main.rs"), "user code").expect("seed");
        let codegen_config = config([("main.rs", file)]);

        let result = sync_files(&SyncRequest {
            project_root: temp_dir.path(),
            project_name: "test",
            codegen_config: &codegen_config,
            options: CHECK,
            formatter: Some(&Wrapping),
        })
        .expect("sync");

        assert_eq!(result.drift_paths, [] as [String; 0]);
    }
}
