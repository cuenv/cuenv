//! Module evaluation: the options a caller gives, the result it gets back,
//! and the entry points that run the evaluation on rscue.

use crate::Result;
use crate::error::CueEngineError as Error;
use rscue_core::CancelToken;

use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::path::Path;
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

/// Environment variable that sets the module evaluation timeout, in whole seconds.
///
/// The timeout exists to stop a hung evaluation. The default is deliberately
/// generous because a cold evaluation that also fetches registry modules can
/// take several seconds on small CI runners.
pub const EVAL_TIMEOUT_ENV_VAR: &str = "CUENV_EVAL_TIMEOUT";

/// Module evaluation timeout used when [`EVAL_TIMEOUT_ENV_VAR`] is unset or empty.
pub const DEFAULT_MODULE_EVAL_TIMEOUT: Duration = Duration::from_secs(60);

/// Options for module evaluation
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModuleEvalOptions {
    /// Extract source positions into separate `meta` map
    pub with_meta: bool,
    /// Extract reference paths for values that are CUE references (e.g., `dependsOn: [build]`)
    pub with_references: bool,
    /// true: cue eval ./... (recursive), false: cue eval . (current directory)
    pub recursive: bool,
    /// Filter to specific package name, None = all packages
    pub package_name: Option<String>,
    /// Directory to evaluate (for non-recursive), None = module root. With a
    /// package filter, this may also be a standalone directory without
    /// `cue.mod/module.cue`; imports that require a module then fail normally.
    /// Use this to evaluate a specific subdirectory without loading the entire module.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_dir: Option<String>,
    /// CUE paths that must exist and be fully concrete in every evaluated
    /// instance, written in CUE path syntax (`config`, `config.database`,
    /// `"quoted-label".items[0]`). Within them, undefined references, missing
    /// required fields and non-concrete values fail the instance instead of
    /// being exported as null; a path that does not exist fails the instance
    /// too. An empty or malformed path fails the whole evaluation as a
    /// configuration error. Paths not listed keep the lenient export.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub concrete_paths: Vec<String>,
    /// CUE paths that must be fully concrete in every evaluated instance
    /// that has them, with the same syntax and checks as `concrete_paths`.
    /// An instance without the path is fine. Use this for optional data
    /// whose incomplete value would otherwise export as null and be read as
    /// "not applicable".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub concrete_if_present_paths: Vec<String>,
    /// What happens to a loaded instance that cannot be evaluated (load,
    /// build, `concrete_paths` or export failure).
    #[serde(default)]
    pub instance_failures: InstanceFailures,
    /// Which packages are evaluated, and so how instances are keyed.
    #[serde(default)]
    pub package_scope: PackageScope,
    /// When not empty, export only these paths of each instance instead of
    /// the whole value. Paths use CUE path syntax with regular fields only
    /// (`name`, `config.database`, `"quoted-label".items`); list indices,
    /// definitions and hidden fields are a configuration error. The exported
    /// object keeps the nesting (`config.database` exports
    /// `{"config": {"database": …}}`), and a path an instance lacks is left
    /// out. Loading, building, `concrete_paths` and `instance_failures` are
    /// unchanged, so failures are still reported; only the export (and the
    /// memory it takes) shrinks. Use this for module-wide checks that read a
    /// few fields of every instance.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub export_paths: Vec<String>,
    /// Paths (same syntax as `export_paths`) whose existence is reported per
    /// instance in [`ModuleResult::present`], without exporting their values.
    /// A path exists when the instance has a regular field there; a field
    /// that is only declared optional (`field?:`) does not exist.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub presence_paths: Vec<String>,
    /// Whether a recursive evaluation reports the directories it does not
    /// load.
    #[serde(default)]
    pub skipped_directories: SkippedDirectories,
    /// Directories, relative to the module root with `/` separators, that a
    /// recursive evaluation does not load, together with everything below
    /// them. They are reported with [`SkippedReason::Excluded`]. The
    /// evaluated directory itself is always loaded.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_directories: Vec<String>,
    /// The top-level field that holds the task graph. Sequence items inside
    /// it get their hidden `_name` field injected before export so that
    /// output references resolve, and a projection (`export_paths`) that
    /// exports nothing below this field skips the injection.
    ///
    /// `None` keeps the behaviour of callers that predate this option: the
    /// field is `tasks`. That default is a compatibility shim, not a
    /// recommendation: callers should name the field themselves (the cuenv
    /// command line does). `Some("")` turns the injection off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_field: Option<String>,
    /// Other directories whose instance of the same named package is
    /// unified into each evaluated instance before `concrete_paths`
    /// validation and export, in order. This is CUE unification, so a
    /// conflicting concrete value fails the instance while a default
    /// (`*"a" | string`) yields to a concrete value from either side. A
    /// source without the package contributes nothing. Only a
    /// non-recursive evaluation of one named package accepts sources, and
    /// the target directory must itself hold the package.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unify: Vec<UnifySource>,
    /// Whether [`ModuleResult::instance_text`] keeps the exported JSON of
    /// each instance as CUE wrote it.
    #[serde(skip)]
    pub instance_text: InstanceText,
}

/// Whether a module evaluation keeps the JSON text of each instance.
///
/// [`ModuleResult::instances`] are parsed with `serde_json`'s default number
/// representation, which rounds a decimal that does not fit an `f64`. A
/// caller that must see every number exactly as CUE exported it keeps the
/// text too, at the cost of holding the export twice.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum InstanceText {
    /// Parse the instances only.
    #[default]
    Parsed,
    /// Also keep the exported JSON text of each instance.
    Kept,
}

/// A directory whose package instance [`ModuleEvalOptions::unify`] merges
/// into the evaluated instance.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnifySource {
    /// Directory holding the package files.
    pub dir: String,
    /// Root that resolves the directory's imports. `None` treats the
    /// directory as its own root, so a standalone directory evaluates and
    /// module imports fail through the normal CUE error path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub module_root: Option<String>,
}

/// Whether a recursive evaluation reports the directories it leaves out.
///
/// A recursive evaluation follows the rules of CUE's `./...` pattern: below
/// the evaluated directory, directories whose name starts with `.` or `_`,
/// directories named `testdata`, and directories holding their own
/// `cue.mod` (nested modules) are not loaded, and neither are directories
/// that cannot be read. The evaluated directory itself is always loaded,
/// whatever its name.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SkippedDirectories {
    /// Leave them out silently.
    #[default]
    Ignore,
    /// Leave them out and list each one that holds a `.cue` file (at any
    /// depth) in [`ModuleResult::skipped_directories`], so a caller that
    /// must see every instance can refuse to proceed. Only the topmost
    /// left-out directory of a tree is listed. Reporting walks into the
    /// left-out trees, which costs a directory walk of each.
    Report,
}

/// A directory a recursive evaluation did not load.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SkippedDirectory {
    /// Directory relative to the module root, with `/` separators.
    pub path: String,
    /// Why it was not loaded.
    pub reason: SkippedReason,
}

/// Why a recursive evaluation did not load a directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub enum SkippedReason {
    /// Its name starts with `.`.
    Dot,
    /// Its name starts with `_`.
    Underscore,
    /// It is named `testdata`.
    Testdata,
    /// It holds its own `cue.mod`: another CUE module.
    NestedModule,
    /// It could not be read.
    Unreadable,
    /// The caller excluded it with [`ModuleEvalOptions::exclude_directories`].
    Excluded,
}

/// Which CUE packages an evaluation covers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PackageScope {
    /// Evaluate the package named by `package_name` (or the legacy
    /// parameter), or the single package of each directory when no name is
    /// given. Instances are keyed by their directory relative to the module
    /// root (`"."`, `"services/api"`).
    #[default]
    Named,
    /// Evaluate every package in every loaded directory, including
    /// directories holding several packages. Instances, `projects` and `meta`
    /// entries are keyed as `"<directory>:<package>"` (`".:app"`,
    /// `"services/api:worker"`); files without a package clause appear under
    /// CUE's anonymous package as `"<directory>:_"`. CUE package names are
    /// identifiers, so a key splits unambiguously at its last `:`. `meta`
    /// keys are `"<instance key>/<field path>"`. These keys are not
    /// directory paths: do not hand them to consumers that expect the
    /// directory keys of [`PackageScope::Named`] (such as
    /// `cuenv_core::ModuleEvaluation::from_raw`). No package name may be
    /// given: both `package_name` and the legacy parameter must be empty, or
    /// evaluation fails with a configuration error.
    All,
}

/// Policy for loaded instances that cannot be evaluated.
///
/// Instances excluded by the package filter are never failures.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum InstanceFailures {
    /// Leave failed instances out of the result as long as another instance
    /// succeeds; evaluation fails only when no instance succeeds.
    #[default]
    Skip,
    /// Fail the whole evaluation when any instance fails, with an error
    /// listing every failed instance as `<key>: <errors>`, where each CUE
    /// error carries its field path and file positions relative to the
    /// module root. The key is the instance key (see [`PackageScope`]); a
    /// failure the loader reports before it knows the package is keyed by
    /// its directory alone, or by the load pattern (`./...`) when it has no
    /// directory, so under [`PackageScope::All`] a bare directory in the
    /// message is not a package key. Use this where a partial result would
    /// be unsafe, for example a check that must see every instance.
    Fail,
}

/// Source location metadata for a single field
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FieldMeta {
    /// Directory containing the file (relative to module root)
    #[serde(default)]
    pub directory: String,
    /// Filename where the field is defined
    #[serde(default)]
    pub filename: String,
    /// Line number in the file
    #[serde(default)]
    pub line: usize,
    /// Directory containing the original value definition (relative to module root)
    #[serde(default, rename = "definitionDirectory")]
    pub definition_directory: String,
    /// Filename where the original value is defined
    #[serde(default, rename = "definitionFilename")]
    pub definition_filename: String,
    /// Line number where the original value is defined
    #[serde(default, rename = "definitionLine")]
    pub definition_line: usize,
    /// If this value is a CUE reference, the path it refers to (e.g., "tasks.build")
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
}

/// Result of evaluating an entire CUE module
#[derive(Debug, Default, Deserialize)]
pub struct ModuleResult {
    /// Map of relative path to evaluated JSON value
    pub instances: std::collections::HashMap<String, serde_json::Value>,
    /// Paths of instances that declare a `name` field. The engine detects
    /// the field only; it does not unify instances with `schema.#Project`.
    #[serde(default)]
    pub projects: Vec<String>,
    /// Map of "path/field" to source location (only populated when `with_meta`: true)
    #[serde(default)]
    pub meta: std::collections::HashMap<String, FieldMeta>,
    /// For each exported instance key, the entries of
    /// [`ModuleEvalOptions::presence_paths`] that exist in it, as written in
    /// the options. Empty when no presence paths were requested.
    #[serde(default)]
    pub present: std::collections::HashMap<String, Vec<String>>,
    /// Directories a recursive evaluation did not load although they hold
    /// CUE files, sorted by path. Only filled with
    /// [`SkippedDirectories::Report`].
    #[serde(default, rename = "skippedDirectories")]
    pub skipped_directories: Vec<SkippedDirectory>,
    /// The exported JSON of each instance exactly as CUE wrote it, keyed
    /// like [`Self::instances`]. Filled only for [`InstanceText::Kept`].
    #[serde(skip)]
    pub instance_text: std::collections::HashMap<String, String>,
}

/// CUE module dependency metadata extracted from `cue.mod/module.cue`.
#[derive(Debug, Deserialize)]
pub struct ModuleDependencyVersion {
    /// The dependency version, if present.
    pub version: Option<String>,
}

/// The module path a CUE module declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleDeclaration {
    /// As written, with its major version suffix when it has one
    /// (`github.com/acme/app@v1`).
    pub path: String,
    /// Without the major version suffix (`github.com/acme/app`).
    pub base: String,
}

/// The files a CUE instance is built from.
#[derive(Debug, Deserialize)]
pub struct InstanceSources {
    /// Paths relative to the module root, sorted, with `/` separators: the
    /// instance's own files (including same-package files of ancestor
    /// directories) and the files of every package it imports, transitively,
    /// that lives inside the module.
    pub files: Vec<String>,
    /// What the `@embed` attributes of those files read, relative to the
    /// module root and sorted: a path for `file=`, a glob for `glob=`. They
    /// are read from the source, so a file a glob would match is covered
    /// whether or not it exists.
    #[serde(default)]
    pub embeds: Vec<String>,
    /// The path of the module the instance belongs to.
    #[serde(default)]
    pub module: String,
    /// One record per package the instance imports, transitively, sorted by
    /// import path. Listed only when [`SourcesRequest::fields`] asks for
    /// fields.
    #[serde(default)]
    pub imports: Vec<ImportedInstance>,
}

/// What [`instance_sources_with`] is asked for.
#[derive(Debug, Clone, Copy)]
pub struct SourcesRequest<'request> {
    /// The CUE package of the instance.
    pub package_name: &'request str,
    /// CUE paths whose concrete values are read from every imported package,
    /// and from the instance of the same package in each directory above
    /// it. Empty to list no imports.
    pub fields: &'request [String],
}

/// One package an instance imports.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ImportedInstance {
    /// The import path, as written by the package that imports it.
    pub import_path: String,
    /// The import path of the package that imports it first; empty when the
    /// instance itself does.
    #[serde(default)]
    pub imported_by: String,
    /// The package's directory: relative to the module root when it lies
    /// inside it, absolute otherwise.
    pub directory: String,
    /// The package name.
    pub package: String,
    /// The path of the module the package belongs to.
    #[serde(default)]
    pub module: String,
    /// The concrete values of the requested fields, by field path. A field
    /// that is absent, incomplete or in error is left out; defaults are
    /// resolved.
    #[serde(default)]
    pub fields: std::collections::BTreeMap<String, serde_json::Value>,
    /// The same fields read from the instance of the same package in each
    /// directory above the package that holds files of it, nearest first.
    #[serde(default)]
    pub ancestors: Vec<AncestorInstance>,
}

/// The instance of an imported package's own package in a directory above
/// it.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct AncestorInstance {
    /// The directory, relative to the module root (`.` for the root).
    pub directory: String,
    /// The concrete values of the requested fields.
    #[serde(default)]
    pub fields: std::collections::BTreeMap<String, serde_json::Value>,
}

/// Evaluates CUE instances in a module and returns results with optional source metadata
///
/// This function evaluates CUE files in a module using native CUE loading patterns:
/// - `recursive: true` → equivalent to `cue eval ./...`
/// - `recursive: false` → equivalent to `cue eval .`
///
/// # Arguments
/// * `module_root` - Path to the CUE module root (directory containing
///   `cue.mod/`), or the exact standalone directory when a package-filtered
///   `target_dir` evaluation is requested
/// * `package_name` - Name of the CUE package to evaluate (legacy parameter, prefer using `options.package_name`)
/// * `options` - Evaluation options:
///   - `with_meta`: Extract source positions into separate `meta` map
///   - `with_references`: Extract CUE reference paths (e.g., for `dependsOn: [build]`, records that `dependsOn[0]` refers to `tasks.build`)
///   - `recursive`: Evaluate entire module tree (./...) or just current directory (.)
///   - `package_name`: Filter to specific package (takes precedence over legacy parameter)
///   - `concrete_paths`: CUE paths that must exist and be fully concrete
///   - `concrete_if_present_paths`: CUE paths that must be fully concrete
///     when an instance has them
///   - `instance_failures`: Skip failed instances (default) or fail the evaluation
///   - `package_scope`: The named package (default) or every package, keyed
///     as `"<directory>:<package>"`
///   - `export_paths`: Export only these fields of each instance
///   - `presence_paths`: Report which of these fields exist in each instance
///   - `skipped_directories`: Report the directories a recursive evaluation
///     did not load
///
/// A recursive evaluation loads the evaluated directory whatever its name,
/// and below it follows CUE's `./...` rules (see [`SkippedDirectories`]).
/// Each instance is built in its own CUE context and exported before the
/// next is built, so memory does not grow with the whole module.
///
/// # Returns
/// A `ModuleResult` containing:
/// - `instances`: Map of relative paths to their evaluated JSON values
/// - `meta`: Map of "path/field" to source locations and reference paths (when `with_meta` or `with_references` is true)
///
/// # Errors
/// Returns an error if:
/// - The module root path is invalid
/// - The CUE module cannot be loaded
/// - All CUE instances fail evaluation
/// - Any instance fails evaluation with [`InstanceFailures::Fail`]; the
///   message lists every failed instance by its path relative to the module
///   root
/// - A `concrete_paths` entry is empty or not a valid CUE path, or
///   [`PackageScope::All`] is combined with a package name
///   ([`crate::CueEngineError::Configuration`])
///
/// A package-filtered evaluation returns an empty `instances` map when the
/// exact target directory has no matching package. Syntax and build errors
/// remain errors even when the requested package is absent.
#[tracing::instrument(
    name = "evaluate_module",
    fields(
        module_root = %module_root.display(),
        package_name = package_name,
    ),
    level = "info",
    skip(options)
)]
pub fn evaluate_module(
    module_root: &Path,
    package_name: &str,
    options: Option<&ModuleEvalOptions>,
) -> Result<ModuleResult> {
    tracing::info!("Starting module-wide CUE evaluation");
    let start_time = Instant::now();
    let timeout = evaluation_timeout()?;

    let (sender, receiver) = std::sync::mpsc::sync_channel::<Result<ModuleResult>>(1);
    let cancel = CancelToken::new();
    let worker_cancel = cancel.clone();
    let worker_root = module_root.to_path_buf();
    let worker_package = package_name.to_owned();
    let worker_options = options.cloned();
    let span = tracing::Span::current();
    std::thread::spawn(move || {
        let _entered = span.enter();
        let result = crate::native::evaluate_requested(crate::native::ModuleRequest {
            module_root: &worker_root,
            package_name: &worker_package,
            options: worker_options.as_ref(),
            cancel: worker_cancel,
        });
        let _ = sender.send(result);
    });

    let module_result = match receiver.recv_timeout(timeout) {
        Ok(inner) => inner?,
        Err(RecvTimeoutError::Timeout) => {
            // Stop the worker: it polls the token and unwinds, so the timed-out
            // evaluation does not keep burning CPU and memory behind the error.
            cancel.cancel();
            tracing::error!(
                timeout_secs = timeout.as_secs(),
                module_root = %module_root.display(),
                package_name,
                "CUE evaluation timed out"
            );
            return Err(Error::timeout(format!(
                "CUE evaluation timed out after {}s for module {}; set {EVAL_TIMEOUT_ENV_VAR} to a larger number of seconds to allow more time",
                timeout.as_secs(),
                module_root.display()
            )));
        }
        Err(RecvTimeoutError::Disconnected) => {
            return Err(Error::timeout(
                "CUE evaluation worker thread disconnected unexpectedly".to_owned(),
            ));
        }
    };
    tracing::info!(
        total_duration_ms = start_time.elapsed().as_millis(),
        instance_count = module_result.instances.len(),
        "Module evaluation completed successfully"
    );
    Ok(module_result)
}

/// Read the validated evaluation budget from [`EVAL_TIMEOUT_ENV_VAR`].
///
/// Unset, empty or whitespace-only values select [`DEFAULT_MODULE_EVAL_TIMEOUT`].
/// This only returns the configured budget. [`evaluate_module`] enforces it by
/// cancelling the evaluation, which stops at its next vertex or expression;
/// loading files and fetching registry modules are not interrupted, and neither
/// is a single stdlib call.
///
/// # Errors
/// Returns a configuration error unless a nonempty value is a positive whole
/// number of seconds.
pub fn evaluation_timeout() -> Result<Duration> {
    parse_module_eval_timeout(std::env::var_os(EVAL_TIMEOUT_ENV_VAR).as_deref())
}

/// Parses a module evaluation timeout value.
///
/// An unset, empty, or whitespace-only value selects
/// [`DEFAULT_MODULE_EVAL_TIMEOUT`]. Any other value must be a positive whole
/// number of seconds.
fn parse_module_eval_timeout(value: Option<&OsStr>) -> Result<Duration> {
    let Some(value) = value else {
        return Ok(DEFAULT_MODULE_EVAL_TIMEOUT);
    };
    let invalid = || {
        Error::configuration(format!(
            "Invalid {EVAL_TIMEOUT_ENV_VAR} value \"{}\": expected a positive whole number of seconds, such as {EVAL_TIMEOUT_ENV_VAR}=120",
            value.display()
        ))
    };
    let text = value.to_str().ok_or_else(invalid)?.trim();
    if text.is_empty() {
        return Ok(DEFAULT_MODULE_EVAL_TIMEOUT);
    }
    match text.parse::<u64>() {
        Ok(0) | Err(_) => Err(invalid()),
        Ok(seconds) => Ok(Duration::from_secs(seconds)),
    }
}

/// Rejects a path an evaluation cannot name: one with an interior NUL or
/// that is not UTF-8.
fn require_text_path(path: &Path, what: &str) -> Result<()> {
    match path.to_str() {
        Some(text) if !text.contains('\0') => Ok(()),
        _ => Err(Error::configuration(format!(
            "Invalid {what} path {}: it contains a NUL byte or is not UTF-8",
            path.display()
        ))),
    }
}

/// Evaluate one CUE file using its original module and imports, without
/// unifying other files in the same directory or ancestor directories.
///
/// # Errors
///
/// Returns an error if the file cannot be loaded, evaluated, or exported.
pub fn evaluate_cue_file(file_path: &Path) -> Result<serde_json::Value> {
    require_text_path(file_path, "file")?;
    crate::native::evaluate_cue_file(file_path)
}

/// Read the module path `cue.mod/module.cue` declares.
///
/// The module file parser reads it, not a line search, so formatting and
/// unrelated fields (a `custom` entry with a `module` field of its own, say)
/// cannot change it.
///
/// # Errors
///
/// Returns an error if the module file cannot be read, cannot be parsed or
/// declares no module path.
pub fn module_declaration(module_root: &Path) -> Result<ModuleDeclaration> {
    crate::native::module_declaration(module_root)
}

/// Read dependency version metadata from `cue.mod/module.cue`.
///
/// # Errors
///
/// Returns an error if the module file cannot be read or parsed.
pub fn module_dependency_version(
    module_root: &Path,
    dependency_path: &str,
) -> Result<ModuleDependencyVersion> {
    crate::native::module_dependency_version(module_root, dependency_path)
}

/// List the files the CUE instance in `directory` is built from. The
/// instance is loaded but neither built nor evaluated.
///
/// # Errors
///
/// Returns an error if the instance cannot be loaded.
pub fn instance_sources(
    module_root: &Path,
    directory: &Path,
    package_name: &str,
) -> Result<InstanceSources> {
    instance_sources_with(
        module_root,
        directory,
        SourcesRequest {
            package_name,
            fields: &[],
        },
    )
}

/// List the files the CUE instance in `directory` is built from, and
/// describe the packages it imports when `request` asks for fields.
///
/// Each imported package is described by its import path, directory,
/// package, module and the concrete values of the requested fields, read on
/// the package and on the instances of its package in the directories above
/// it. The instance itself is never built or evaluated. Each imported package is
/// built on its own to look the fields up, so one whose root is in error
/// still yields the fields that are not.
///
/// # Errors
///
/// Returns an error if a field path is not a CUE path or the instance cannot
/// be loaded.
pub fn instance_sources_with(
    module_root: &Path,
    directory: &Path,
    request: SourcesRequest<'_>,
) -> Result<InstanceSources> {
    crate::native::instance_sources_with(module_root, directory, request)
}

/// Convenience wrapper around `evaluate_module` for single-directory evaluation.
///
/// The nearest ancestor containing `cue.mod/module.cue` supplies the module
/// root for imports. If there is no module, the requested directory is
/// evaluated as a standalone package. Only that directory is evaluated.
///
/// # Arguments
/// * `dir_path` - Directory containing the CUE files
/// * `package_name` - Name of the CUE package to evaluate
///
/// # Returns
/// JSON string containing the evaluated CUE configuration
///
/// # Errors
///
/// Returns an error if:
/// - The requested directory or its module root cannot be accessed
/// - The CUE module evaluation fails (see [`evaluate_module`])
/// - No CUE instance is found in the specified directory
#[tracing::instrument(
    name = "evaluate_cue_package",
    fields(
        dir_path = %dir_path.display(),
        package_name = package_name,
    ),
    level = "info"
)]
pub fn evaluate_cue_package(dir_path: &Path, package_name: &str) -> Result<String> {
    // Reject interior NULs and non-UTF-8 paths before touching the file system.
    require_text_path(dir_path, "directory")?;
    let directory = std::fs::canonicalize(dir_path).map_err(|error| {
        Error::configuration(format!(
            "Cannot resolve CUE package directory {}: {error}",
            dir_path.display()
        ))
    })?;
    if !directory.is_dir() {
        return Err(Error::configuration(format!(
            "CUE package path is not a directory: {}",
            directory.display()
        )));
    }

    let mut module_root = directory.as_path();
    for ancestor in directory.ancestors() {
        let module_file = ancestor.join("cue.mod/module.cue");
        match std::fs::metadata(&module_file) {
            Ok(metadata) if metadata.is_file() => {
                module_root = ancestor;
                break;
            }
            Ok(_) => {
                return Err(Error::configuration(format!(
                    "CUE module file is not a regular file: {}",
                    module_file.display()
                )));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(Error::configuration(format!(
                    "Cannot inspect CUE module file {}: {error}",
                    module_file.display()
                )));
            }
        }
    }
    let directory_string = directory.to_str().ok_or_else(|| {
        Error::configuration("Invalid resolved CUE package directory path: not UTF-8")
    })?;
    let relative = directory.strip_prefix(module_root).map_err(|error| {
        Error::configuration(format!(
            "Cannot locate CUE package within its module: {error}"
        ))
    })?;
    let instance_key = if relative.as_os_str().is_empty() {
        "."
    } else {
        relative.to_str().ok_or_else(|| {
            Error::configuration("Invalid relative CUE package directory path: not UTF-8")
        })?
    };
    let options = ModuleEvalOptions {
        with_meta: false,
        with_references: false,
        recursive: false,
        package_name: None,
        target_dir: Some(directory_string.to_string()),
        concrete_paths: Vec::new(),
        concrete_if_present_paths: Vec::new(),
        instance_failures: InstanceFailures::Fail,
        package_scope: PackageScope::Named,
        export_paths: Vec::new(),
        presence_paths: Vec::new(),
        skipped_directories: SkippedDirectories::Ignore,
        exclude_directories: Vec::new(),
        task_field: None,
        unify: Vec::new(),
        instance_text: InstanceText::Parsed,
    };

    let result = evaluate_module(module_root, package_name, Some(&options))?;

    let instance = result.instances.get(instance_key).ok_or_else(|| {
        Error::configuration(format!(
            "No CUE instance found in directory: {}",
            dir_path.display()
        ))
    })?;

    Ok(instance.to_string())
}

/// Evaluates a CUE package and returns the result as a typed struct
///
/// This is a convenience wrapper around `evaluate_cue_package` that deserializes
/// the JSON result into a strongly-typed Rust struct.
///
/// # Type Parameters
/// * `T` - The type to deserialize into. Must implement `serde::de::DeserializeOwned`
///
/// # Errors
///
/// Returns an error if:
/// - The CUE evaluation fails (see `evaluate_cue_package` for details)
/// - The JSON cannot be deserialized into the target type
///
/// # Arguments
/// * `dir_path` - Directory containing the CUE files
/// * `package_name` - Name of the CUE package to evaluate
///
/// # Returns
/// The evaluated CUE configuration as the specified type `T`
///
/// # Example
/// ```
/// use serde::Deserialize;
///
/// #[derive(Deserialize)]
/// struct MyConfig {
///     name: String,
/// }
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let directory = tempfile::tempdir()?;
/// std::fs::create_dir(directory.path().join("cue.mod"))?;
/// std::fs::write(directory.path().join("cue.mod/module.cue"), "module: \"example.com/example\"\nlanguage: version: \"v0.9.0\"\n")?;
/// std::fs::write(directory.path().join("env.cue"), "package mypackage\nname: \"example\"\n")?;
/// let config: MyConfig = cuengine::evaluate_cue_package_typed(directory.path(), "mypackage")?;
/// assert_eq!(config.name, "example");
/// # Ok(())
/// # }
/// ```
#[tracing::instrument(
    name = "evaluate_cue_package_typed",
    fields(
        dir_path = %dir_path.display(),
        package_name = package_name,
        target_type = std::any::type_name::<T>(),
    ),
    level = "info"
)]
pub fn evaluate_cue_package_typed<T>(dir_path: &Path, package_name: &str) -> Result<T>
where
    T: serde::de::DeserializeOwned,
{
    tracing::debug!("Evaluating CUE package with typed deserialization");

    // Get the JSON string from the basic evaluation
    let json_str = evaluate_cue_package(dir_path, package_name)?;

    // Deserialize into the target type
    serde_json::from_str(&json_str).map_err(|e| {
        tracing::error!(
            target_type = std::any::type_name::<T>(),
            "Failed to deserialize CUE output"
        );
        Error::configuration(format!(
            "Failed to parse CUE output as {}: {}",
            std::any::type_name::<T>(),
            e
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    /// A module whose evaluation would take far longer than any test waits and
    /// far more memory than the test machine has, unless it is stopped.
    fn heavy_module() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("temporary directory");
        std::fs::create_dir_all(dir.path().join("cue.mod")).expect("cue.mod");
        std::fs::write(
            dir.path().join("cue.mod/module.cue"),
            "module: \"test.example/heavy@v0\"\nlanguage: version: \"v0.18.0\"\n",
        )
        .expect("module.cue");
        std::fs::write(
            dir.path().join("heavy.cue"),
            "package heavy\n\nimport \"list\"\n\nxs: list.Range(0, 3000, 1)\npairs: [for x in xs for y in xs {x + y}]\n",
        )
        .expect("heavy.cue");
        dir
    }

    #[test]
    fn a_cancelled_evaluation_stops_with_an_error() {
        let dir = heavy_module();
        let cancel = CancelToken::new();
        let canceller = {
            let cancel = cancel.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(100));
                cancel.cancel();
                Instant::now()
            })
        };
        let result = crate::native::evaluate_requested(crate::native::ModuleRequest {
            module_root: dir.path(),
            package_name: "heavy",
            options: None,
            cancel,
        });
        let returned = Instant::now();
        let cancelled_at = canceller.join().expect("canceller thread");

        let error = result.expect_err("a cancelled evaluation has no result");
        assert!(matches!(error, Error::Timeout { .. }), "{error}");
        assert!(
            returned.saturating_duration_since(cancelled_at) < Duration::from_secs(5),
            "the evaluation kept running after it was cancelled"
        );
    }

    #[test]
    fn an_uncancelled_token_does_not_change_the_result() {
        let dir = heavy_module();
        std::fs::write(dir.path().join("heavy.cue"), "package heavy\n\na: 1\n").expect("heavy.cue");
        let result = crate::native::evaluate_requested(crate::native::ModuleRequest {
            module_root: dir.path(),
            package_name: "heavy",
            options: None,
            cancel: CancelToken::new(),
        })
        .expect("evaluates");
        assert_eq!(result.instances.len(), 1);
    }

    #[test]
    fn an_unset_timeout_is_the_default() {
        assert_eq!(
            parse_module_eval_timeout(None).ok(),
            Some(DEFAULT_MODULE_EVAL_TIMEOUT)
        );
    }

    #[test]
    fn a_blank_timeout_is_the_default() {
        let blank = OsString::from("  ");
        assert_eq!(
            parse_module_eval_timeout(Some(&blank)).ok(),
            Some(DEFAULT_MODULE_EVAL_TIMEOUT)
        );
    }

    #[test]
    fn a_timeout_is_a_positive_number_of_seconds() {
        let seconds = OsString::from(" 120 ");
        assert_eq!(
            parse_module_eval_timeout(Some(&seconds)).ok(),
            Some(Duration::from_secs(120))
        );
        for invalid in ["0", "-1", "1.5", "soon"] {
            let value = OsString::from(invalid);
            assert!(
                parse_module_eval_timeout(Some(&value)).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn a_path_with_a_nul_byte_is_refused() {
        assert!(require_text_path(Path::new("a\0b"), "file").is_err());
        assert!(require_text_path(Path::new("a/b"), "file").is_ok());
    }
}
