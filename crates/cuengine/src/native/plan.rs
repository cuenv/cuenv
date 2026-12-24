//! Validation of a module evaluation request.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::error::{CueEngineError, Result};
use crate::module::{
    InstanceFailures, InstanceText, ModuleEvalOptions, PackageScope, SkippedDirectories,
    UnifySource,
};

use super::directories::{Reporting, excluded_directories};
use super::paths::{CuePath, PathError, parse_field_path, parse_path};

/// The top-level field that holds the task graph when the caller names none.
pub const DEFAULT_TASK_FIELD: &str = "tasks";

/// The extra information extracted from each instance.
#[derive(Debug, Clone, Copy)]
pub struct Extraction {
    /// Whether source positions are extracted.
    pub(crate) positions: bool,
    /// Whether reference paths are extracted.
    pub(crate) references: bool,
}

impl Extraction {
    /// Whether anything is extracted, so origins must be tracked.
    pub(crate) const fn any(self) -> bool {
        self.positions || self.references
    }
}

/// A validated module evaluation request.
#[derive(Debug)]
pub struct Plan {
    /// The absolute module root: instance keys and positions are relative to it.
    pub(crate) module_root: PathBuf,
    /// The absolute directory the evaluation starts at.
    pub(crate) eval_dir: PathBuf,
    /// The package to evaluate; `None` evaluates the only package of each directory.
    pub(crate) package: Option<String>,
    /// Whether every package of every directory is evaluated.
    pub(crate) all_packages: bool,
    /// Whether the directories below `eval_dir` are evaluated too.
    pub(crate) recursive: bool,
    /// What is extracted besides the values.
    pub(crate) extraction: Extraction,
    /// Paths that must exist and be concrete in every instance.
    pub(crate) concrete: Vec<CuePath>,
    /// Paths that must be concrete in every instance that has them.
    pub(crate) concrete_if_present: Vec<CuePath>,
    /// Paths to export instead of the whole instance.
    pub(crate) export: Vec<CuePath>,
    /// Paths whose existence is reported.
    pub(crate) presence: Vec<CuePath>,
    /// What happens to an instance that cannot be evaluated.
    pub(crate) failures: InstanceFailures,
    /// Whether left-out directories are reported.
    pub(crate) reporting: Reporting,
    /// Module-root-relative directories a recursive evaluation leaves out.
    pub(crate) excluded: BTreeSet<String>,
    /// The field that holds the task graph; empty turns the injection off.
    pub(crate) task_field: String,
    /// Directories whose instance is unified into each evaluated instance.
    pub(crate) unify: Vec<UnifySource>,
    /// Whether the exported text of each instance is kept.
    pub(crate) instance_text: InstanceText,
}

impl Plan {
    /// Validates the request.
    ///
    /// # Errors
    ///
    /// Returns a configuration error for an invalid option, as the bridge did.
    pub(crate) fn new(
        module_root: &Path,
        package_name: &str,
        options: Option<&ModuleEvalOptions>,
    ) -> Result<Self> {
        let defaults = ModuleEvalOptions::default();
        let options = options.unwrap_or(&defaults);

        let concrete = options
            .concrete_paths
            .iter()
            .map(|text| parse_concrete(text))
            .collect::<Result<Vec<_>>>()?;
        let concrete_if_present = options
            .concrete_if_present_paths
            .iter()
            .map(|text| parse_concrete(text))
            .collect::<Result<Vec<_>>>()?;
        let export = parse_projection("exportPaths", &options.export_paths)?;
        let presence = parse_projection("presencePaths", &options.presence_paths)?;

        let package = options
            .package_name
            .as_deref()
            .unwrap_or(package_name)
            .to_owned();
        let all_packages = options.package_scope == PackageScope::All;
        if all_packages && !package.is_empty() {
            return Err(with_hint(
                format!(
                    "packageScope \"all\" evaluates every package and cannot be combined with package {package:?}"
                ),
                "Pass an empty package name with packageScope \"all\"",
            ));
        }
        if module_root.as_os_str().is_empty() {
            return Err(CueEngineError::configuration(
                "Module root path cannot be empty",
            ));
        }
        let module_root = absolute(module_root)?;
        let eval_dir = match options.target_dir.as_deref() {
            Some(target) if !target.is_empty() => absolute(Path::new(target))?,
            _ => module_root.clone(),
        };

        if !options.unify.is_empty() && (package.is_empty() || options.recursive || all_packages) {
            return Err(with_hint(
                "unify cannot be combined with a recursive or unnamed-package evaluation",
                "unify needs a non-recursive evaluation of one named package",
            ));
        }

        Ok(Self {
            module_root,
            eval_dir,
            package: (!package.is_empty()).then_some(package),
            all_packages,
            recursive: options.recursive,
            extraction: Extraction {
                positions: options.with_meta,
                references: options.with_references,
            },
            concrete,
            concrete_if_present,
            export,
            presence,
            failures: options.instance_failures,
            reporting: match options.skipped_directories {
                SkippedDirectories::Ignore => Reporting::Silent,
                SkippedDirectories::Report => Reporting::Listed,
            },
            excluded: excluded_directories(&options.exclude_directories),
            task_field: options
                .task_field
                .clone()
                .unwrap_or_else(|| DEFAULT_TASK_FIELD.to_owned()),
            unify: options.unify.clone(),
            instance_text: options.instance_text,
        })
    }

    /// Whether an export includes the top-level `field`: no projection (the
    /// whole instance), or a projected path starting at the field. An empty
    /// field is never exported.
    pub(crate) fn exports_field(&self, field: &str) -> bool {
        if field.is_empty() {
            return false;
        }
        self.export.is_empty()
            || self
                .export
                .iter()
                .any(|path| path.field_labels().first() == Some(&field))
    }
}

fn with_hint(message: impl AsRef<str>, hint: &str) -> CueEngineError {
    CueEngineError::configuration(format!("{}. {hint}", message.as_ref()))
}

fn absolute(path: &Path) -> Result<PathBuf> {
    std::path::absolute(path).map_err(|error| {
        CueEngineError::configuration(format!(
            "Cannot resolve CUE path {}: {error}. Ensure the path is valid",
            path.display()
        ))
    })
}

fn parse_concrete(text: &str) -> Result<CuePath> {
    let hint =
        "concretePaths entries use CUE path syntax, for example \"config\" or \"config.database\"";
    if text.trim().is_empty() {
        return Err(with_hint("concrete path must not be empty", hint));
    }
    parse_path(text).map_err(|error| {
        with_hint(
            format!("concrete path {text:?} is not a valid CUE path: {error}"),
            hint,
        )
    })
}

fn parse_projection(option: &str, texts: &[String]) -> Result<Vec<CuePath>> {
    let hint = "exportPaths and presencePaths entries use CUE path syntax with regular fields, for example \"name\" or \"config.database\"";
    texts
        .iter()
        .map(|text| {
            if text.trim().is_empty() {
                return Err(with_hint(format!("{option} entries must not be empty"), hint));
            }
            parse_field_path(text).map_err(|error| match error {
                PathError::Invalid(_) => with_hint(
                    format!("{option} entry {text:?} is not a valid CUE path: {error}"),
                    hint,
                ),
                PathError::NotRegularFields => with_hint(
                    format!(
                        "{option} entry {text:?} must name regular fields only (no list indices, definitions, hidden fields or constraints)"
                    ),
                    hint,
                ),
            })
        })
        .collect()
}
