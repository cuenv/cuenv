use std::cell::{OnceCell, RefCell};
use std::collections::BTreeMap;

use rustc_hash::FxHashMap;

use crate::module::{self, Version};
use crate::replacement::default_majors;
use crate::{ModuleFile, semver};

use super::pkgload::{DefaultMajor, PackageRequirements};
use super::{Registry, TidyError, mvs};

/// Ports modfile.DepVersions.
///
/// # Errors
///
/// Returns an error if dep versions fails.
pub fn dep_versions(file: &ModuleFile) -> Result<Vec<Version>, TidyError> {
    let mut versions = file
        .deps
        .iter()
        .map(|(path, dep)| module::new_version(path, dep.v.as_deref().unwrap_or_default()))
        .collect::<Result<Vec<_>, _>>()?;
    versions.sort_by(Version::compare);
    Ok(versions)
}

/// Ports Go's modfile.ModuleForImportPath for commands selecting a module from the module file.
///
/// Includes the main module and uses explicit major defaults. Package loading's
/// `ModuleFile::resolve_dep` also infers a unique dependency major or reports ambiguity.
///
/// # Errors
///
/// Returns an error if module for import path fails.
pub fn module_for_import_path(
    file: &ModuleFile,
    import: &str,
) -> Result<Option<Version>, TidyError> {
    let Ok(import) = crate::ImportPath::parse(import) else {
        return Ok(None);
    };
    let defaults = default_majors(file);
    let mut versions = dep_versions(file)?;
    versions.push(module::new_version(
        &crate::modfile::tidy_module_path(file),
        "",
    )?);
    for path in
        module::path_ancestors(&import.path).take_while(|&path| !path.is_empty() && path != ".")
    {
        if let Some(major) = import
            .major_version
            .as_deref()
            .or_else(|| defaults.get(path).map(String::as_str))
        {
            let qualified = format!("{path}@{major}");
            if let Some(version) = versions.iter().find(|v| v.path() == qualified) {
                return Ok(Some(version.clone()));
            }
        }
    }
    Ok(None)
}

/// The roots and explicit major defaults from modrequirements.Requirements.
#[derive(PartialEq, Eq, Clone)]
pub(super) struct Roots {
    pub(super) versions: Vec<Version>,
    pub(super) defaults: BTreeMap<String, String>,
}

impl Roots {
    pub(super) fn from_file(file: &ModuleFile) -> Result<Self, TidyError> {
        Ok(Self {
            versions: dep_versions(file)?,
            defaults: default_majors(file),
        })
    }

    /// Ports Requirements.RootSelected for dependency roots.
    pub(super) fn selected(&self, path: &str) -> Option<&str> {
        self.versions
            .iter()
            .rev()
            .find(|v| v.path() == path)
            .map(Version::version)
    }

    /// Ports modload.equalRequirements, ignoring generated packages.
    pub(super) fn equal_to_tidy(&self, tidy: &Self) -> bool {
        self.defaults == tidy.defaults
            && self
                .versions
                .iter()
                .eq(tidy.versions.iter().filter(|v| !v.is_local()))
    }
}

type Selected = BTreeMap<String, String>;

/// Go's modrequirements.Requirements with a lazily loaded graph.
pub(super) struct Requirements<'a, R> {
    pub(super) roots: &'a Roots,
    pub(super) main: &'a Version,
    pub(super) registry: &'a R,
    graph: OnceCell<Result<Selected, TidyError>>,
    summaries: RefCell<FxHashMap<Version, Result<Roots, TidyError>>>,
}

impl<'a, R: Registry> Requirements<'a, R> {
    pub(super) fn new(roots: &'a Roots, main: &'a Version, registry: &'a R) -> Self {
        Self {
            roots,
            main,
            registry,
            graph: OnceCell::new(),
            summaries: RefCell::default(),
        }
    }

    /// Ports Requirements.cueModSummary. Package lookup often asks several
    /// questions about the same module while trying import path prefixes.
    fn with_summary<T>(
        &self,
        module: &Version,
        use_summary: impl FnOnce(&Roots) -> T,
    ) -> Result<T, TidyError> {
        let mut summaries = self.summaries.borrow_mut();
        if !summaries.contains_key(module) {
            let summary = self
                .registry
                .mod_file(module)
                .and_then(|file| Roots::from_file(&file));
            summaries.insert(module.clone(), summary);
        }
        summaries[module]
            .as_ref()
            .map(use_summary)
            .map_err(Clone::clone)
    }

    /// Ports Requirements.Graph and the direct-root error path in ModuleGraph.findError.
    pub(super) fn graph(&self) -> Result<&Selected, TidyError> {
        self.graph
            .get_or_init(|| {
                let requirements = self
                    .roots
                    .versions
                    .iter()
                    .filter(|v| !v.is_local() && v.version() != "none")
                    .map(|version| {
                        self.with_summary(version, |summary| summary.versions.clone())
                            .map_err(|error| {
                                if version.version().is_empty() || error.has_registry_context() {
                                    error
                                } else {
                                    error.module_context(format!("{version}: "))
                                }
                            })
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(mvs::select(self.main, &self.roots.versions, &requirements))
            })
            .as_ref()
            .map_err(Clone::clone)
    }
}

impl<R: Registry> PackageRequirements for Requirements<'_, R> {
    fn load_graph(&self) -> Result<(), TidyError> {
        self.graph().map(|_| ())
    }

    fn root_selected(&self, path: &str) -> Option<&str> {
        if path == self.main.path() {
            Some("")
        } else {
            self.roots.selected(path)
        }
    }

    fn selected(&self, path: &str) -> Result<Option<&str>, TidyError> {
        Ok(self.graph()?.get(path).map(String::as_str))
    }

    /// Ports Requirements.initDefaultMajorVersions and DefaultMajorVersion.
    fn default_major(&self, prefix: &str) -> DefaultMajor<'_> {
        if let Some(major) = self.roots.defaults.get(prefix) {
            return DefaultMajor::Selected(major);
        }
        let mut majors = self
            .roots
            .versions
            .iter()
            .filter(|v| v.base_path() == prefix);
        match (majors.next(), majors.next()) {
            (Some(v), None) => DefaultMajor::Selected(semver::major(v.version())),
            (Some(_), Some(_)) => DefaultMajor::Ambiguous,
            _ => DefaultMajor::None,
        }
    }

    /// Ports Requirements.DependencyDefaultMajorVersion.
    fn dependency_default_major(
        &self,
        importing: &Version,
        prefix: &str,
    ) -> Result<Option<String>, TidyError> {
        if importing.is_local() {
            return Ok(None);
        }
        self.with_summary(importing, |summary| {
            if let Some(major) = summary.defaults.get(prefix) {
                return Some(major.clone());
            }
            let mut majors = summary
                .versions
                .iter()
                .filter(|v| !v.is_local() && v.base_path() == prefix)
                .map(|v| semver::major(v.version()));
            let first = majors.next()?;
            majors.all(|major| major == first).then(|| first.to_owned())
        })
    }
}
