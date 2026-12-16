//! Module evaluation on rscue: the CUE evaluator written in Rust.
//!
//! [`evaluate_module`] loads the instances a request names, evaluates them
//! together, and exports each one, keeping the contract the Go bridge had:
//! instance keys, projections, failure policies and failure messages.

mod directories;
mod export;
mod failures;
mod meta;
mod names;
mod paths;
mod plan;
mod refs;
mod render;
mod sources;
mod standalone;
mod unify;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use rscue_core::{FileId, InMemorySourceMap, Severity, ValueKind, ValueView, VecDiagnosticSink};
use rscue_evaluator::{CueEvaluator, EvalOptions, EvalOutput, EvaluatedValue, RootOverlay};
use rscue_loader::{
    DefaultCueLoader, FastHeaderScanner, HeaderScanner, LoadOptions, LoadResult, PackageLoader,
    PackageLoaderLoadArgsArgs,
};

use crate::module::{InstanceFailures, InstanceText, ModuleResult, SkippedDirectory};
use crate::error::{CueEngineError, FailedInstance, Result};

use directories::{
    DirectoryWalk, is_loadable_cue_file, recursive_directories, relative_slash_path,
};
use paths::{Lookup, lookup, parse_path};
pub(crate) use sources::instance_sources_with;
pub(crate) use standalone::{evaluate_cue_file, module_dependency_version};
use plan::Plan;
use render::{ValueError, concreteness_errors, hard_errors, render_errors};

/// Instances evaluated together: bounds the memory a large module needs.
const BATCH_SIZE: usize = 48;

/// Evaluates the instances `module_root` and the options name.
///
/// # Errors
///
/// Returns a configuration error for an invalid option and a CUE parse error
/// for instances that cannot be evaluated, depending on the failure policy.
pub fn evaluate_module(
    module_root: &Path,
    package_name: &str,
    options: Option<&crate::module::ModuleEvalOptions>,
) -> Result<ModuleResult> {
    let plan = Plan::new(module_root, package_name, options)?;
    Evaluation::new(&plan).run()
}

/// An instance to load: a directory and, when named, its package.
struct Target {
    directory: PathBuf,
}

/// A failed instance: its key, the CUE errors rendered, and what is safe to
/// show without the message.
#[derive(Debug)]
struct Failure {
    key: String,
    details: String,
    diagnostics: Vec<crate::error::Diagnostic>,
}

impl Failure {
    /// Renders as `<key>: <details>`, every continuation line indented so the
    /// block of one instance stays together in a list.
    fn render(&self) -> String {
        format!("{}: {}", self.key, self.details.replace('\n', "\n  "))
    }
}

/// The result of one evaluation, before the failure policy is applied.
#[derive(Default)]
struct Outcome {
    instances: HashMap<String, serde_json::Value>,
    texts: HashMap<String, String>,
    projects: Vec<String>,
    present: HashMap<String, Vec<String>>,
    failures: Vec<Failure>,
    mismatches: Vec<String>,
    meta: HashMap<String, crate::module::FieldMeta>,
}

struct Evaluation<'plan> {
    plan: &'plan Plan,
    outcome: Outcome,
}

impl<'plan> Evaluation<'plan> {
    fn new(plan: &'plan Plan) -> Self {
        Self {
            plan,
            outcome: Outcome::default(),
        }
    }

    fn run(mut self) -> Result<ModuleResult> {
        let plan = self.plan;
        let (directories, skipped) = self.directories();
        let targets = self.select_targets(directories);

        if plan.package.is_some() && !plan.recursive && targets.is_empty() {
            return Ok(empty_result(Vec::new()));
        }
        if targets.is_empty() {
            if plan.package.is_some() {
                return Ok(empty_result(skipped));
            }
            let mut message = format!("No CUE instances found in {}", plan.eval_dir.display());
            for directory in &skipped {
                message.push_str(&format!(
                    "\nnot loaded: {} ({})",
                    directory.path,
                    reason_name(directory)
                ));
            }
            return Err(CueEngineError::cue_parse(&plan.module_root, message));
        }

        for batch in targets.chunks(BATCH_SIZE) {
            self.evaluate_batch(batch)?;
        }

        self.finish(skipped)
    }

    /// The directories to load and the ones a recursive walk leaves out.
    fn directories(&self) -> (Vec<PathBuf>, Vec<SkippedDirectory>) {
        let plan = self.plan;
        if plan.recursive {
            let walk = recursive_directories(&DirectoryWalk {
                root: &plan.eval_dir,
                module_root: &plan.module_root,
                reporting: plan.reporting,
                excluded: &plan.excluded,
            });
            (walk.directories, walk.skipped)
        } else {
            (vec![plan.eval_dir.clone()], Vec::new())
        }
    }

    /// Keeps the directories that hold the requested package; the others are
    /// neutral absence, not failures.
    fn select_targets(&mut self, directories: Vec<PathBuf>) -> Vec<Target> {
        let plan = self.plan;
        let Some(package) = plan.package.as_deref() else {
            return directories
                .into_iter()
                .map(|directory| Target { directory })
                .collect();
        };
        let mut targets = Vec::new();
        for directory in directories {
            match declared_packages(&directory) {
                Some(declared) if !declared.contains(package) => {
                    let relative = relative_slash_path(&plan.module_root, &directory);
                    let message = if declared.is_empty() {
                        format!("{relative} has no package '{package}'")
                    } else {
                        format!(
                            "{relative} has package '{}'",
                            declared.iter().cloned().collect::<Vec<_>>().join(", ")
                        )
                    };
                    self.outcome.mismatches.push(message);
                }
                _ => targets.push(Target { directory }),
            }
        }
        targets
    }

    fn evaluate_batch(&mut self, batch: &[Target]) -> Result<()> {
        let plan = self.plan;
        let args: Vec<String> = batch
            .iter()
            .map(|target| load_argument(plan, target))
            .collect();
        let mut sources = InMemorySourceMap::new();
        let mut diagnostics = VecDiagnosticSink::new();
        let loaded = load(plan, &args, &mut sources, &mut diagnostics);
        match loaded {
            Ok(mut loaded) => {
                if let Some(package) = plan.package.as_deref() {
                    unify::join_sources(&plan.unify, package, &mut loaded, &mut sources)?;
                }
                self.evaluate_loaded(&loaded, sources);
            }
            Err(_) => {
                // One failing load fails the whole batch: load each target
                // alone so the failure lands on its instance only.
                let mut loadable = Vec::new();
                for (target, argument) in batch.iter().zip(&args) {
                    let mut sources = InMemorySourceMap::new();
                    let mut diagnostics = VecDiagnosticSink::new();
                    match load(
                        plan,
                        std::slice::from_ref(argument),
                        &mut sources,
                        &mut diagnostics,
                    ) {
                        Ok(_) => loadable.push(argument.clone()),
                        Err(error) => {
                            let declared = declared_packages(&target.directory)
                                .filter(|packages| packages.len() == 1)
                                .and_then(|packages| packages.into_iter().next());
                            let key = self.key_of(&target.directory, declared.as_deref());
                            self.outcome.failures.push(Failure {
                                key,
                                details: error.to_string(),
                                diagnostics: failures::of_load_failure(
                                    &error,
                                    &target.directory,
                                    &plan.module_root,
                                ),
                            });
                        }
                    }
                }
                if loadable.is_empty() {
                    return Ok(());
                }
                let mut sources = InMemorySourceMap::new();
                let mut diagnostics = VecDiagnosticSink::new();
                if let Ok(mut loaded) = load(plan, &loadable, &mut sources, &mut diagnostics) {
                    if let Some(package) = plan.package.as_deref() {
                        unify::join_sources(&plan.unify, package, &mut loaded, &mut sources)?;
                    }
                    self.evaluate_loaded(&loaded, sources);
                }
            }
        }
        Ok(())
    }

    fn evaluate_loaded(&mut self, loaded: &LoadResult, sources: InMemorySourceMap) {
        let options = EvalOptions {
            export_data_only: true,
            track_origins: self.plan.with_meta || self.plan.with_references,
            ..EvalOptions::default()
        };
        let output = match CueEvaluator::new().eval_loaded(loaded, sources, &options) {
            Ok(output) => output,
            Err(error) => {
                for &root in &loaded.roots {
                    let package = &loaded.packages[root];
                    let key = self.key_of(&package.dir, package.package_name.as_deref());
                    self.outcome.failures.push(Failure {
                        key,
                        details: error.to_string(),
                        diagnostics: failures::of_files(&package.dir, &self.plan.module_root),
                    });
                }
                return;
            }
        };

        // Roots that evaluated without errors, with the names their sequence
        // items still need.
        let mut healthy: Vec<(usize, String)> = Vec::new();
        for (position, (&root, (_, value))) in loaded.roots.iter().zip(&output.roots).enumerate() {
            let package = &loaded.packages[root];
            let key = self.key_of(&package.dir, package.package_name.as_deref());
            let errors = self.errors_of(loaded, root, &output, value);
            if errors.is_empty() {
                healthy.push((position, key));
            } else {
                self.outcome.failures.push(Failure {
                    key,
                    details: render_errors(&errors, &output.source_map, &self.plan.module_root),
                    diagnostics: failures::of_files(&package.dir, &self.plan.module_root),
                });
            }
        }

        let mut named = self.fill_names(loaded, &output, &healthy);
        for (position, key) in healthy {
            let value = named
                .remove(&position)
                .unwrap_or_else(|| output.roots[position].1.clone());
            self.export_instance(&key, &value, &output.source_map);
            if (self.plan.with_meta || self.plan.with_references) && self.outcome.instances.contains_key(&key) {
                let package = &loaded.packages[loaded.roots[position]];
                let collected = meta::collect(&meta::InstanceMeta {
                    key: &key,
                    directory: &package.dir,
                    module_root: &self.plan.module_root,
                    files: package.files.iter().map(|file| file.file_id).collect(),
                    sources: &output.source_map,
                    value: &value,
                    positions: self.plan.with_meta,
                    references: self.plan.with_references,
                });
                self.outcome.meta.extend(collected);
            }
        }
    }

    /// The errors of an evaluated root: those of the files it reads, else
    /// those inside its value.
    fn errors_of(
        &self,
        loaded: &LoadResult,
        root: usize,
        output: &EvalOutput,
        value: &EvaluatedValue,
    ) -> Vec<ValueError> {
        let files = reachable_files(loaded, root);
        let from_files: Vec<ValueError> = output
            .diagnostics
            .iter()
            .filter(|diagnostic| {
                diagnostic.severity == Severity::Error && files.contains(&diagnostic.span.file)
            })
            .map(|diagnostic| {
                let (path, message) = render::split_path_prefix(&diagnostic.message);
                ValueError {
                    path,
                    message: message.to_owned(),
                    span: diagnostic.span,
                }
            })
            .collect();
        if from_files.is_empty() {
            hard_errors(value)
        } else {
            from_files
        }
    }

    /// Evaluates the healthy roots again with the names of their sequence
    /// items filled in. A root whose names conflict keeps its first
    /// evaluation, like a task that appears under more than one name.
    fn fill_names(
        &self,
        loaded: &LoadResult,
        output: &EvalOutput,
        healthy: &[(usize, String)],
    ) -> HashMap<usize, EvaluatedValue> {
        let plan = self.plan;
        let mut filled = HashMap::new();
        if !plan.exports_field(&plan.task_field) {
            return filled;
        }
        let Some(scope) = loaded
            .by_key
            .keys()
            .find(|key| key.starts_with(names::SCHEMA_PACKAGE))
            .cloned()
        else {
            return filled;
        };
        let mut again = LoadResult {
            roots: Vec::new(),
            packages: loaded.packages.clone(),
            by_key: loaded.by_key.clone(),
        };
        let mut overlays = Vec::new();
        let mut positions = Vec::new();
        for &(position, _) in healthy {
            let (_, value) = &output.roots[position];
            let Some(source) = names::name_overlay(value, &plan.task_field) else {
                continue;
            };
            overlays.push(RootOverlay {
                root: again.roots.len(),
                hidden_scope: scope.clone(),
                source,
            });
            again.roots.push(loaded.roots[position]);
            positions.push(position);
        }
        if overlays.is_empty() {
            return filled;
        }
        let options = EvalOptions {
            export_data_only: true,
            track_origins: plan.with_meta || plan.with_references,
            overlays,
            ..EvalOptions::default()
        };
        let Ok(second) =
            CueEvaluator::new().eval_loaded(&again, output.source_map.clone(), &options)
        else {
            return filled;
        };
        for (position, (_, value)) in positions.into_iter().zip(second.roots) {
            if hard_errors(&value).is_empty() {
                filled.insert(position, value);
            }
        }
        filled
    }

    fn export_instance(&mut self, key: &str, value: &EvaluatedValue, sources: &InMemorySourceMap) {
        let plan = self.plan;
        for path in &plan.concrete {
            let failure = match lookup(value, path) {
                Lookup::Absent => Some(format!("{}: concrete path does not exist", path.text())),
                Lookup::Found(field) => {
                    let errors = concreteness_errors(field, path.text());
                    (!errors.is_empty()).then(|| {
                        format!(
                            "{}: {}",
                            path.text(),
                            render_errors(&errors, sources, &plan.module_root)
                        )
                    })
                }
            };
            if let Some(details) = failure {
                self.outcome.failures.push(Failure {
                    key: key.to_owned(),
                    details,
                    diagnostics: Vec::new(),
                });
                return;
            }
        }

        let exported = if plan.export.is_empty() {
            export::export_lenient(value)
        } else {
            export::export_projected(value, &plan.export)
        };
        let text = match exported {
            Ok(text) => text,
            Err(error) => {
                self.outcome.failures.push(Failure {
                    key: key.to_owned(),
                    details: error.to_string(),
                    diagnostics: Vec::new(),
                });
                return;
            }
        };
        let parsed: serde_json::Value = match serde_json::from_str(&text) {
            Ok(parsed) => parsed,
            Err(error) => {
                self.outcome.failures.push(Failure {
                    key: key.to_owned(),
                    details: format!("the exported instance is not valid JSON: {error}"),
                    diagnostics: Vec::new(),
                });
                return;
            }
        };
        if !plan.presence.is_empty() {
            let present = plan
                .presence
                .iter()
                .filter(|path| matches!(lookup(value, path), Lookup::Found(_)))
                .map(|path| path.text().to_owned())
                .collect();
            self.outcome.present.insert(key.to_owned(), present);
        }
        if is_project(value) {
            self.outcome.projects.push(key.to_owned());
        }
        if plan.instance_text == InstanceText::Kept {
            self.outcome.texts.insert(key.to_owned(), text);
        }
        self.outcome.instances.insert(key.to_owned(), parsed);
    }

    /// The result key of an instance: its directory relative to the module
    /// root, qualified as `<directory>:<package>` when every package is
    /// evaluated.
    fn key_of(&self, directory: &Path, package: Option<&str>) -> String {
        let relative = relative_slash_path(&self.plan.module_root, directory);
        match package {
            Some(package) if self.plan.all_packages => format!("{relative}:{package}"),
            _ => relative,
        }
    }

    /// Applies the failure policy and builds the result.
    fn finish(self, skipped: Vec<SkippedDirectory>) -> Result<ModuleResult> {
        let plan = self.plan;
        let Outcome {
            instances,
            texts,
            projects,
            present,
            failures,
            mismatches,
            meta,
        } = self.outcome;
        let failed = |failures: &[Failure]| -> Vec<FailedInstance> {
            let mut failed: Vec<FailedInstance> = failures
                .iter()
                .map(|failure| FailedInstance {
                    instance: failure.key.clone(),
                    diagnostics: failure.diagnostics.clone(),
                })
                .collect();
            failed.sort_by(|a, b| a.instance.cmp(&b.instance));
            failed
        };
        let rendered = |failures: &[Failure]| -> Vec<String> {
            let mut lines: Vec<String> = failures.iter().map(Failure::render).collect();
            lines.sort();
            lines
        };

        if plan.failures == InstanceFailures::Fail && !failures.is_empty() {
            let lines = rendered(&failures);
            let message = format!(
                "{} instance(s) could not be evaluated:\n{}",
                lines.len(),
                lines.join("\n")
            );
            return Err(CueEngineError::cue_parse_failed(
                &plan.module_root,
                message,
                failed(&failures),
            ));
        }

        if instances.is_empty() {
            // A package filter can legitimately match no instance when the
            // directory holds only another package; load and build errors
            // remain failures.
            if plan.package.is_some() && failures.is_empty() {
                return Ok(empty_result(skipped));
            }
            let lines = rendered(&failures);
            let message = if !lines.is_empty() {
                format!("No instances could be evaluated:\n{}", lines.join("\n"))
            } else if !mismatches.is_empty() {
                format!("No instances could be evaluated: {}", mismatches.join("; "))
            } else {
                "No instances could be evaluated".to_owned()
            };
            return Err(CueEngineError::cue_parse_failed(
                &plan.module_root,
                message,
                failed(&failures),
            ));
        }

        let mut projects = projects;
        projects.sort();
        Ok(ModuleResult {
            instances,
            projects,
            meta,
            present,
            skipped_directories: skipped,
            instance_text: texts,
        })
    }
}

fn empty_result(skipped: Vec<SkippedDirectory>) -> ModuleResult {
    ModuleResult {
        skipped_directories: skipped,
        ..ModuleResult::default()
    }
}

fn reason_name(directory: &SkippedDirectory) -> &'static str {
    use crate::module::SkippedReason;
    match directory.reason {
        SkippedReason::Dot => "dot",
        SkippedReason::Underscore => "underscore",
        SkippedReason::Testdata => "testdata",
        SkippedReason::NestedModule => "nestedModule",
        SkippedReason::Unreadable => "unreadable",
        SkippedReason::Excluded => "excluded",
    }
}

/// The load argument for a target, relative to the directory the evaluation
/// starts at: `.` or `./<directory>/`, with the package selector.
fn load_argument(plan: &Plan, target: &Target) -> String {
    let relative = relative_slash_path(&plan.eval_dir, &target.directory);
    let location = if relative == "." {
        ".".to_owned()
    } else {
        format!("./{relative}")
    };
    match (&plan.package, plan.all_packages) {
        (_, true) => format!("{location}:*"),
        (Some(package), false) => format!("{location}:{package}"),
        (None, false) => location,
    }
}

fn load(
    plan: &Plan,
    args: &[String],
    sources: &mut InMemorySourceMap,
    diagnostics: &mut VecDiagnosticSink,
) -> std::result::Result<LoadResult, rscue_loader::LoaderError> {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    DefaultCueLoader::default().load_args(PackageLoaderLoadArgsArgs {
        working_dir: &plan.eval_dir,
        args: &refs,
        options: &LoadOptions::default(),
        source_map: sources,
        diagnostics,
    })
}

/// The package names the loadable `.cue` files of `directory` declare, or
/// `None` when a file cannot be read or scanned: the loader then reports it.
pub(super) fn declared_packages(directory: &Path) -> Option<BTreeSet<String>> {
    let entries = std::fs::read_dir(directory).ok()?;
    let mut declared = BTreeSet::new();
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|kind| kind.is_file())
            || !is_loadable_cue_file(&entry.file_name())
        {
            continue;
        }
        let source = std::fs::read_to_string(entry.path()).ok()?;
        let header = FastHeaderScanner.scan_header(&entry.path(), &source).ok()?;
        if let Some(package) = header.package {
            declared.insert(package);
        }
    }
    Some(declared)
}

/// The files a root package reads: its own and those of every package it
/// imports, transitively.
fn reachable_files(loaded: &LoadResult, root: usize) -> HashSet<FileId> {
    let mut files = HashSet::new();
    let mut seen = HashSet::new();
    let mut pending = vec![root];
    while let Some(index) = pending.pop() {
        if !seen.insert(index) {
            continue;
        }
        let package = &loaded.packages[index];
        files.extend(package.files.iter().map(|file| file.file_id));
        pending.extend(
            package
                .package_imports
                .iter()
                .filter_map(|key| loaded.by_key.get(key).copied()),
        );
    }
    files
}

/// Whether an instance declares a `name` field: the engine detects the field
/// only; it does not unify instances with `schema.#Project`.
fn is_project(value: &dyn ValueView) -> bool {
    parse_path("name").is_ok_and(|path| match lookup(value, &path) {
        Lookup::Found(field) => field.kind() != ValueKind::Bottom,
        Lookup::Absent => false,
    })
}
