//! Format command implementation.
//!
//! Formats all files in a repository based on the formatters configuration
//! defined in `env.cue`. Uses the same formatter runners as the sync command
//! but discovers files by walking the directory tree.
//!
//! In a module with several projects, every file belongs to the deepest CUE
//! instance (project or base) whose directory contains it. That instance's
//! evaluated `formatters` decide how the file is formatted, its include
//! patterns match paths relative to its directory, and its formatters run in
//! its resolved environment (the one `cuenv exec` uses there, with the variables
//! `exec.<formatter>.env` pulls), so each project's declared toolchain is used
//! rather than whatever is on cuenv's own `PATH`.

use crate::commands::CommandExecutor;
use crate::commands::exec::ProjectEnvironmentRequest;
use crate::commands::sync::formatters::{CUE, GOFMT, RUSTFMT};
use crate::commands::sync::{FormatMode, FormatterContext, FormatterEnvironments};
use cuenv_core::Result;
use cuenv_core::manifest::{Formatters, NixFormatterTool};
use cuenv_core::module::ModuleEvaluation;
use ignore::WalkBuilder;
use std::path::{Path, PathBuf};
use tracing::{debug, info};

/// Files discovered for each formatter type.
#[derive(Debug, Default)]
struct DiscoveredFiles {
    rust: Vec<PathBuf>,
    nix: Vec<PathBuf>,
    go: Vec<PathBuf>,
    cue: Vec<PathBuf>,
}

impl DiscoveredFiles {
    fn is_empty(&self) -> bool {
        self.rust.is_empty() && self.nix.is_empty() && self.go.is_empty() && self.cue.is_empty()
    }

    fn total_count(&self) -> usize {
        self.rust.len() + self.nix.len() + self.go.len() + self.cue.len()
    }

    /// Record `path` under every formatter whose patterns match `relative`.
    fn classify(&mut self, path: &Path, relative: &str, filter: FormatterFilter<'_>) {
        let FormatterFilter { formatters, only } = filter;
        let applies = |name: &str, enabled: bool, includes: &[String]| {
            enabled
                && should_include(name, only)
                && crate::commands::sync::matches_any_pattern(relative, includes)
        };

        if let Some(rust) = &formatters.rust
            && applies("rust", rust.enabled, &rust.includes)
        {
            self.rust.push(path.to_path_buf());
        }
        if let Some(nix) = &formatters.nix
            && applies("nix", nix.enabled, &nix.includes)
        {
            self.nix.push(path.to_path_buf());
        }
        if let Some(go) = &formatters.go
            && applies("go", go.enabled, &go.includes)
        {
            self.go.push(path.to_path_buf());
        }
        if let Some(cue) = &formatters.cue
            && applies("cue", cue.enabled, &cue.includes)
        {
            self.cue.push(path.to_path_buf());
        }
    }
}

/// Which formatters apply to a file.
#[derive(Clone, Copy, Debug)]
struct FormatterFilter<'filter> {
    formatters: &'filter Formatters,
    only: Option<&'filter [String]>,
}

/// Check if a formatter should be included based on --only filter.
fn should_include(formatter_name: &str, only: Option<&[String]>) -> bool {
    match only {
        None => true,
        Some(list) => list.iter().any(|s| s.eq_ignore_ascii_case(formatter_name)),
    }
}

/// A CUE instance directory and the formatters its evaluated config declares.
///
/// `formatters` is `None` when the instance declares none: its files are
/// left alone even when an enclosing directory formats files of that kind.
#[derive(Debug)]
struct FormatterScope {
    root: PathBuf,
    formatters: Option<Formatters>,
}

/// Instances whose formatters cover files under `target`.
///
/// These are every instance at or below `target`, plus the deepest instance
/// at or above it, which owns the files of `target` that no nested instance
/// claims. The result is ordered deepest directory first.
fn formatter_scopes(module: &ModuleEvaluation, target: &Path) -> Result<Vec<FormatterScope>> {
    let directories: Vec<(PathBuf, &cuenv_core::module::Instance)> = module
        .instances
        .values()
        .map(|instance| (module.root.join(&instance.path), instance))
        .collect();

    let enclosing = directories
        .iter()
        .filter(|(dir, _)| target.starts_with(dir) && dir.as_path() != target)
        .max_by_key(|(dir, _)| dir.components().count());

    let mut scopes = directories
        .iter()
        .filter(|(dir, _)| dir.starts_with(target))
        .chain(enclosing)
        .map(|(dir, instance)| {
            let formatters = instance
                .value
                .get("formatters")
                .filter(|value| !value.is_null())
                .map(|value| serde_json::from_value::<Formatters>(value.clone()))
                .transpose()
                .map_err(|e| {
                    cuenv_core::Error::configuration(format!(
                        "Invalid formatters in {}: {e}",
                        dir.display()
                    ))
                })?;
            Ok(FormatterScope {
                root: dir.clone(),
                formatters,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    scopes.sort_by_key(|scope| std::cmp::Reverse(scope.root.components().count()));
    Ok(scopes)
}

/// Discover the files each scope formats.
///
/// Walks `target` once, respecting `.gitignore`, and gives each file to the
/// deepest scope containing it. Patterns match paths relative to the scope.
/// Returns one entry per scope, in the order of `scopes`.
fn discover_files(
    target: &Path,
    scopes: &[FormatterScope],
    only: Option<&[String]>,
) -> Vec<DiscoveredFiles> {
    let mut discovered: Vec<DiscoveredFiles> =
        scopes.iter().map(|_| DiscoveredFiles::default()).collect();

    let walker = WalkBuilder::new(target)
        .follow_links(true)
        .standard_filters(true) // Respects .gitignore
        .build();

    for entry in walker.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some((index, scope)) = scopes
            .iter()
            .enumerate()
            .find(|(_, scope)| path.starts_with(&scope.root))
        else {
            continue;
        };
        let Some(formatters) = scope.formatters.as_ref() else {
            continue;
        };
        let relative = path.strip_prefix(&scope.root).unwrap_or(path);
        discovered[index].classify(
            path,
            &relative.to_string_lossy(),
            FormatterFilter { formatters, only },
        );
    }

    debug!(
        scopes = scopes.len(),
        files = discovered
            .iter()
            .map(DiscoveredFiles::total_count)
            .sum::<usize>(),
        "Discovered files for formatting"
    );

    discovered
}

/// Request for the format command.
#[derive(Clone, Copy, Debug)]
pub struct FmtRequest<'request> {
    /// Path to the CUE module directory.
    pub path: &'request str,
    /// CUE package name to evaluate.
    pub package: &'request str,
    /// Check (default) or fix.
    pub mode: FormatMode,
    /// Optional list of formatters to run (e.g., `["rust", "go"]`).
    pub only: Option<&'request [String]>,
    /// Optional environment name whose `env` overlay formatters run with.
    pub environment_override: Option<&'request str>,
}

/// Formatter commands that have files to format.
fn commands_to_run(files: &DiscoveredFiles, formatters: &Formatters) -> Vec<&'static str> {
    let nix_tool = formatters
        .nix
        .as_ref()
        .map_or(NixFormatterTool::default(), |nix| nix.tool);
    [
        (!files.rust.is_empty()).then_some(RUSTFMT),
        (!files.nix.is_empty()).then_some(nix_tool.command()),
        (!files.go.is_empty()).then_some(GOFMT),
        (!files.cue.is_empty()).then_some(CUE),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// Borrow each path, as the formatter runners take them.
fn refs(files: &[PathBuf]) -> Vec<&Path> {
    files.iter().map(AsRef::as_ref).collect()
}

/// One scope's formatting job.
struct ScopeJob<'job> {
    root: &'job Path,
    formatters: &'job Formatters,
    files: &'job DiscoveredFiles,
}

/// Run one scope's formatters in that scope's environment.
///
/// Returns the formatter summaries, and the errors of formatters that failed.
async fn format_scope(
    job: ScopeJob<'_>,
    request: FmtRequest<'_>,
    executor: &CommandExecutor,
) -> Result<(Vec<String>, Vec<cuenv_core::Error>)> {
    let ScopeJob {
        root,
        formatters,
        files,
    } = job;
    let root_str = root.to_string_lossy();
    let environments = FormatterEnvironments::resolve(
        ProjectEnvironmentRequest {
            path: &root_str,
            package: request.package,
            environment_override: request.environment_override,
        },
        &commands_to_run(files, formatters),
        executor,
    )
    .await?;
    let context = FormatterContext {
        project_root: root,
        dry_run: cuenv_core::DryRun::No,
        mode: request.mode,
        environments: &environments,
    };

    let outcomes = [
        (!files.rust.is_empty()).then(|| {
            crate::commands::sync::run_rust_formatter(
                &refs(&files.rust),
                formatters.rust.as_ref(),
                &context,
            )
        }),
        (!files.nix.is_empty()).then(|| {
            crate::commands::sync::run_nix_formatter(
                &refs(&files.nix),
                formatters.nix.as_ref(),
                &context,
            )
        }),
        (!files.go.is_empty())
            .then(|| crate::commands::sync::run_go_formatter(&refs(&files.go), &context)),
        (!files.cue.is_empty())
            .then(|| crate::commands::sync::run_cue_formatter(&refs(&files.cue), &context)),
    ];

    let (results, errors): (Vec<_>, Vec<_>) =
        outcomes.into_iter().flatten().partition(Result::is_ok);
    Ok((
        results.into_iter().filter_map(Result::ok).collect(),
        errors.into_iter().filter_map(Result::err).collect(),
    ))
}

/// Execute the format command.
///
/// Evaluates every CUE instance in the module and formats each file under
/// `path` with the formatters of the deepest instance containing it, in that
/// instance's resolved environment. When an instance configures no runtime
/// or tools, its formatters run with the inherited `PATH`.
///
/// # Returns
/// A string describing the formatting results.
///
/// # Errors
/// Returns an error if:
/// - No instance covering the path configures formatters
/// - A project environment cannot be resolved
/// - In check mode and files need formatting
/// - A formatter command fails to execute or exits non-zero
pub async fn execute_fmt(request: FmtRequest<'_>, executor: &CommandExecutor) -> Result<String> {
    let target = Path::new(request.path).canonicalize().map_err(|e| {
        cuenv_core::Error::io_with_path(
            "canonicalize path",
            Path::new(request.path).to_path_buf(),
            e,
        )
    })?;

    let scopes = {
        let module = executor.discover_all_modules(&target)?;
        formatter_scopes(&module, &target)?
    };

    if scopes.iter().all(|scope| scope.formatters.is_none()) {
        return Err(cuenv_core::Error::configuration(
            "No formatters configured in env.cue\n\n\
             Add a formatters block to your configuration:\n\n\
               formatters: {\n\
                   rust: {}\n\
                   nix: { tool: \"nixfmt\" }\n\
               }",
        ));
    }

    let discovered = discover_files(&target, &scopes, request.only);
    let total: usize = discovered.iter().map(DiscoveredFiles::total_count).sum();
    if total == 0 {
        return Ok("No files found matching formatter patterns".to_string());
    }

    info!(total, "Found files to {}", request.mode.verb());

    let jobs: Vec<ScopeJob<'_>> = scopes
        .iter()
        .zip(&discovered)
        .filter(|(_, files)| !files.is_empty())
        .filter_map(|(scope, files)| {
            scope.formatters.as_ref().map(|formatters| ScopeJob {
                root: &scope.root,
                formatters,
                files,
            })
        })
        .collect();
    let label_scopes = jobs.len() > 1;

    let mut results = Vec::new();
    let mut errors = Vec::new();
    // Shallowest first, so the summary reads top-down.
    for job in jobs.into_iter().rev() {
        let label = label_scopes.then(|| scope_label(&target, job.root));
        let (scope_results, scope_errors) = format_scope(job, request, executor).await?;
        results.extend(scope_results.into_iter().map(|result| match &label {
            Some(label) => format!("{label}: {result}"),
            None => result,
        }));
        errors.extend(scope_errors);
    }

    // Return first error if any occurred
    if let Some(first_error) = errors.into_iter().next() {
        // In check mode, add helpful message about --fix
        if request.mode.is_check() {
            return Err(cuenv_core::Error::configuration(format!(
                "{first_error}\n\nRun `cuenv fmt --fix` to apply changes."
            )));
        }
        return Err(first_error);
    }

    if results.is_empty() {
        Ok("No files needed formatting".to_string())
    } else {
        Ok(results.join("\n"))
    }
}

/// How a scope's results are labelled: its directory relative to `target`,
/// or `.` for the scope that encloses `target` itself.
fn scope_label(target: &Path, root: &Path) -> String {
    root.strip_prefix(target)
        .ok()
        .filter(|relative| !relative.as_os_str().is_empty())
        .map_or_else(
            || ".".to_string(),
            |relative| relative.display().to_string(),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_include_no_filter() {
        assert!(should_include("rust", None));
        assert!(should_include("nix", None));
        assert!(should_include("go", None));
        assert!(should_include("cue", None));
    }

    #[test]
    fn test_should_include_with_filter() {
        let only = vec!["rust".to_string(), "go".to_string()];
        assert!(should_include("rust", Some(&only)));
        assert!(should_include("go", Some(&only)));
        assert!(!should_include("nix", Some(&only)));
        assert!(!should_include("cue", Some(&only)));
    }

    #[test]
    fn test_should_include_case_insensitive() {
        let only = vec!["RUST".to_string(), "Go".to_string()];
        assert!(should_include("rust", Some(&only)));
        assert!(should_include("Rust", Some(&only)));
        assert!(should_include("go", Some(&only)));
        assert!(should_include("GO", Some(&only)));
    }

    #[test]
    fn test_discovered_files_is_empty() {
        let empty = DiscoveredFiles {
            rust: vec![],
            nix: vec![],
            go: vec![],
            cue: vec![],
        };
        assert!(empty.is_empty());
        assert_eq!(empty.total_count(), 0);

        let non_empty = DiscoveredFiles {
            rust: vec![PathBuf::from("test.rs")],
            nix: vec![],
            go: vec![],
            cue: vec![],
        };
        assert!(!non_empty.is_empty());
        assert_eq!(non_empty.total_count(), 1);
    }

    #[test]
    fn test_discovered_files_total_count_all_types() {
        let files = DiscoveredFiles {
            rust: vec![PathBuf::from("a.rs"), PathBuf::from("b.rs")],
            nix: vec![PathBuf::from("flake.nix")],
            go: vec![PathBuf::from("main.go"), PathBuf::from("util.go")],
            cue: vec![PathBuf::from("env.cue")],
        };
        assert_eq!(files.total_count(), 6);
        assert!(!files.is_empty());
    }

    #[test]
    fn test_discovered_files_single_type_not_empty() {
        // Test each type individually
        let rust_only = DiscoveredFiles {
            rust: vec![PathBuf::from("lib.rs")],
            nix: vec![],
            go: vec![],
            cue: vec![],
        };
        assert!(!rust_only.is_empty());

        let nix_only = DiscoveredFiles {
            rust: vec![],
            nix: vec![PathBuf::from("shell.nix")],
            go: vec![],
            cue: vec![],
        };
        assert!(!nix_only.is_empty());

        let go_only = DiscoveredFiles {
            rust: vec![],
            nix: vec![],
            go: vec![PathBuf::from("main.go")],
            cue: vec![],
        };
        assert!(!go_only.is_empty());

        let cue_only = DiscoveredFiles {
            rust: vec![],
            nix: vec![],
            go: vec![],
            cue: vec![PathBuf::from("env.cue")],
        };
        assert!(!cue_only.is_empty());
    }

    #[test]
    fn test_should_include_empty_filter_list() {
        let empty: Vec<String> = vec![];
        // Empty list means nothing matches
        assert!(!should_include("rust", Some(&empty)));
        assert!(!should_include("nix", Some(&empty)));
    }

    #[test]
    fn test_should_include_single_formatter() {
        let only = vec!["cue".to_string()];
        assert!(!should_include("rust", Some(&only)));
        assert!(!should_include("nix", Some(&only)));
        assert!(!should_include("go", Some(&only)));
        assert!(should_include("cue", Some(&only)));
    }

    fn test_executor() -> CommandExecutor {
        CommandExecutor::new("cuenv".to_string())
    }

    fn check_request(path: &str) -> FmtRequest<'_> {
        FmtRequest {
            path,
            package: "cuenv",
            mode: FormatMode::Check,
            only: None,
            environment_override: None,
        }
    }

    #[tokio::test]
    async fn test_execute_fmt_invalid_path() {
        let result = execute_fmt(check_request("/nonexistent/path"), &test_executor()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_execute_fmt_no_cue_module() {
        // Use temp dir without cue.mod
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().to_string_lossy().into_owned();
        let result = execute_fmt(check_request(&path), &test_executor()).await;
        assert!(result.is_err());
    }

    #[test]
    fn scope_label_names_nested_and_enclosing_scopes() {
        let target = Path::new("/repo");
        assert_eq!(scope_label(target, Path::new("/repo/apps/web")), "apps/web");
        assert_eq!(scope_label(target, Path::new("/repo")), ".");
        assert_eq!(
            scope_label(Path::new("/repo/apps"), Path::new("/repo")),
            "."
        );
    }

    #[test]
    fn test_commands_to_run_only_formatters_with_files() {
        let formatters = Formatters {
            nix: Some(cuenv_core::manifest::NixFormatter {
                enabled: true,
                includes: vec!["*.nix".to_string()],
                tool: NixFormatterTool::Alejandra,
            }),
            ..Default::default()
        };
        let files = DiscoveredFiles {
            rust: vec![PathBuf::from("lib.rs")],
            nix: vec![PathBuf::from("flake.nix")],
            go: vec![],
            cue: vec![],
        };
        assert_eq!(
            commands_to_run(&files, &formatters),
            ["rustfmt", "alejandra"]
        );
    }

    /// End-to-end: `execute_fmt` resolves `rustfmt` against the `PATH` the
    /// project declares in `env.cue`, not cuenv's inherited `PATH`.
    #[cfg(unix)]
    mod project_environment {
        use super::*;
        use tempfile::TempDir;

        /// A CUE module whose `exec.rustfmt.env` points `PATH` at a fake `rustfmt`.
        fn project_with_fake_rustfmt(script: &str) -> TempDir {
            let dir = TempDir::new().unwrap();
            let root = dir.path();
            let bin = root.join("bin");
            std::fs::create_dir_all(root.join("cue.mod")).unwrap();
            std::fs::create_dir(&bin).unwrap();
            std::fs::write(
                root.join("cue.mod/module.cue"),
                "module: \"example.com/fmt\"\nlanguage: version: \"v0.18.0\"\n",
            )
            .unwrap();
            std::fs::write(
                root.join("env.cue"),
                format!(
                    "package cuenv\n\nname: \"fmt\"\n\nvars: {{\n\tPATH: \"{}\"\n\tFAKE_FORMATTER_MARKER: \"{}\"\n}}\n\nexec: rustfmt: env: {{\n\tPATH: vars.PATH\n\tFAKE_FORMATTER_MARKER: vars.FAKE_FORMATTER_MARKER\n}}\n\nformatters: rust: {{}}\n",
                    bin.display(),
                    root.join("invoked").display()
                ),
            )
            .unwrap();
            std::fs::write(root.join("lib.rs"), "fn main() {}\n").unwrap();
            crate::commands::sync::formatters::test_support::install_test_script(
                &bin.join("rustfmt"),
                script,
            );
            dir
        }

        fn fix_request(path: &str) -> FmtRequest<'_> {
            FmtRequest {
                mode: FormatMode::Fix,
                ..check_request(path)
            }
        }

        #[tokio::test]
        async fn fix_mode_uses_project_path_rustfmt() {
            let project = project_with_fake_rustfmt("echo \"$@\" > \"$FAKE_FORMATTER_MARKER\"");
            let path = project.path().to_string_lossy().into_owned();

            let output = execute_fmt(fix_request(&path), &test_executor())
                .await
                .unwrap();

            assert_eq!(output, "Formatted 1 Rust file(s)");
            let recorded = std::fs::read_to_string(project.path().join("invoked")).unwrap();
            assert!(recorded.contains("lib.rs"), "{recorded}");
        }

        #[tokio::test]
        async fn fix_mode_fails_when_project_rustfmt_fails() {
            let project = project_with_fake_rustfmt("echo 'no toolchain' >&2\nexit 1");
            let path = project.path().to_string_lossy().into_owned();

            let error = execute_fmt(fix_request(&path), &test_executor())
                .await
                .expect_err("a failing rustfmt must fail `cuenv fmt --fix`");

            let message = error.to_string();
            assert!(message.contains("rustfmt failed"), "{message}");
            assert!(message.contains("no toolchain"), "{message}");
        }

        /// A project at `dir` that formats Rust with its own fake `rustfmt`,
        /// which records its arguments in `dir/invoked`.
        fn write_project(dir: &Path, name: &str) {
            let bin = dir.join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            std::fs::write(
                dir.join("env.cue"),
                format!(
                    "package cuenv\n\nname: \"{name}\"\n\nvars: {{\n\tPATH: \"{}\"\n\tFAKE_FORMATTER_MARKER: \"{}\"\n}}\n\nexec: rustfmt: env: {{\n\tPATH: vars.PATH\n\tFAKE_FORMATTER_MARKER: vars.FAKE_FORMATTER_MARKER\n}}\n\nformatters: rust: {{}}\n",
                    bin.display(),
                    dir.join("invoked").display()
                ),
            )
            .unwrap();
            std::fs::write(dir.join("lib.rs"), "fn main() {}\n").unwrap();
            crate::commands::sync::formatters::test_support::install_test_script(
                &bin.join("rustfmt"),
                "echo \"$@\" > \"$FAKE_FORMATTER_MARKER\"",
            );
        }

        /// A module whose root declares no formatters, with two projects
        /// that each declare their own.
        fn multi_project_module() -> TempDir {
            let dir = TempDir::new().unwrap();
            let root = dir.path();
            std::fs::create_dir_all(root.join("cue.mod")).unwrap();
            std::fs::write(
                root.join("cue.mod/module.cue"),
                "module: \"example.com/fmt\"\nlanguage: version: \"v0.18.0\"\n",
            )
            .unwrap();
            std::fs::write(root.join("env.cue"), "package cuenv\n").unwrap();
            std::fs::write(root.join("root.rs"), "fn main() {}\n").unwrap();
            write_project(&root.join("projects/a"), "a");
            write_project(&root.join("projects/b"), "b");
            dir
        }

        #[tokio::test]
        async fn module_root_formats_every_project_with_its_own_config() {
            let module = multi_project_module();
            let root = module.path();
            let path = root.to_string_lossy().into_owned();

            let output = execute_fmt(fix_request(&path), &test_executor())
                .await
                .unwrap();

            assert!(
                output.contains("projects/a: Formatted 1 Rust file(s)"),
                "{output}"
            );
            assert!(
                output.contains("projects/b: Formatted 1 Rust file(s)"),
                "{output}"
            );
            for project in ["projects/a", "projects/b"] {
                let recorded = std::fs::read_to_string(root.join(project).join("invoked")).unwrap();
                assert!(recorded.contains("lib.rs"), "{recorded}");
                assert!(!recorded.contains("root.rs"), "{recorded}");
            }
        }

        #[tokio::test]
        async fn directory_inside_a_project_uses_that_project() {
            let module = multi_project_module();
            let root = module.path();
            let nested = root.join("projects/a/src");
            std::fs::create_dir_all(&nested).unwrap();
            std::fs::write(nested.join("mod.rs"), "fn f() {}\n").unwrap();
            let path = nested.to_string_lossy().into_owned();

            let output = execute_fmt(fix_request(&path), &test_executor())
                .await
                .unwrap();

            assert_eq!(output, "Formatted 1 Rust file(s)");
            let recorded = std::fs::read_to_string(root.join("projects/a/invoked")).unwrap();
            assert!(recorded.contains("mod.rs"), "{recorded}");
            assert!(!root.join("projects/b/invoked").exists());
        }
    }
}
