use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, HashMap};

use crate::modfile::qualified_module;
use crate::module::{self, Version};
use crate::{ModuleFile, semver};

use super::pkgload::{DefaultMajor, PackageRequirements};
use super::{Registry, TidyError, mvs};

/// Ports modfile.DepVersions.
pub(super) fn dep_versions(file: &ModuleFile) -> Result<Vec<Version>, TidyError> {
    let mut versions = file
        .deps
        .iter()
        .map(|(path, dep)| {
            module::new_version(path, dep.v.as_deref().unwrap_or_default())
                .map_err(|error| TidyError::Other(error.to_string()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    versions.sort_by(Version::compare);
    Ok(versions)
}

/// Ports modfile.DefaultMajorVersions.
pub(super) fn default_majors(file: &ModuleFile) -> BTreeMap<String, String> {
    let main = qualified_module(file);
    let (base, major, _) = module::split_package_version(&main);
    let mut defaults = BTreeMap::from([(base.to_owned(), major.to_owned())]);
    for (path, dep) in &file.deps {
        if dep.default {
            let (base, _, _) = module::split_package_version(path);
            let major = semver::major(dep.v.as_deref().unwrap_or_default());
            defaults.insert(base.to_owned(), major.to_owned());
        }
    }
    defaults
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
    summaries: RefCell<HashMap<Version, Result<Roots, TidyError>>>,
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
                                if version.version().is_empty()
                                    || matches!(error, TidyError::RegistryModule(_))
                                {
                                    error
                                } else {
                                    error.context(&format!("{version}: "))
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
