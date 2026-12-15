use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rscue_core::FileSystem;

use crate::modfile::{MODULE_FILE, ModFileParser, init_non_strict};
use crate::module::{self, Version, go_quote};
use crate::replacement::{
    Replacement, Target, canonical_import_path, default_majors, directive, replace_target,
    resolve_replacement_with_defaults, version,
};
use crate::{ModuleDep, ModuleFile, semver};

use super::pkgload::PackageReplacements;
use super::requirements::Roots;
use super::{Registry, TidyError, read_error};

/// Ports modload.hasReplace.
pub(super) fn has_replace(file: &ModuleFile) -> bool {
    file.deps.values().any(|dep| directive(dep).is_some())
}

/// Ports modload.mergeLocalReplaces.
pub(super) fn merge_local(
    base: &ModuleFile,
    local: Option<ModuleFile>,
) -> Result<Option<ModuleFile>, TidyError> {
    let mut effective = ModuleFile {
        deps: local.map_or_default(|file| file.deps),
        ..base.clone()
    };
    for (path, base_dep) in &base.deps {
        if directive(base_dep).is_none() {
            continue;
        }
        let dep = effective
            .deps
            .entry(path.clone())
            .or_insert_with(|| base_dep.clone());
        if directive(dep).is_none() {
            dep.replace_with.clone_from(&base_dep.replace_with);
        }
        if version(dep).is_none() {
            dep.v.clone_from(&base_dep.v);
        }
    }
    if !has_replace(&effective) {
        return Ok(None);
    }
    init_non_strict(&effective)?;
    Ok(Some(effective))
}

/// Ports modload.seedReplacementTargets.
pub(super) fn seed_targets(
    local: &ModuleFile,
    published: Option<&Roots>,
    registry: &impl Registry,
) -> Result<ModuleFile, TidyError> {
    let mut seeded = local.clone();
    let defaults = default_majors(local);
    for (path, dep) in &local.deps {
        let Some(value) = directive(dep) else {
            continue;
        };
        let Target::Module {
            base,
            version: requested,
        } = replace_target(value).map_err(|err| err.for_directive(path))?
        else {
            continue;
        };
        let mut major = semver::major(requested);
        if major.is_empty() {
            major = default_major_for_base(&defaults, published, base).map_err(|err| {
                format!(
                    "cannot resolve major version for replacement target {}: {err}",
                    go_quote(base, '"')
                )
            })?;
        }
        let target = format!("{base}@{major}");
        if seeded.deps.get(&target).and_then(version).is_some() {
            continue;
        }
        let floor = if semver::canonical(requested) == requested {
            requested
        } else {
            ""
        };
        let resolved = seed_version(SeedVersionArgs {
            registry,
            published,
            target: &target,
            floor,
        })
        .map_err(|err| {
            err.module_context(format!(
                "cannot determine version for replacement target {}: ",
                go_quote(&target, '"')
            ))
        })?;
        seeded.deps.insert(
            target,
            ModuleDep {
                v: Some(resolved),
                ..ModuleDep::default()
            },
        );
    }
    init_non_strict(&seeded)?;
    Ok(seeded)
}

/// Ports modload.defaultMajorForBase.
fn default_major_for_base<'a>(
    defaults: &'a BTreeMap<String, String>,
    published: Option<&'a Roots>,
    base: &str,
) -> Result<&'a str, &'static str> {
    if let Some(major) = defaults.get(base).filter(|s| !s.is_empty()) {
        return Ok(major);
    }
    let published =
        published.ok_or("no published view available to resolve a default major version")?;
    let mut majors = published
        .versions
        .iter()
        .filter(|v| !v.is_local() && v.base_path() == base)
        .map(|v| semver::major(v.version()));
    let first = majors
        .next()
        .filter(|major| !major.is_empty())
        .ok_or("not a published dependency")?;
    if majors.any(|major| major != first) {
        return Err("multiple major versions present");
    }
    Ok(first)
}

struct SeedVersionArgs<'a0, 'a1, 'a2, 'a3, Impl0: Registry> {
    registry: &'a0 Impl0,
    published: Option<&'a1 Roots>,
    target: &'a2 str,
    floor: &'a3 str,
}

/// Ports modload.seedVersion.
fn seed_version(
    SeedVersionArgs {
        registry,
        published,
        target,
        floor,
    }: SeedVersionArgs<'_, '_, '_, '_, impl Registry>,
) -> Result<String, TidyError> {
    let selected = published
        .and_then(|roots| roots.selected(target))
        .filter(|v| !matches!(*v, "" | "none"))
        .unwrap_or_default();
    let best = semver::max(floor, selected);
    if !best.is_empty() {
        return Ok(best.into_owned());
    }
    registry
        .module_versions(target)?
        .pop()
        .ok_or_else(|| "no versions found in registry".to_owned().into())
}

/// Ports modload.replaceByPath and normalizeReplace.
pub(super) fn output_directives(file: &ModuleFile) -> BTreeMap<String, String> {
    file.deps
        .iter()
        .filter_map(|(path, dep)| {
            let value = directive(dep)?;
            let normalized = match replace_target(value) {
                Ok(Target::Module { base, version }) if !version.is_empty() => {
                    format!("{base}@{}", semver::major(version))
                }
                _ => value.to_owned(),
            };
            let path = module::new_version(path, version(dep).unwrap_or_default())
                .map_or_else(|_| path.clone(), |v| v.path().to_owned());
            Some((path, normalized))
        })
        .collect()
}

/// Ports modpkgload.Replacements and NewReplacingRegistry.
pub(super) struct ReplacingRegistry<'a, F, P, R> {
    fs: &'a F,
    parser: &'a P,
    root: &'a Path,
    registry: &'a R,
    forward: BTreeMap<String, Replacement>,
    reverse: BTreeMap<String, String>,
}

/// Arguments for [`new`].
pub(super) struct ReplacingRegistryNewArgs<'a0, 'a, F, P, R> {
    /// The `fs` argument.
    pub(super) fs: &'a F,
    /// The `parser` argument.
    pub(super) parser: &'a P,
    /// The `root` argument.
    pub(super) root: &'a Path,
    /// The `registry` argument.
    pub(super) registry: &'a R,
    /// The `file` argument.
    pub(super) file: &'a0 ModuleFile,
}

impl<'a, F, P, R> ReplacingRegistry<'a, F, P, R> {
    /// Ports modpkgload.NewReplacements.
    pub(super) fn new(
        ReplacingRegistryNewArgs {
            fs,
            parser,
            root,
            registry,
            file,
        }: ReplacingRegistryNewArgs<'_, 'a, F, P, R>,
    ) -> Result<Self, TidyError> {
        let mut replacements = Self {
            fs,
            parser,
            root,
            registry,
            forward: BTreeMap::new(),
            reverse: BTreeMap::new(),
        };
        let defaults = default_majors(file);
        for (path, dep) in &file.deps {
            let Some(value) = directive(dep) else {
                continue;
            };
            let original = module::new_version(path, version(dep).unwrap_or_default())?;
            let replacement = resolve_replacement_with_defaults(file, &defaults, value)
                .map_err(|err| err.for_directive(path))?;
            if let Replacement::Module(target) = &replacement {
                replacements.reverse.insert(
                    target.base_path().to_owned(),
                    original.base_path().to_owned(),
                );
            }
            replacements
                .forward
                .insert(original.path().to_owned(), replacement);
        }
        Ok(replacements)
    }

    pub(super) fn targets(&self) -> impl Iterator<Item = &Version> {
        self.forward
            .values()
            .filter_map(|replacement| match replacement {
                Replacement::Module(v) => Some(v),
                Replacement::Directory(_) => None,
            })
    }
}

impl<F: FileSystem, P: ModFileParser, R: Registry> Registry for ReplacingRegistry<'_, F, P, R> {
    fn fetch(&self, m: &Version) -> Result<PathBuf, TidyError> {
        match self.forward.get(m.path()) {
            Some(Replacement::Directory(path)) => Ok(self.root.join(path)),
            Some(Replacement::Module(target)) => self.registry.fetch(target),
            None => self.registry.fetch(m),
        }
    }

    fn mod_file(&self, m: &Version) -> Result<ModuleFile, TidyError> {
        match self.forward.get(m.path()) {
            Some(Replacement::Directory(path)) => self
                .fs
                .read_source(&self.root.join(path).join(MODULE_FILE))
                .map_err(|err| read_error(MODULE_FILE, err))
                .and_then(|data| {
                    self.parser
                        .parse_non_strict(&path.join(MODULE_FILE), &data)
                        .map_err(Into::into)
                })
                .map_err(|source| TidyError::ReplacementDirectory {
                    directory: path.clone(),
                    source: Box::new(source),
                }),
            Some(Replacement::Module(target)) => self.registry.mod_file(target),
            None => self.registry.mod_file(m),
        }
    }

    fn module_versions(&self, path: &str) -> Result<Vec<String>, TidyError> {
        self.registry.module_versions(path)
    }
}

impl<F, P, R> PackageReplacements for ReplacingRegistry<'_, F, P, R> {
    fn is_directory(&self, path: &str) -> bool {
        matches!(self.forward.get(path), Some(Replacement::Directory(_)))
    }

    /// Ports Replacements.CanonicalImportPath.
    fn canonical_import_path(&self, provider: &Version, path: &str) -> String {
        if !self.forward.contains_key(provider.path()) {
            return path.to_owned();
        }
        canonical_import_path(&self.reverse, module::parse_import_path(path))
            .unwrap_or_else(|| path.to_owned())
    }
}
