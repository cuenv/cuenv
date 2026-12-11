//! Public configuration, option, and result types for CUE evaluation.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

/// Environment variable that sets the module evaluation timeout, in whole seconds.
///
/// The timeout exists to stop a hung evaluation. The default is deliberately
/// generous because a cold evaluation that also fetches registry modules can
/// take several seconds on small CI runners.
pub const EVAL_TIMEOUT_ENV_VAR: &str = "CUENV_EVAL_TIMEOUT";

/// Module evaluation timeout used when [`EVAL_TIMEOUT_ENV_VAR`] is unset or empty.
pub const DEFAULT_MODULE_EVAL_TIMEOUT: Duration = Duration::from_secs(60);

/// Default top-level field holding the task graph when [`ModuleEvalOptions::task_field`] is `None`.
pub const DEFAULT_TASK_FIELD: &str = "tasks";

/// Options for module evaluation.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModuleEvalOptions {
    /// Extract source positions into separate `meta` map.
    pub with_meta: bool,
    /// Extract reference paths for values that are CUE references (e.g., `dependsOn: [build]`).
    pub with_references: bool,
    /// `true`: evaluate recursively (`./...`), `false`: evaluate only the target directory (`.`).
    pub recursive: bool,
    /// Filter to specific package name, `None` = all packages.
    pub package_name: Option<String>,
    /// Directory to evaluate (for non-recursive), `None` = module root. With a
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
    /// definitions and hidden fields are a configuration error.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub export_paths: Vec<String>,
    /// Paths (same syntax as `export_paths`) whose existence is reported per
    /// instance in [`ModuleResult::present`], without exporting their values.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub presence_paths: Vec<String>,
    /// Whether a recursive evaluation reports the directories it does not load.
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
    /// field is `tasks`. `Some("")` turns the injection off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_field: Option<String>,
    /// Other directories whose instance of the same named package is
    /// unified into each evaluated instance before `concrete_paths`
    /// validation and export, in order.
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
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SkippedDirectories {
    /// Leave them out silently.
    #[default]
    Ignore,
    /// Leave them out and list each one that holds a `.cue` file (at any
    /// depth) in [`ModuleResult::skipped_directories`].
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

impl SkippedReason {
    /// Canonical camelCase string matching the JSON representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dot => "dot",
            Self::Underscore => "underscore",
            Self::Testdata => "testdata",
            Self::NestedModule => "nestedModule",
            Self::Unreadable => "unreadable",
            Self::Excluded => "excluded",
        }
    }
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
    /// entries are keyed as `"<directory>:<package>"`.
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
    /// listing every failed instance as `<key>: <errors>`.
    Fail,
}

/// Source location metadata for a single field.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FieldMeta {
    /// Directory containing the file (relative to module root).
    #[serde(default)]
    pub directory: String,
    /// Filename where the field is defined.
    #[serde(default)]
    pub filename: String,
    /// Line number in the file.
    #[serde(default)]
    pub line: usize,
    /// Directory containing the original value definition (relative to module root).
    #[serde(default, rename = "definitionDirectory")]
    pub definition_directory: String,
    /// Filename where the original value is defined.
    #[serde(default, rename = "definitionFilename")]
    pub definition_filename: String,
    /// Line number where the original value is defined.
    #[serde(default, rename = "definitionLine")]
    pub definition_line: usize,
    /// If this value is a CUE reference, the path it refers to (e.g., `"tasks.build"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
}

/// Result of evaluating an entire CUE module.
#[derive(Debug, Default, Deserialize)]
pub struct ModuleResult {
    /// Map of relative path to evaluated JSON value.
    pub instances: HashMap<String, serde_json::Value>,
    /// Paths of instances that declare a `name` field.
    #[serde(default)]
    pub projects: Vec<String>,
    /// Map of `"path/field"` to source location (only populated when `with_meta` or `with_references` is true).
    #[serde(default)]
    pub meta: HashMap<String, FieldMeta>,
    /// For each exported instance key, the entries of
    /// [`ModuleEvalOptions::presence_paths`] that exist in it, as written in
    /// the options. Empty when no presence paths were requested.
    #[serde(default)]
    pub present: HashMap<String, Vec<String>>,
    /// Directories a recursive evaluation did not load although they hold
    /// CUE files, sorted by path. Only filled with [`SkippedDirectories::Report`].
    #[serde(default, rename = "skippedDirectories")]
    pub skipped_directories: Vec<SkippedDirectory>,
    /// The exported JSON of each instance exactly as CUE wrote it, keyed
    /// like [`Self::instances`]. Filled only for [`InstanceText::Kept`].
    #[serde(skip)]
    pub instance_text: HashMap<String, String>,
}

/// CUE module dependency metadata extracted from `cue.mod/module.cue`.
#[derive(Debug, Deserialize)]
pub struct ModuleDependencyVersion {
    /// The dependency version, if present.
    pub version: Option<String>,
}

/// The files a CUE instance is built from.
#[derive(Debug, Deserialize)]
pub struct InstanceSources {
    /// Paths relative to the module root, sorted, with `/` separators.
    pub files: Vec<String>,
    /// What the `@embed` attributes of those files read, relative to the
    /// module root and sorted: a path for `file=`, a glob for `glob=`.
    #[serde(default)]
    pub embeds: Vec<String>,
    /// The path of the module the instance belongs to.
    #[serde(default)]
    pub module: String,
    /// One record per package the instance imports, transitively, sorted by
    /// import path. Listed only when [`SourcesRequest::fields`] asks for fields.
    #[serde(default)]
    pub imports: Vec<ImportedInstance>,
}

/// What [`super::instance_sources_with`] is asked for.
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
    /// The concrete values of the requested fields, by field path.
    #[serde(default)]
    pub fields: BTreeMap<String, serde_json::Value>,
    /// The same fields read from the instance of the same package in each
    /// directory above the package that holds files of it, nearest first.
    #[serde(default)]
    pub ancestors: Vec<AncestorInstance>,
}

/// The instance of an imported package's own package in a directory above it.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct AncestorInstance {
    /// The directory, relative to the module root (`.` for the root).
    pub directory: String,
    /// The concrete values of the requested fields.
    #[serde(default)]
    pub fields: BTreeMap<String, serde_json::Value>,
}
