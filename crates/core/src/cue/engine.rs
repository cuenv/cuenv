//! Pure-Rust CUE evaluation engine powered by `rscue`.

use super::directories::{
    DirectoryWalk, excluded_directories, is_loadable_cue_filename, recursive_directories,
};
use super::export::{
    ErrorFormatContext, EvalArenaInfo, collect_hard_errors, export_lenient_json,
    export_projected_json, export_strict_json, format_span, lookup_path, present_paths,
    validate_concrete_paths,
};
use super::metadata::{
    MetaExtractionContext, extract_field_meta, extract_references, extract_value_definition_meta,
};
use super::paths::{
    InstanceKeyInput, ParsedCuePath, PathSelector, ProjectionPath, absolute_path, exports_field,
    instance_key, lexical_normalize, module_relative, parse_concrete_paths, parse_projection_paths,
    relative_slash_path,
};
use super::task_names::{SCHEMA_PACKAGE_PATH, build_fills_overlay, discover_sequence_task_fills};
use super::types::{
    DEFAULT_MODULE_EVAL_TIMEOUT, DEFAULT_TASK_FIELD, EVAL_TIMEOUT_ENV_VAR, FieldMeta,
    InstanceFailures, InstanceText, ModuleEvalOptions, ModuleResult, PackageScope,
    SkippedDirectories, UnifySource,
};
use super::vfs::BoundedOsFileSystem;
use super::{CueEngineError, Diagnostic, DiagnosticKind, FailedInstance, Result};
use rscue_core::{
    FileId, InMemorySourceMap, PkgId, Severity, SourceFile, SourceMap, Span, ValueKind,
    VecDiagnosticSink,
};
use rscue_evaluator::embed::inject_embeds_in_package;
use rscue_evaluator::value_view::freeze_vertex;
use rscue_evaluator::{
    CloseMode, Conjunct, ConjunctSource, CueEvalEngine, EvalArena, EvalNode, EvalPackageEntry,
    EvaluatedValue, Evaluator, ResolvedImportEntry, VertexId,
};
use rscue_hir::{Compiler, CueCompiler, HirArena, HirPackageId, ParsedFile};
use rscue_loader::{
    CueModFileParser, CueModuleRegistry, CuePackageLoader, CueRegistryConfig, DefaultBuildFilter,
    FastHeaderScanner, HeaderScanner, LoadOptions, LoadResult, LoaderError, ModFileParser,
    PackageLoader, UreqOciRegistryClient,
};
use rscue_parser::ast::{AstArena, File};
use rscue_stdlib::{DefaultStdlibRegistry, StdlibRegistry};
use rustc_hash::FxHashMap;
use serde::de::DeserializeOwned;
use std::collections::{BTreeSet, HashMap};
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, sync_channel};
use std::time::{Duration, Instant};
use std::{fs, thread};
use tracing::instrument;

/// Stack size (32 MiB) for worker threads executing deep CUE lattice evaluations.
const EVAL_WORKER_STACK_BYTES: usize = 32 * 1024 * 1024;

/// Concrete `rscue-loader` type backed by [`BoundedOsFileSystem`] and OCI registry support.
pub type BoundedCueLoader = CuePackageLoader<
    BoundedOsFileSystem,
    FastHeaderScanner,
    CueModFileParser,
    DefaultBuildFilter,
    UreqOciRegistryClient,
>;

/// Context for waiting on a module evaluation worker thread.
pub struct ModuleEvalWait<'wait> {
    pub module_root: &'wait Path,
    pub package_name: &'wait str,
    pub timeout: Duration,
}

/// Return the evaluator version identifier.
///
/// # Errors
///
/// Currently infallible; returns `Result` for API compatibility.
pub fn get_bridge_version() -> Result<String> {
    Ok(format!("bridge/1 (rscue {})", env!("CARGO_PKG_VERSION")))
}

/// Configured timeout for CUE evaluation calls.
///
/// Reads [`EVAL_TIMEOUT_ENV_VAR`], defaulting to [`DEFAULT_MODULE_EVAL_TIMEOUT`].
///
/// # Errors
///
/// Returns [`CueEngineError::Configuration`] when [`EVAL_TIMEOUT_ENV_VAR`] is set to
/// a non-UTF-8 or non-positive integer value.
pub fn evaluation_timeout() -> Result<Duration> {
    parse_module_eval_timeout(std::env::var_os(EVAL_TIMEOUT_ENV_VAR).as_deref())
}

pub fn parse_module_eval_timeout(raw: Option<&OsStr>) -> Result<Duration> {
    let Some(value) = raw else {
        return Ok(DEFAULT_MODULE_EVAL_TIMEOUT);
    };
    let text = value.to_str().ok_or_else(|| {
        CueEngineError::configuration(format!(
            "{EVAL_TIMEOUT_ENV_VAR} must be valid UTF-8 and a positive whole number of seconds"
        ))
    })?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(DEFAULT_MODULE_EVAL_TIMEOUT);
    }
    let seconds = trimmed.parse::<u64>().map_err(|_| {
        CueEngineError::configuration(format!(
            "Invalid {EVAL_TIMEOUT_ENV_VAR} value {trimmed:?}: expected a positive whole number of seconds"
        ))
    })?;
    if seconds == 0 {
        return Err(CueEngineError::configuration(format!(
            "Invalid {EVAL_TIMEOUT_ENV_VAR} value {trimmed:?}: expected a positive whole number of seconds"
        )));
    }
    Ok(Duration::from_secs(seconds))
}

pub fn receive_module_eval_result<T>(
    rx: &Receiver<Result<T>>,
    wait: &ModuleEvalWait<'_>,
) -> Result<T> {
    match rx.recv_timeout(wait.timeout) {
        Ok(result) => result,
        Err(RecvTimeoutError::Timeout) => Err(CueEngineError::cue_parse(
            wait.module_root,
            format!(
                "CUE evaluation timed out after {}s while evaluating {} (package {:?}); \
                 set {EVAL_TIMEOUT_ENV_VAR} to increase the timeout",
                wait.timeout.as_secs(),
                wait.module_root.display(),
                wait.package_name,
            ),
        )),
        Err(RecvTimeoutError::Disconnected) => Err(CueEngineError::cue_parse(
            wait.module_root,
            "CUE evaluation worker exited unexpectedly",
        )),
    }
}

fn run_with_timeout<T: Send + 'static>(
    wait: &ModuleEvalWait<'_>,
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    let (tx, rx) = sync_channel(1);
    let root_for_panic = wait.module_root.to_path_buf();
    let spawn = thread::Builder::new()
        .name("cuenv-cue-eval".to_owned())
        .stack_size(EVAL_WORKER_STACK_BYTES)
        .spawn(move || {
            let outcome = match catch_unwind(AssertUnwindSafe(work)) {
                Ok(res) => res,
                Err(payload) => {
                    let msg = payload
                        .downcast_ref::<&str>()
                        .map(|s| (*s).to_owned())
                        .or_else(|| payload.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "internal evaluator panic".to_owned());
                    Err(CueEngineError::cue_parse(
                        &root_for_panic,
                        format!("internal CUE evaluator error: {msg}"),
                    ))
                }
            };
            let _ = tx.send(outcome);
        });
    if let Err(error) = spawn {
        return Err(CueEngineError::configuration(format!(
            "Failed to spawn CUE evaluation worker thread: {error}"
        )));
    }
    receive_module_eval_result(&rx, wait)
}

/// Validate a filesystem path argument (non-empty, UTF-8, no NUL bytes).
pub fn validate_path_arg(path: &Path, label: &str) -> Result<String> {
    let text = path
        .to_str()
        .ok_or_else(|| CueEngineError::configuration(format!("{label} must be valid UTF-8")))?;
    if text.is_empty() {
        return Err(CueEngineError::configuration(format!(
            "{label} must not be empty"
        )));
    }
    if text.contains('\0') {
        return Err(CueEngineError::configuration(format!(
            "{label} must not contain NUL bytes"
        )));
    }
    Ok(text.to_owned())
}

/// Validate a package name argument (no NUL bytes).
pub fn validate_package_arg(package: &str) -> Result<()> {
    if package.contains('\0') {
        return Err(CueEngineError::configuration(
            "package name must not contain NUL bytes",
        ));
    }
    Ok(())
}

/// Construct a [`BoundedCueLoader`] using `$CUE_REGISTRY`.
pub fn create_loader(
    module_root: Option<PathBuf>,
    overlays: FxHashMap<PathBuf, String>,
) -> Result<BoundedCueLoader> {
    let registry_config = CueRegistryConfig::from_env().map_err(|error| {
        CueEngineError::configuration(format!("Invalid CUE_REGISTRY configuration: {error}"))
    })?;
    let oci = UreqOciRegistryClient::new(registry_config);
    let fs = BoundedOsFileSystem::new(module_root, overlays);
    let mod_registry = CueModuleRegistry::new(fs, CueModFileParser, oci, true);
    Ok(CuePackageLoader::new(
        mod_registry,
        FastHeaderScanner,
        CueModFileParser,
        DefaultBuildFilter,
    ))
}

/// Evaluate a single `.cue` file in isolation (without sibling files) while preserving
/// module imports from any enclosing `cue.mod`.
///
/// # Errors
///
/// Returns an error if the file path is invalid, cannot be loaded/parsed, fails evaluation,
/// or is not concrete.
#[instrument(skip_all)]
pub fn evaluate_cue_file(file_path: &Path) -> Result<serde_json::Value> {
    validate_path_arg(file_path, "file_path")?;
    let abs_file = absolute_path(file_path)?;
    let _ = CueRegistryConfig::from_env().map_err(|error| {
        CueEngineError::configuration(format!("Invalid CUE_REGISTRY configuration: {error}"))
    })?;
    let timeout = evaluation_timeout()?;
    let wait = ModuleEvalWait {
        module_root: &abs_file,
        package_name: "",
        timeout,
    };

    let worker_file = abs_file.clone();
    run_with_timeout(&wait, move || evaluate_cue_file_inner(&worker_file))
}

fn evaluate_cue_file_inner(abs_file: &Path) -> Result<serde_json::Value> {
    let parent_dir = abs_file.parent().unwrap_or_else(|| Path::new("."));
    let mut loader = create_loader(None, FxHashMap::default())?;
    let mut source_map = InMemorySourceMap::new();
    let mut load_diags = VecDiagnosticSink::new();
    let load_opts = LoadOptions {
        parallel: false,
        ..LoadOptions::default()
    };

    let load_result = loader
        .load_files(
            parent_dir,
            &[abs_file],
            &load_opts,
            &mut source_map,
            &mut load_diags,
        )
        .map_err(|error| CueEngineError::cue_parse(abs_file, error.to_string()))?;

    let Some(&root_idx) = load_result.roots.first() else {
        return Err(CueEngineError::cue_parse(
            abs_file,
            format!("no CUE package loaded from {}", abs_file.display()),
        ));
    };
    let effective_root = load_result.packages[root_idx]
        .module_root
        .as_deref()
        .unwrap_or(parent_dir);

    let mut compiled =
        compile_loaded_packages(&load_result, &source_map, effective_root).map_err(|failure| {
            CueEngineError::cue_parse_failed(
                abs_file,
                failure.message,
                vec![FailedInstance {
                    instance: abs_file.display().to_string(),
                    diagnostics: failure.diagnostics,
                }],
            )
        })?;

    let eval_value = evaluate_single_package_value(&mut compiled.hir, &compiled.packages, root_idx);
    let err_ctx = ErrorFormatContext {
        source_map: &source_map,
        module_root: effective_root,
        eval_info: None,
    };
    let hard_errors = collect_hard_errors(&eval_value, &err_ctx);
    if !hard_errors.is_empty() {
        return Err(CueEngineError::cue_parse(abs_file, hard_errors.join("\n")));
    }

    let json_text = export_strict_json(&eval_value, &err_ctx)
        .map_err(|errors| CueEngineError::cue_parse(abs_file, errors.join("\n")))?;
    serde_json::from_str(&json_text).map_err(|error| {
        CueEngineError::cue_parse(abs_file, format!("failed to parse exported JSON: {error}"))
    })
}

/// Evaluate a CUE module (single directory or recursively) with configurable options.
///
/// # Errors
///
/// Returns an error if options or inputs are invalid, evaluation times out, or instances fail
/// according to [`ModuleEvalOptions::instance_failures`].
#[instrument(skip_all, fields(module_root = %module_root.display(), package_name))]
pub fn evaluate_module(
    module_root: &Path,
    package_name: &str,
    options: Option<&ModuleEvalOptions>,
) -> Result<ModuleResult> {
    tracing::info!("Starting module-wide CUE evaluation");
    let started = Instant::now();

    let validated = validate_module_request(module_root, package_name, options)?;
    let timeout = evaluation_timeout()?;
    let wait_root = validated.abs_module_root.clone();
    let wait_pkg = validated.effective_package_name.clone();
    let wait = ModuleEvalWait {
        module_root: &wait_root,
        package_name: &wait_pkg,
        timeout,
    };

    let result = run_with_timeout(&wait, move || evaluate_module_inner(&validated))?;

    let total_duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    tracing::debug!(
        instance_count = result.instances.len(),
        total_duration_ms,
        "Completed module-wide CUE evaluation"
    );
    Ok(result)
}

/// Evaluate a single CUE package directory and return its JSON text.
///
/// Discovers the nearest enclosing `cue.mod` directory so imports inside the
/// containing module resolve automatically; falls back to standalone evaluation
/// when no `cue.mod` exists above `dir_path`.
///
/// # Errors
///
/// Returns an error if the directory is invalid/missing, no matching package exists,
/// or CUE evaluation fails.
pub fn evaluate_cue_package(dir_path: &Path, package_name: &str) -> Result<String> {
    validate_path_arg(dir_path, "dir_path")?;
    validate_package_arg(package_name)?;

    let canonical_dir = fs::canonicalize(dir_path).map_err(|error| {
        CueEngineError::cue_parse(
            dir_path,
            format!("Cannot access directory {}: {error}", dir_path.display()),
        )
    })?;
    if !canonical_dir.is_dir() {
        return Err(CueEngineError::cue_parse(
            dir_path,
            format!("Path {} is not a directory", dir_path.display()),
        ));
    }

    let module_root =
        find_nearest_module_root(&canonical_dir).unwrap_or_else(|| canonical_dir.clone());

    let options = ModuleEvalOptions {
        recursive: false,
        package_name: (!package_name.is_empty()).then(|| package_name.to_owned()),
        target_dir: Some(canonical_dir.to_string_lossy().into_owned()),
        instance_text: InstanceText::Kept,
        instance_failures: InstanceFailures::Fail,
        ..ModuleEvalOptions::default()
    };

    let result = evaluate_module(&module_root, package_name, Some(&options))?;
    result.instance_text.into_values().next().ok_or_else(|| {
        CueEngineError::cue_parse(
            dir_path,
            format!(
                "No CUE package {:?} found in {}",
                package_name,
                dir_path.display()
            ),
        )
    })
}

/// Evaluate a single CUE package directory and deserialize its JSON output into `T`.
///
/// # Errors
///
/// Returns an error if package evaluation fails or JSON deserialization into `T` fails.
pub fn evaluate_cue_package_typed<T: DeserializeOwned>(
    dir_path: &Path,
    package_name: &str,
) -> Result<T> {
    let json = evaluate_cue_package(dir_path, package_name)?;
    serde_json::from_str(&json).map_err(|error| {
        CueEngineError::cue_parse(
            dir_path,
            format!("Failed to deserialize CUE evaluation result: {error}"),
        )
    })
}

fn find_nearest_module_root(start_dir: &Path) -> Option<PathBuf> {
    let mut current = Some(start_dir);
    while let Some(dir) = current {
        if dir.join("cue.mod").join("module.cue").is_file() || dir.join("cue.mod").is_dir() {
            return Some(dir.to_path_buf());
        }
        current = dir.parent();
    }
    None
}

struct ValidatedModuleRequest {
    abs_module_root: PathBuf,
    eval_dir: PathBuf,
    effective_package_name: String,
    package_scope: PackageScope,
    recursive: bool,
    with_meta: bool,
    with_references: bool,
    instance_failures: InstanceFailures,
    instance_text: InstanceText,
    skipped_directories: SkippedDirectories,
    exclude_directories: Vec<String>,
    concrete_paths: Vec<ParsedCuePath>,
    export_paths: Vec<ProjectionPath>,
    presence_paths: Vec<ProjectionPath>,
    task_field: String,
    unify: Vec<UnifySource>,
}

fn validate_module_request(
    module_root: &Path,
    package_name: &str,
    options: Option<&ModuleEvalOptions>,
) -> Result<ValidatedModuleRequest> {
    validate_path_arg(module_root, "module_root")?;
    validate_package_arg(package_name)?;

    let opts = options.cloned().unwrap_or_default();
    if let Some(ref opt_pkg) = opts.package_name {
        validate_package_arg(opt_pkg)?;
    }
    if let Some(ref target_dir) = opts.target_dir
        && target_dir.contains('\0')
    {
        return Err(CueEngineError::configuration(
            "target_dir must not contain NUL bytes",
        ));
    }
    for source in &opts.unify {
        if source.dir.contains('\0')
            || source
                .module_root
                .as_deref()
                .is_some_and(|root| root.contains('\0'))
        {
            return Err(CueEngineError::configuration(
                "unify paths must not contain NUL bytes",
            ));
        }
    }

    if opts.package_scope == PackageScope::All
        && (!package_name.is_empty()
            || opts
                .package_name
                .as_deref()
                .is_some_and(|pkg| !pkg.is_empty()))
    {
        return Err(CueEngineError::configuration(
            "packageScope \"all\" cannot be combined with a package name",
        ));
    }

    let effective_package_name = if opts.package_scope == PackageScope::All {
        String::new()
    } else if let Some(ref opt_pkg) = opts.package_name
        && !opt_pkg.is_empty()
    {
        opt_pkg.clone()
    } else {
        package_name.to_owned()
    };

    if !opts.unify.is_empty() {
        if opts.recursive {
            return Err(CueEngineError::configuration(
                "unify cannot be combined with recursive evaluation",
            ));
        }
        if opts.package_scope == PackageScope::All || effective_package_name.is_empty() {
            return Err(CueEngineError::configuration(
                "unify requires a named package",
            ));
        }
    }

    let concrete_paths = parse_concrete_paths(&opts.concrete_paths)?;
    let export_paths = parse_projection_paths("exportPaths", &opts.export_paths)?;
    let presence_paths = parse_projection_paths("presencePaths", &opts.presence_paths)?;

    let _ = CueRegistryConfig::from_env().map_err(|error| {
        CueEngineError::configuration(format!("Invalid CUE_REGISTRY configuration: {error}"))
    })?;

    let abs_module_root = absolute_path(module_root)?;
    let eval_dir = match opts.target_dir.as_deref() {
        Some(dir) if !dir.is_empty() => absolute_path(Path::new(dir))?,
        _ => abs_module_root.clone(),
    };

    let task_field = opts
        .task_field
        .unwrap_or_else(|| DEFAULT_TASK_FIELD.to_owned());

    Ok(ValidatedModuleRequest {
        abs_module_root,
        eval_dir,
        effective_package_name,
        package_scope: opts.package_scope,
        recursive: opts.recursive,
        with_meta: opts.with_meta,
        with_references: opts.with_references,
        instance_failures: opts.instance_failures,
        instance_text: opts.instance_text,
        skipped_directories: opts.skipped_directories,
        exclude_directories: opts.exclude_directories,
        concrete_paths,
        export_paths,
        presence_paths,
        task_field,
        unify: opts.unify,
    })
}

/// One `(directory, optional package)` instance discovered to evaluate.
struct DiscoveredTarget {
    directory: PathBuf,
    package_name: Option<String>,
}

/// An error collected for one failed instance.
struct RecordedFailure {
    key: String,
    message: String,
    diagnostics: Vec<Diagnostic>,
}

/// Internal compilation error carrying formatted message and safe diagnostics.
pub struct CompileFailure {
    pub message: String,
    pub diagnostics: Vec<Diagnostic>,
}

/// A compiled package entry ready to register on [`CueEvalEngine`].
pub struct CompiledPackageEntry {
    pub canonical_key: String,
    pub pkg_id: PkgId,
    pub hir_pkg: HirPackageId,
    pub allow_embedding_siblings: bool,
    pub import_targets: FxHashMap<String, ResolvedImportEntry>,
    pub file_ids: Vec<FileId>,
}

/// Compiled HIR arena + package metadata for one evaluation unit.
pub struct CompiledLoadedSet {
    pub hir: HirArena,
    pub packages: Vec<CompiledPackageEntry>,
}

fn evaluate_module_inner(request: &ValidatedModuleRequest) -> Result<ModuleResult> {
    if !request.eval_dir.is_dir() {
        return Err(CueEngineError::cue_parse(
            &request.eval_dir,
            format!("directory '{}' does not exist", request.eval_dir.display()),
        ));
    }

    let mut result = ModuleResult::default();
    let mut failures: Vec<RecordedFailure> = Vec::new();
    let targets = discover_targets(request, &mut result, &mut failures);

    let stdlib = DefaultStdlibRegistry::new();
    for target in targets {
        let runner = InstanceEvaluator {
            request,
            stdlib: &stdlib,
        };
        runner.evaluate_target(&target, &mut result, &mut failures);
    }

    if !failures.is_empty() {
        failures.sort_by(|left, right| left.key.cmp(&right.key));
        let failed_instances: Vec<FailedInstance> = failures
            .iter()
            .map(|failure| FailedInstance {
                instance: failure.key.clone(),
                diagnostics: failure.diagnostics.clone(),
            })
            .collect();

        if request.instance_failures == InstanceFailures::Fail {
            let message = format_failures_message(&failures, FailureHeadline::Counted);
            return Err(CueEngineError::cue_parse_failed(
                &request.eval_dir,
                message,
                failed_instances,
            ));
        }

        if result.instances.is_empty() {
            let message = format_failures_message(&failures, FailureHeadline::AllFailed);
            return Err(CueEngineError::cue_parse_failed(
                &request.eval_dir,
                message,
                failed_instances,
            ));
        }
    }

    result.projects.sort();
    Ok(result)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FailureHeadline {
    Counted,
    AllFailed,
}

fn format_failures_message(failures: &[RecordedFailure], headline: FailureHeadline) -> String {
    let mut out = match headline {
        FailureHeadline::Counted => {
            format!("{} instance(s) could not be evaluated:", failures.len())
        }
        FailureHeadline::AllFailed => "No instances could be evaluated:".to_owned(),
    };
    for failure in failures {
        let _ = write!(out, "\n  {}: {}", failure.key, failure.message);
    }
    out
}

fn discover_targets(
    request: &ValidatedModuleRequest,
    result: &mut ModuleResult,
    failures: &mut Vec<RecordedFailure>,
) -> Vec<DiscoveredTarget> {
    let directories = if request.recursive {
        let walk = recursive_directories(&DirectoryWalk {
            root: &request.eval_dir,
            module_root: &request.abs_module_root,
            skipped_policy: request.skipped_directories,
            excluded: excluded_directories(&request.exclude_directories),
        });
        result.skipped_directories = walk.skipped;
        walk.directories
    } else {
        vec![request.eval_dir.clone()]
    };

    let mut targets = Vec::new();
    for dir in directories {
        if request.package_scope == PackageScope::All {
            let mut scanner = DirPackageDiscovery {
                module_root: &request.abs_module_root,
                targets: &mut targets,
                failures,
            };
            scanner.scan_dir(&dir);
        } else if !request.effective_package_name.is_empty() {
            targets.push(DiscoveredTarget {
                directory: dir,
                package_name: Some(request.effective_package_name.clone()),
            });
        } else {
            targets.push(DiscoveredTarget {
                directory: dir,
                package_name: None,
            });
        }
    }
    targets
}

struct DirPackageDiscovery<'disc> {
    module_root: &'disc Path,
    targets: &'disc mut Vec<DiscoveredTarget>,
    failures: &'disc mut Vec<RecordedFailure>,
}

impl DirPackageDiscovery<'_> {
    fn scan_dir(&mut self, dir: &Path) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        let mut cue_paths: Vec<PathBuf> = Vec::new();
        for entry_result in entries {
            let Ok(entry) = entry_result else {
                continue;
            };
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                continue;
            }
            let name = entry.file_name();
            if is_loadable_cue_filename(&name.to_string_lossy()) {
                cue_paths.push(entry.path());
            }
        }
        cue_paths.sort();

        let mut packages: BTreeSet<String> = BTreeSet::new();
        for path in cue_paths {
            let Ok(source) = fs::read_to_string(&path) else {
                continue;
            };
            match FastHeaderScanner.scan_header(&path, &source) {
                Ok(header) => {
                    if let Some(pkg) = header.package {
                        packages.insert(pkg);
                    }
                }
                Err(error) => {
                    let key = relative_slash_path(self.module_root, dir);
                    let diags = syntax_diagnostics_for_file(self.module_root, &path, &source);
                    self.failures.push(RecordedFailure {
                        key,
                        message: error.to_string(),
                        diagnostics: diags,
                    });
                }
            }
        }

        for pkg in packages {
            self.targets.push(DiscoveredTarget {
                directory: dir.to_path_buf(),
                package_name: Some(pkg),
            });
        }
    }
}

struct InstanceEvaluator<'eval> {
    request: &'eval ValidatedModuleRequest,
    stdlib: &'eval DefaultStdlibRegistry,
}

impl InstanceEvaluator<'_> {
    fn evaluate_target(
        &self,
        target: &DiscoveredTarget,
        result: &mut ModuleResult,
        failures: &mut Vec<RecordedFailure>,
    ) {
        let key = instance_key(&InstanceKeyInput {
            module_root: &self.request.abs_module_root,
            directory: &target.directory,
            package_name: target.package_name.as_deref(),
            scope: self.request.package_scope,
        });

        let mut loader = match create_loader(
            Some(self.request.abs_module_root.clone()),
            FxHashMap::default(),
        ) {
            Ok(loader) => loader,
            Err(error) => {
                failures.push(RecordedFailure {
                    key,
                    message: error.to_string(),
                    diagnostics: Vec::new(),
                });
                return;
            }
        };

        let load_target = match target.package_name.as_deref() {
            Some(pkg) if !pkg.is_empty() => format!("{}:{pkg}", target.directory.display()),
            _ => target.directory.to_string_lossy().into_owned(),
        };

        let mut source_map = InMemorySourceMap::new();
        let mut load_diags = VecDiagnosticSink::new();
        let load_opts = LoadOptions {
            parallel: false,
            ..LoadOptions::default()
        };

        let load_result = match loader.load_package(
            &self.request.abs_module_root,
            &load_target,
            &load_opts,
            &mut source_map,
            &mut load_diags,
        ) {
            Ok(result) => result,
            Err(LoaderError::NoCueFiles { .. }) => return,
            Err(error) => {
                let diagnostics =
                    diagnostics_from_loader_error(&self.request.abs_module_root, target, &error);
                failures.push(RecordedFailure {
                    key,
                    message: error.to_string(),
                    diagnostics,
                });
                return;
            }
        };

        let Some(&root_idx) = load_result.roots.first() else {
            return;
        };

        // Load optional `unify` overlay sources into the same `source_map`.
        let mut unify_loads: Vec<(LoadResult, PathBuf)> = Vec::new();
        for unify_source in &self.request.unify {
            match self.load_unify_source(unify_source, &mut source_map) {
                Ok(Some(extra)) => unify_loads.push(extra),
                Ok(None) => {}
                Err(failure) => {
                    failures.push(RecordedFailure {
                        key,
                        message: failure.message,
                        diagnostics: failure.diagnostics,
                    });
                    return;
                }
            }
        }

        let mut compiled = match compile_loaded_with_unify(&CompileBatch {
            main_loaded: &load_result,
            unify_loads: &unify_loads,
            source_map: &source_map,
            module_root: &self.request.abs_module_root,
        }) {
            Ok(compiled) => compiled,
            Err(failure) => {
                failures.push(RecordedFailure {
                    key,
                    message: failure.message,
                    diagnostics: failure.diagnostics,
                });
                return;
            }
        };

        let pass_out = self.eval_compiled_with_task_names(&mut compiled, root_idx, &source_map);
        let eval_value = pass_out.value;
        let eval_arena = pass_out.arena;
        let root_vertex = pass_out.root_vertex;
        let eval_packages = pass_out.packages;

        let err_ctx = ErrorFormatContext {
            source_map: &source_map,
            module_root: &self.request.abs_module_root,
            eval_info: Some(EvalArenaInfo {
                hir: &compiled.hir,
                arena: &eval_arena,
                root_vertex,
                packages: &eval_packages,
            }),
        };

        let hard_errors = collect_hard_errors(&eval_value, &err_ctx);
        if !hard_errors.is_empty() {
            failures.push(RecordedFailure {
                key,
                message: hard_errors.join("\n"),
                diagnostics: Vec::new(),
            });
            return;
        }

        if !self.request.concrete_paths.is_empty()
            && let Err(concrete_errors) =
                validate_concrete_paths(&eval_value, &self.request.concrete_paths, &err_ctx)
        {
            failures.push(RecordedFailure {
                key,
                message: concrete_errors.join("\n"),
                diagnostics: Vec::new(),
            });
            return;
        }

        // Track projects (instances with a non-error `name` field).
        let name_selector = [PathSelector::Field("name".to_owned())];
        if let Some(name_val) = lookup_path(&eval_value, &name_selector)
            && name_val.kind() != ValueKind::Bottom
        {
            result.projects.push(key.clone());
        }

        let json_text = if self.request.export_paths.is_empty() {
            export_lenient_json(&eval_value)
        } else {
            export_projected_json(&eval_value, &self.request.export_paths)
        };

        let json_value: serde_json::Value = match serde_json::from_str(&json_text) {
            Ok(val) => val,
            Err(error) => {
                failures.push(RecordedFailure {
                    key,
                    message: format!("failed to parse exported JSON: {error}"),
                    diagnostics: Vec::new(),
                });
                return;
            }
        };

        result.instances.insert(key.clone(), json_value);
        if self.request.instance_text == InstanceText::Kept {
            result.instance_text.insert(key.clone(), json_text);
        }
        if !self.request.presence_paths.is_empty() {
            let present = present_paths(&eval_value, &self.request.presence_paths);
            result.present.insert(key.clone(), present);
        }

        if self.request.with_meta || self.request.with_references {
            let root_file_ids = &compiled.packages[root_idx].file_ids;
            let parsed_root: Vec<(&File, &AstArena)> = root_file_ids
                .iter()
                .filter_map(|fid| compiled.parsed_files.get(fid).map(|(f, a)| (f, a)))
                .collect();
            let meta_ctx = MetaExtractionContext {
                module_root: &self.request.abs_module_root,
                instance_dir: &target.directory,
                instance_key: &key,
                source_map: &source_map,
                parsed_files: &parsed_root,
                hir: &compiled.hir,
                arena: &eval_arena,
                root_vertex,
            };
            merge_instance_meta(
                &meta_ctx,
                if self.request.with_references {
                    IncludeReferences::Yes
                } else {
                    IncludeReferences::No
                },
                &mut result.meta,
            );
        }
    }

    fn load_unify_source(
        &self,
        source: &UnifySource,
        source_map: &mut InMemorySourceMap,
    ) -> std::result::Result<Option<(LoadResult, PathBuf)>, CompileFailure> {
        let abs_dir = absolute_path(Path::new(&source.dir)).map_err(|error| CompileFailure {
            message: error.to_string(),
            diagnostics: Vec::new(),
        })?;
        if !abs_dir.is_dir() {
            return Ok(None);
        }
        let abs_root = match source.module_root.as_deref() {
            Some(root) if !root.is_empty() => {
                absolute_path(Path::new(root)).map_err(|error| CompileFailure {
                    message: error.to_string(),
                    diagnostics: Vec::new(),
                })?
            }
            _ => find_nearest_module_root(&abs_dir).unwrap_or_else(|| abs_dir.clone()),
        };

        let mut loader =
            create_loader(Some(abs_root.clone()), FxHashMap::default()).map_err(|error| {
                CompileFailure {
                    message: error.to_string(),
                    diagnostics: Vec::new(),
                }
            })?;
        let target = format!(
            "{}:{}",
            abs_dir.display(),
            self.request.effective_package_name
        );
        let mut load_diags = VecDiagnosticSink::new();
        let load_opts = LoadOptions {
            parallel: false,
            ..LoadOptions::default()
        };

        match loader.load_package(&abs_root, &target, &load_opts, source_map, &mut load_diags) {
            Ok(load_result) => Ok(Some((load_result, abs_root))),
            Err(LoaderError::NoCueFiles { .. }) => Ok(None),
            Err(error) => Err(CompileFailure {
                message: error.to_string(),
                diagnostics: Vec::new(),
            }),
        }
    }

    fn eval_compiled_with_task_names(
        &self,
        compiled: &mut CompiledWithUnify,
        root_idx: usize,
        source_map: &InMemorySourceMap,
    ) -> EvalPassOutput {
        let first = self.run_eval_pass(compiled, root_idx, None);

        let err_ctx = ErrorFormatContext {
            source_map,
            module_root: &self.request.abs_module_root,
            eval_info: None,
        };
        if !collect_hard_errors(&first.value, &err_ctx).is_empty() {
            return first;
        }

        if !exports_field(&self.request.export_paths, &self.request.task_field) {
            return first;
        }

        let schema_pkg_id = compiled.packages.iter().find_map(|pkg| {
            let is_schema = pkg.canonical_key == SCHEMA_PACKAGE_PATH
                || pkg
                    .canonical_key
                    .starts_with(&format!("{SCHEMA_PACKAGE_PATH}@"))
                || pkg
                    .canonical_key
                    .starts_with(&format!("{SCHEMA_PACKAGE_PATH}:"));
            is_schema.then_some(pkg.pkg_id)
        });
        let Some(schema_pkg_id) = schema_pkg_id else {
            return first;
        };

        let fills = discover_sequence_task_fills(&first.value, &self.request.task_field);
        if fills.is_empty() {
            return first;
        }

        let overlay_struct = build_fills_overlay(&fills, schema_pkg_id, &mut compiled.hir);
        let combined = self.run_eval_pass(compiled, root_idx, Some(overlay_struct));
        if collect_hard_errors(&combined.value, &err_ctx).is_empty() {
            return combined;
        }

        // Fall back to incremental fill acceptance when a sequence aliases or contains
        // another sequence so the first name wins without failing the whole evaluation.
        let mut accepted = Vec::with_capacity(fills.len());
        let mut best = first;
        for fill in fills {
            let mut candidate = accepted.clone();
            candidate.push(fill.clone());
            let overlay = build_fills_overlay(&candidate, schema_pkg_id, &mut compiled.hir);
            let next = self.run_eval_pass(compiled, root_idx, Some(overlay));
            if collect_hard_errors(&next.value, &err_ctx).is_empty() {
                accepted = candidate;
                best = next;
            }
        }
        best
    }

    fn run_eval_pass(
        &self,
        compiled: &mut CompiledWithUnify,
        root_idx: usize,
        overlay_struct: Option<rscue_hir::HirStructId>,
    ) -> EvalPassOutput {
        let mut engine =
            CueEvalEngine::new(&mut compiled.hir, self.stdlib, Vec::new(), false, false);
        for entry in &compiled.packages {
            engine.register_package(
                entry.canonical_key.clone(),
                entry.pkg_id,
                entry.hir_pkg,
                entry.allow_embedding_siblings,
                entry.import_targets.clone(),
            );
        }

        let primary_root_vertex = engine.state.packages[root_idx].root_vertex;
        let primary_root_env = engine.state.packages[root_idx].root_env;

        for &unify_idx in &compiled.unify_root_indices {
            let unify_root_vertex = engine.state.packages[unify_idx].root_vertex;
            let unify_span = engine
                .state
                .hir
                .package(engine.state.packages[unify_idx].hir_pkg)
                .span;
            engine
                .state
                .arena
                .vertex_mut(primary_root_vertex)
                .conjuncts
                .push(Conjunct {
                    env: primary_root_env,
                    source: ConjunctSource::Vertex(unify_root_vertex),
                    close_mode: CloseMode::Open,
                    span: unify_span,
                    caller_env: None,
                });
        }

        if let Some(struct_id) = overlay_struct {
            engine
                .state
                .arena
                .vertex_mut(primary_root_vertex)
                .conjuncts
                .push(Conjunct {
                    env: primary_root_env,
                    source: ConjunctSource::Struct(struct_id),
                    close_mode: CloseMode::Open,
                    span: Span::dummy(),
                    caller_env: None,
                });
        }

        let evaluated_root = engine.eval_package(root_idx);
        let mut memo: FxHashMap<_, Arc<EvalNode>> = FxHashMap::default();
        let frozen = freeze_vertex(
            evaluated_root,
            &engine.state.arena,
            engine.state.hir.interner(),
            &mut memo,
        );
        let eval_value = EvaluatedValue::new(frozen, engine.state.diagnostics.clone());
        EvalPassOutput {
            value: eval_value,
            arena: engine.state.arena,
            root_vertex: evaluated_root,
            packages: engine.state.packages,
        }
    }
}

struct EvalPassOutput {
    value: EvaluatedValue,
    arena: EvalArena,
    root_vertex: VertexId,
    packages: Vec<EvalPackageEntry>,
}

struct CompiledWithUnify {
    hir: HirArena,
    packages: Vec<CompiledPackageEntry>,
    unify_root_indices: Vec<usize>,
    parsed_files: FxHashMap<FileId, (File, AstArena)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IncludeReferences {
    Yes,
    No,
}

fn merge_instance_meta(
    ctx: &MetaExtractionContext<'_>,
    include_references: IncludeReferences,
    target: &mut HashMap<String, FieldMeta>,
) {
    let caller_meta = extract_field_meta(ctx);
    let def_meta = extract_value_definition_meta(ctx);

    for (key, meta) in caller_meta {
        target.insert(key, meta);
    }
    for (key, def) in def_meta {
        target
            .entry(key)
            .and_modify(|existing| {
                existing
                    .definition_directory
                    .clone_from(&def.definition_directory);
                existing
                    .definition_filename
                    .clone_from(&def.definition_filename);
                existing.definition_line = def.definition_line;
            })
            .or_insert(def);
    }

    if include_references == IncludeReferences::Yes {
        let refs = extract_references(ctx);
        for (key, ref_path) in refs {
            target
                .entry(key)
                .and_modify(|existing| {
                    existing.reference = Some(ref_path.clone());
                })
                .or_insert_with(|| FieldMeta {
                    reference: Some(ref_path),
                    ..FieldMeta::default()
                });
        }
    }
}

/// Compile a [`LoadResult`] into a [`CompiledLoadedSet`] with `@embed` values injected.
pub fn compile_loaded_packages(
    loaded: &LoadResult,
    source_map: &InMemorySourceMap,
    module_root: &Path,
) -> std::result::Result<CompiledLoadedSet, CompileFailure> {
    let combined = compile_loaded_with_unify(&CompileBatch {
        main_loaded: loaded,
        unify_loads: &[],
        source_map,
        module_root,
    })?;
    Ok(CompiledLoadedSet {
        hir: combined.hir,
        packages: combined.packages,
    })
}

struct CompileBatch<'batch> {
    main_loaded: &'batch LoadResult,
    unify_loads: &'batch [(LoadResult, PathBuf)],
    source_map: &'batch InMemorySourceMap,
    module_root: &'batch Path,
}

fn compile_loaded_with_unify(
    batch: &CompileBatch<'_>,
) -> std::result::Result<CompiledWithUnify, CompileFailure> {
    let CompileBatch {
        main_loaded,
        unify_loads,
        source_map,
        module_root,
    } = *batch;
    let mut parsed_files: FxHashMap<FileId, (File, AstArena)> = FxHashMap::default();
    let mut syntax_errors: Vec<String> = Vec::new();
    let mut syntax_diags: Vec<Diagnostic> = Vec::new();

    let all_loaded = std::iter::once((main_loaded, module_root)).chain(
        unify_loads
            .iter()
            .map(|(load, root)| (load, root.as_path())),
    );

    for (loaded, _) in all_loaded.clone() {
        for pkg in &loaded.packages {
            for loaded_file in &pkg.files {
                if parsed_files.contains_key(&loaded_file.file_id) {
                    continue;
                }
                let src = source_map
                    .get_file(loaded_file.file_id)
                    .map_or("", SourceFile::source);
                let mut parse_diags = VecDiagnosticSink::new();
                let parsed = rscue_parser::parse_file(loaded_file.file_id, src, &mut parse_diags);
                for diag in parse_diags.diagnostics() {
                    if diag.severity != Severity::Error {
                        continue;
                    }
                    let err_ctx = ErrorFormatContext {
                        source_map,
                        module_root,
                        eval_info: None,
                    };
                    let formatted = format_span(&err_ctx, diag.span).map_or_else(
                        || diag.message.clone(),
                        |pos| format!("{}: {pos}", diag.message),
                    );
                    syntax_errors.push(formatted);
                    if let Some(converted) =
                        to_safe_diagnostic(&err_ctx, diag.span, DiagnosticKind::Syntax)
                    {
                        syntax_diags.push(converted);
                    }
                }
                parsed_files.insert(loaded_file.file_id, parsed);
            }
        }
    }

    if !syntax_errors.is_empty() {
        return Err(CompileFailure {
            message: syntax_errors.join("\n"),
            diagnostics: syntax_diags,
        });
    }

    let stdlib = DefaultStdlibRegistry::new();
    let mut hir = HirArena::new();
    let mut compiler = CueCompiler::new();
    let mut compile_diags = VecDiagnosticSink::new();
    let mut packages: Vec<CompiledPackageEntry> = Vec::new();
    let mut unify_root_indices: Vec<usize> = Vec::new();
    let mut allow_cache: FxHashMap<PathBuf, bool> = FxHashMap::default();

    for (load_idx, (loaded, load_mod_root)) in all_loaded.enumerate() {
        let base_offset = packages.len();
        if load_idx > 0
            && let Some(&u_root) = loaded.roots.first()
        {
            unify_root_indices.push(base_offset + u_root);
        }

        for (local_idx, lpkg) in loaded.packages.iter().enumerate() {
            let global_idx = base_offset + local_idx;
            let pkg_id = PkgId::new(u32::try_from(global_idx).unwrap_or(u32::MAX));
            let mut pfs: Vec<ParsedFile<'_>> = Vec::with_capacity(lpkg.files.len());
            let mut file_ids: Vec<FileId> = Vec::with_capacity(lpkg.files.len());
            for lf in &lpkg.files {
                file_ids.push(lf.file_id);
                if let Some((ast_file, ast_arena)) = parsed_files.get(&lf.file_id) {
                    pfs.push(ParsedFile::new(ast_file, ast_arena));
                }
            }
            let hir_pkg = compiler.compile_package(&pfs, pkg_id, &mut hir, &mut compile_diags);

            let pkg_mod_root = lpkg.module_root.as_deref().unwrap_or(load_mod_root);
            let embed_fs =
                BoundedOsFileSystem::new(Some(pkg_mod_root.to_path_buf()), FxHashMap::default());
            if let Err(embed_err) =
                inject_embeds_in_package(&embed_fs, pkg_mod_root, source_map, &mut hir, hir_pkg)
            {
                return Err(CompileFailure {
                    message: embed_err.to_string(),
                    diagnostics: Vec::new(),
                });
            }

            let allow_embedding_siblings =
                determine_allow_embedding_siblings(lpkg.module_root.as_deref(), &mut allow_cache);

            let mut import_targets = FxHashMap::default();
            for (raw, canonical) in &lpkg.resolved_import_map {
                if let Some(&target_local) = loaded.by_key.get(canonical) {
                    import_targets.insert(
                        raw.clone(),
                        ResolvedImportEntry::Package(base_offset + target_local),
                    );
                } else if stdlib.has_package(canonical) {
                    import_targets
                        .insert(raw.clone(), ResolvedImportEntry::Stdlib(canonical.clone()));
                }
            }
            for stdlib_path in &lpkg.stdlib_imports {
                import_targets
                    .entry(stdlib_path.clone())
                    .or_insert_with(|| ResolvedImportEntry::Stdlib(stdlib_path.clone()));
            }

            packages.push(CompiledPackageEntry {
                canonical_key: lpkg.import_path.clone(),
                pkg_id,
                hir_pkg,
                allow_embedding_siblings,
                import_targets,
                file_ids,
            });
        }
    }

    let compiler_errors: Vec<String> = compile_diags
        .diagnostics()
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .map(|d| d.message.clone())
        .collect();
    if !compiler_errors.is_empty() {
        return Err(CompileFailure {
            message: compiler_errors.join("\n"),
            diagnostics: Vec::new(),
        });
    }

    Ok(CompiledWithUnify {
        hir,
        packages,
        unify_root_indices,
        parsed_files,
    })
}

/// Evaluate a single already-compiled package into an [`EvaluatedValue`].
pub fn evaluate_single_package_value(
    hir: &mut HirArena,
    packages: &[CompiledPackageEntry],
    root_idx: usize,
) -> EvaluatedValue {
    let stdlib = DefaultStdlibRegistry::new();
    let mut engine = CueEvalEngine::new(hir, &stdlib, Vec::new(), false, false);
    for entry in packages {
        engine.register_package(
            entry.canonical_key.clone(),
            entry.pkg_id,
            entry.hir_pkg,
            entry.allow_embedding_siblings,
            entry.import_targets.clone(),
        );
    }
    let root_vid = engine.eval_package(root_idx);
    let mut memo: FxHashMap<_, Arc<EvalNode>> = FxHashMap::default();
    let frozen = freeze_vertex(
        root_vid,
        &engine.state.arena,
        engine.state.hir.interner(),
        &mut memo,
    );
    EvaluatedValue::new(frozen, engine.state.diagnostics.clone())
}

fn determine_allow_embedding_siblings(
    module_root: Option<&Path>,
    cache: &mut FxHashMap<PathBuf, bool>,
) -> bool {
    let Some(root) = module_root else {
        return true;
    };
    if let Some(&cached) = cache.get(root) {
        return cached;
    }
    let mod_cue_path = root.join("cue.mod").join("module.cue");
    let allow = match fs::read_to_string(&mod_cue_path) {
        Ok(text) => match CueModFileParser.parse_mod_file(&mod_cue_path, &text) {
            Ok(mf) => mf
                .language
                .as_ref()
                .is_none_or(|lang| version_allows_embedding_siblings(&lang.version)),
            Err(_) => true,
        },
        Err(_) => true,
    };
    cache.insert(root.to_path_buf(), allow);
    allow
}

fn version_allows_embedding_siblings(ver: &str) -> bool {
    let trimmed = ver.trim().trim_start_matches('v');
    let mut parts = trimmed.split('.');
    let major: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let minor: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    major == 0 && minor < 18
}

fn to_safe_diagnostic(
    ctx: &ErrorFormatContext<'_>,
    span: Span,
    kind: DiagnosticKind,
) -> Option<Diagnostic> {
    let file = ctx.source_map.get_file(span.file)?;
    let line_col = file.line_col(span.start);
    let rel_file = module_relative(ctx.module_root, Path::new(file.path()))
        .unwrap_or_else(|| file.path().to_owned());
    Some(Diagnostic {
        kind,
        file: rel_file,
        line: usize::try_from(line_col.line).unwrap_or(1),
        column: usize::try_from(line_col.col).unwrap_or(1),
        import_path: None,
    })
}

fn syntax_diagnostics_for_file(module_root: &Path, path: &Path, source: &str) -> Vec<Diagnostic> {
    let mut sm = InMemorySourceMap::new();
    let fid = sm.add_file(path.to_string_lossy().into_owned(), source.to_owned());
    let mut diags = VecDiagnosticSink::new();
    let _ = rscue_parser::parse_file(fid, source, &mut diags);
    let err_ctx = ErrorFormatContext {
        source_map: &sm,
        module_root,
        eval_info: None,
    };
    let mut out = Vec::new();
    for diag in diags.diagnostics() {
        if diag.severity != Severity::Error {
            continue;
        }
        if let Some(safe) = to_safe_diagnostic(&err_ctx, diag.span, DiagnosticKind::Syntax) {
            out.push(safe);
        }
    }
    if out.is_empty() {
        let rel = module_relative(module_root, &lexical_normalize(path))
            .unwrap_or_else(|| path.to_string_lossy().replace('\\', "/"));
        out.push(Diagnostic {
            kind: DiagnosticKind::Syntax,
            file: rel,
            line: 1,
            column: 1,
            import_path: None,
        });
    }
    out
}

fn diagnostics_from_loader_error(
    module_root: &Path,
    target: &DiscoveredTarget,
    error: &LoaderError,
) -> Vec<Diagnostic> {
    match error {
        LoaderError::SyntaxError { path, .. } => {
            let source = fs::read_to_string(path).unwrap_or_default();
            syntax_diagnostics_for_file(module_root, path, &source)
        }
        LoaderError::PackageNotFound {
            target: import_target,
            ..
        }
        | LoaderError::InvalidImportPath {
            path: import_target,
            ..
        }
        | LoaderError::AmbiguousImport {
            import_path: import_target,
            ..
        } => find_import_diagnostics(module_root, target, import_target),
        LoaderError::ModuleNotFound { module, .. } => {
            find_import_diagnostics(module_root, target, module)
        }
        _ => Vec::new(),
    }
}

fn find_import_diagnostics(
    module_root: &Path,
    target: &DiscoveredTarget,
    missing_import: &str,
) -> Vec<Diagnostic> {
    let Ok(entries) = fs::read_dir(&target.directory) else {
        return vec![fallback_import_diagnostic(
            module_root,
            &target.directory,
            missing_import,
        )];
    };

    let mut out = Vec::new();
    for entry_result in entries {
        let Ok(entry) = entry_result else {
            continue;
        };
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            continue;
        }
        let name = entry.file_name();
        if !is_loadable_cue_filename(&name.to_string_lossy()) {
            continue;
        }
        let path = entry.path();
        let Ok(source) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(header) = FastHeaderScanner.scan_header(&path, &source) else {
            continue;
        };
        if let Some(want_pkg) = target.package_name.as_deref()
            && !want_pkg.is_empty()
            && header.package.as_deref() != Some(want_pkg)
        {
            continue;
        }

        let mut sm = InMemorySourceMap::new();
        let fid = sm.add_file(path.to_string_lossy().into_owned(), source);
        let Some(sf) = sm.get_file(fid) else {
            continue;
        };
        let rel = module_relative(module_root, &lexical_normalize(&path))
            .unwrap_or_else(|| path.to_string_lossy().replace('\\', "/"));

        for imp in &header.imports {
            let matches = imp.raw_path == missing_import
                || imp.parsed.canonical_string() == missing_import
                || imp.raw_path.starts_with(missing_import);
            if matches {
                let lc = sf.line_col(imp.byte_range.0);
                out.push(Diagnostic {
                    kind: DiagnosticKind::Import,
                    file: rel.clone(),
                    line: usize::try_from(lc.line).unwrap_or(1),
                    column: usize::try_from(lc.col).unwrap_or(1),
                    import_path: Some(imp.raw_path.clone()),
                });
            }
        }
    }

    if out.is_empty() {
        out.push(fallback_import_diagnostic(
            module_root,
            &target.directory,
            missing_import,
        ));
    }
    out
}

fn fallback_import_diagnostic(
    module_root: &Path,
    directory: &Path,
    missing_import: &str,
) -> Diagnostic {
    let rel = relative_slash_path(module_root, directory);
    Diagnostic {
        kind: DiagnosticKind::Import,
        file: rel,
        line: 1,
        column: 1,
        import_path: Some(missing_import.to_owned()),
    }
}
