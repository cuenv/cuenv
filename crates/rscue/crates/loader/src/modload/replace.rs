use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::modfile::{init_non_strict, parse_non_strict};
use crate::module::{self, Version, go_quote};
use crate::{ModuleDep, ModuleFile, semver};

use super::pkgload::PackageReplacements;
use super::requirements::{Roots, default_majors};
use super::{Registry, TidyError, read_error};

enum Target<'a> {
    Directory(&'a str),
    Module { base: &'a str, version: &'a str },
}

/// Ports modpkgload.ReplaceTarget.
fn replace_target(value: &str) -> Result<Target<'_>, TidyError> {
    let bytes = value.as_bytes();
    let has_drive =
        bytes.first().is_some_and(u8::is_ascii_alphabetic) && bytes.get(1) == Some(&b':');
    if value.starts_with(['.', '/']) || has_drive || value.starts_with("\\\\") {
        return Ok(Target::Directory(value));
    }
    let (base, version, found) = module::split_package_version(value);
    if !found {
        module::check_path_without_version(base).map_err(|err| {
            format!(
                "invalid replacement module path {}: {err}",
                go_quote(base, '"')
            )
        })?;
    } else if !semver::is_major(version) && semver::canonical(version) != version {
        return Err(format!(
            "invalid version {} in replacement {}",
            go_quote(version, '"'),
            go_quote(value, '"')
        )
        .into());
    }
    Ok(Target::Module { base, version })
}

/// Ports modload.hasReplace.
pub(super) fn has_replace(file: &ModuleFile) -> bool {
    file.deps.values().any(|dep| directive(dep).is_some())
}

fn directive(dep: &ModuleDep) -> Option<&str> {
    dep.replace_with.as_deref().filter(|s| !s.is_empty())
}

fn version(dep: &ModuleDep) -> Option<&str> {
    dep.v.as_deref().filter(|s| !s.is_empty())
}

/// Ports modload.mergeLocalReplaces.
pub(super) fn merge_local(
    base: &ModuleFile,
    local: Option<ModuleFile>,
) -> Result<Option<ModuleFile>, TidyError> {
    let mut effective = ModuleFile {
        deps: local.map(|file| file.deps).unwrap_or_default(),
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
        } = replace_target(value)
            .map_err(|err| err.context(&format!("invalid replace value for {path}: ")))?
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
        let resolved = seed_version(registry, published, &target, floor).map_err(|err| {
            err.context(&format!(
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

/// Ports modload.seedVersion.
fn seed_version(
    registry: &impl Registry,
    published: Option<&Roots>,
    target: &str,
    floor: &str,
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

pub(crate) enum Replacement {
    Directory(PathBuf),
    Module(Version),
}

/// Ports modpkgload.Replacements and NewReplacingRegistry.
pub(super) struct ReplacingRegistry<'a, R> {
    root: &'a Path,
    registry: &'a R,
    forward: BTreeMap<String, Replacement>,
    reverse: BTreeMap<String, String>,
}

impl<'a, R> ReplacingRegistry<'a, R> {
    /// Ports modpkgload.NewReplacements.
    pub(super) fn new(
        root: &'a Path,
        registry: &'a R,
        file: &ModuleFile,
    ) -> Result<Self, TidyError> {
        let mut replacements = Self {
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
            let original = module::new_version(path, version(dep).unwrap_or_default())
                .map_err(|err| err.to_string())?;
            let replacement = resolve_replacement_with_defaults(file, &defaults, value)
                .map_err(|err| err.context(&format!("invalid replace value for {path}: ")))?;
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

/// Ports modpkgload.resolveReplacement.
fn resolve_replacement_with_defaults(
    file: &ModuleFile,
    defaults: &BTreeMap<String, String>,
    value: &str,
) -> Result<Replacement, TidyError> {
    let (base, requested) = match replace_target(value)? {
        Target::Directory(dir) => return Ok(Replacement::Directory(dir.into())),
        Target::Module { base, version } => (base, version),
    };
    let mut major = semver::major(requested);
    if major.is_empty() {
        major = defaults.get(base).map(String::as_str).filter(|s| !s.is_empty()).ok_or_else(|| {
            format!("replacement {} has no major version and no default major version is set for it", go_quote(value, '"'))
        })?;
    }
    let path = format!("{base}@{major}");
    let selected = file
        .deps
        .get(&path)
        .and_then(version)
        .or_else(|| {
            (!requested.is_empty() && semver::canonical(requested) == requested)
                .then_some(requested)
        })
        .ok_or_else(|| {
            format!(
                "replacement target {} must be listed as a dependency with a version",
                go_quote(&path, '"')
            )
        })?;
    Ok(Replacement::Module(
        module::new_version(&path, selected).map_err(|err| err.to_string())?,
    ))
}

pub(crate) fn resolve_replacement(
    main_file: &ModuleFile,
    module: &Version,
) -> Result<Option<Replacement>, TidyError> {
    main_file
        .dependency_for_major(module.path())
        .and_then(directive)
        .map(|value| {
            resolve_replacement_with_defaults(main_file, &default_majors(main_file), value)
                .map_err(|error| error.context(&format!("invalid replace value for {}: ", module.path())))
        })
        .transpose()
}

impl<R: Registry> Registry for ReplacingRegistry<'_, R> {
    fn fetch(&self, m: &Version) -> Result<PathBuf, TidyError> {
        match self.forward.get(m.path()) {
            Some(Replacement::Directory(path)) => Ok(self.root.join(path)),
            Some(Replacement::Module(target)) => self.registry.fetch(target),
            None => self.registry.fetch(m),
        }
    }

    fn mod_file(&self, m: &Version) -> Result<ModuleFile, TidyError> {
        match self.forward.get(m.path()) {
            Some(Replacement::Directory(path)) => {
                let rel = Path::new("cue.mod/module.cue");
                let data = fs::read_to_string(self.root.join(path).join(rel))
                    .map_err(|err| read_error("cue.mod/module.cue", &err));
                data.map_err(TidyError::from)
                    .and_then(|data| parse_non_strict(&path.join(rel), &data))
                    .map_err(|err| {
                        TidyError::Other(format!(
                            "replacement directory {}: {}",
                            go_quote(&path.to_string_lossy(), '"'),
                            err.concise()
                        ))
                    })
            }
            Some(Replacement::Module(target)) => self.registry.mod_file(target),
            None => self.registry.mod_file(m),
        }
    }

    fn module_versions(&self, path: &str) -> Result<Vec<String>, TidyError> {
        self.registry.module_versions(path)
    }
}

impl<R> PackageReplacements for ReplacingRegistry<'_, R> {
    fn is_directory(&self, path: &str) -> bool {
        matches!(self.forward.get(path), Some(Replacement::Directory(_)))
    }

    /// Ports Replacements.CanonicalImportPath.
    fn canonical_import_path(&self, provider: &Version, path: &str) -> String {
        if !self.forward.contains_key(provider.path()) {
            return path.to_owned();
        }
        let mut import = module::parse_import_path(path);
        let mut prefix = import.path;
        loop {
            if let Some(original) = self.reverse.get(prefix) {
                let rewritten = format!("{original}{}", &import.path[prefix.len()..]);
                import.path = &rewritten;
                return import.canonical().to_string();
            }
            let Some((parent, _)) = prefix.rsplit_once('/') else {
                break;
            };
            prefix = parent;
        }
        path.to_owned()
    }
}
