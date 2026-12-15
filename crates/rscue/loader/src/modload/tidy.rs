use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use rscue_core::{FileSystem, VfsErrorKind};

use crate::modfile::{LOCAL_MODULE_FILE, MODULE_FILE, ModFileParser, tidy_module_path};
use crate::modload_error::LOCAL_ONLY_HINT;
use crate::module::{self, Version, go_quote, merge_version};
use crate::{ModuleDep, ModuleFile, semver};

use super::pkgload::{PackageError, PackageLoader, PackageReplacements, query_import};
use super::replace::{
    ReplacingRegistry, has_replace, merge_local, output_directives, seed_targets,
};
use super::requirements::{Requirements, Roots};
use super::{Registry, TidyError, imports, read_error};

/// Options for Go modload.Tidy's two-file resolution.
/// Passing no options selects only the published module file.
#[derive(Clone, Copy, Debug, Default)]
pub struct TidyOptions {
    /// Resolve only the local view, with directory replaces relative to the module root.
    pub local_only: bool,
}

/// The resulting module files returned by Go modload.Tidy.
#[derive(Debug, Default)]
pub struct TidyResult {
    /// The tidied published module file, if it should be written.
    pub module: Option<ModuleFile>,
    /// The tidied local module file, if it should exist.
    pub local: Option<ModuleFile>,
}

/// Ports modload.Tidy, resolving requirements and returning module files to write.
///
/// # Errors
///
/// Returns an error if tidy fails.
pub fn tidy(
    fs: &impl FileSystem,
    parser: &impl ModFileParser,
    root: &Path,
    registry: &impl Registry,
    options: Option<&TidyOptions>,
) -> Result<TidyResult, TidyError> {
    tidy_impl(fs, parser, root, registry, options, false)
}

/// Ports modload.CheckTidy, verifying requirements while leaving the files untouched.
///
/// # Errors
///
/// Returns an error if check tidy fails.
pub fn check_tidy(
    fs: &impl FileSystem,
    parser: &impl ModFileParser,
    root: &Path,
    registry: &impl Registry,
    options: Option<&TidyOptions>,
) -> Result<(), TidyError> {
    tidy_impl(fs, parser, root, registry, options, true).map(|_| ())
}

/// Ports modload.tidy, resolving the published and replaced views in order.
fn tidy_impl(
    fs: &impl FileSystem,
    parser: &impl ModFileParser,
    root: &Path,
    registry: &impl Registry,
    options: Option<&TidyOptions>,
    check: bool,
) -> Result<TidyResult, TidyError> {
    let base = read_published(fs, parser, root)?;
    let main = module::new_version(&tidy_module_path(&base), "").map_err(|error| {
        TidyError::from(error).with_context(format!("{MODULE_FILE}: invalid module path: "))
    })?;
    let (local, local_exists) = if options.is_some() {
        let on_disk = read_local(fs, parser, root, &base)?;
        let exists = on_disk.is_some();
        (merge_local(&base, on_disk)?, exists)
    } else {
        (None, false)
    };
    let paths = imports::all_imports(fs, root)?;

    let published = if options.is_some_and(|opts| opts.local_only) {
        None
    } else {
        let original = Roots::from_file(&base)?;
        let loader = PackageLoader {
            fs,
            main: &main,
            root,
            registry,
            replacements: &(),
        };
        let resolved = tidy_once(&loader, &paths, &original, &[], check).map_err(|err| {
            if local.is_none() {
                return err;
            }
            if let TidyError::NotTidy(reason) = err {
                return TidyError::NotTidy(format!("{reason}{LOCAL_ONLY_HINT}"));
            }
            TidyError::Published(Box::new(err))
        })?;
        if check && !original.equal_to_tidy(&resolved) {
            return Err(TidyError::NotTidy(String::new()));
        }
        Some(resolved)
    };

    let replaced = if let Some(local) = &local {
        let seeded = seed_targets(local, published.as_ref(), registry)?;
        let replacements = ReplacingRegistry::new(fs, parser, root, registry, &seeded)?;
        let targets = replacements.targets().cloned().collect::<Vec<_>>();
        let loader = PackageLoader {
            fs,
            main: &main,
            root,
            registry: &replacements,
            replacements: &replacements,
        };
        let resolved = tidy_once(
            &loader,
            &paths,
            &Roots::from_file(&seeded)?,
            &targets,
            check,
        )?;
        if check && !Roots::from_file(local)?.equal_to_tidy(&resolved) {
            return Err(TidyError::NotTidy(String::new()));
        }
        Some(resolved)
    } else {
        None
    };

    let (versions, defaults) = merge_requirements(published.iter().chain(replaced.iter()));
    if check {
        if has_replace(&base) {
            return Err(TidyError::NotTidy(format!(
                "{MODULE_FILE} has a module replace that should be moved to {LOCAL_MODULE_FILE}"
            )));
        }
        if local_exists && replaced.is_none() {
            return Err(TidyError::NotTidy(format!(
                "{LOCAL_MODULE_FILE} has no module replaces and should be removed"
            )));
        }
        if let Some(published) = published.as_ref().filter(|_| replaced.is_some()) {
            let expected = modfile_from_requirements(&base, published, &versions, &defaults, None);
            if expected.deps != base.deps {
                return Err(TidyError::NotTidy(String::new()));
            }
        }
        return Ok(TidyResult::default());
    }

    Ok(TidyResult {
        module: published
            .as_ref()
            .map(|roots| modfile_from_requirements(&base, roots, &versions, &defaults, None)),
        local: replaced
            .as_ref()
            .map(|roots| {
                modfile_from_requirements(&base, roots, &versions, &defaults, local.as_ref())
            })
            .filter(has_replace),
    })
}

/// Ports modload.readPublishedModuleFile.
pub(super) fn read_published(
    fs: &impl FileSystem,
    parser: &impl ModFileParser,
    root: &Path,
) -> Result<ModuleFile, TidyError> {
    let data = fs.read_source(&root.join(MODULE_FILE)).map_err(|error| {
        read_error(MODULE_FILE, error).with_context("cannot read cue.mod file: ")
    })?;
    Ok(parser.parse_non_strict(Path::new(MODULE_FILE), &data)?)
}

/// Ports modload.readLocalModuleFile.
fn read_local(
    fs: &impl FileSystem,
    parser: &impl ModFileParser,
    root: &Path,
    base: &ModuleFile,
) -> Result<Option<ModuleFile>, TidyError> {
    match fs.read_source(&root.join(LOCAL_MODULE_FILE)) {
        Ok(data) => Ok(Some(parser.parse_local(
            Path::new(LOCAL_MODULE_FILE),
            &data,
            base,
        )?)),
        Err(error) if error.kind == VfsErrorKind::NotFound => Ok(None),
        Err(error) => Err(read_error(LOCAL_MODULE_FILE, error)
            .with_context(format!("cannot read {LOCAL_MODULE_FILE}: "))),
    }
}

/// Ports modload.tidyOnce and resolveDependencies.
fn tidy_once(
    loader: &PackageLoader<'_, impl FileSystem, impl Registry, impl PackageReplacements>,
    paths: &[String],
    original: &Roots,
    targets: &[Version],
    check: bool,
) -> Result<Roots, TidyError> {
    let mut roots = original.clone();
    loop {
        let requirements = Requirements::new(&roots, loader.main, loader.registry);
        let mut packages = loader.load_packages(&requirements, paths);
        let mut additions = Vec::new();
        let mut defaults = roots.defaults.clone();
        for package in &mut packages {
            match &package.error {
                Some(PackageError::Missing) if check => {
                    return Err(TidyError::NotTidy(format!(
                        "missing dependency providing package {}",
                        package.path
                    )));
                }
                Some(PackageError::Other(err)) if check => return Err(err.clone()),
                Some(PackageError::Missing) => {
                    match query_import(&package.path, loader.registry, &requirements) {
                        Ok((versions, needs_default)) => {
                            for version in versions {
                                if needs_default {
                                    defaults.insert(
                                        version.base_path().to_owned(),
                                        semver::major(version.version()).to_owned(),
                                    );
                                }
                                additions.push(version);
                            }
                        }
                        Err(err) => package.error = Some(PackageError::Other(err)),
                    }
                }
                _ => {}
            }
        }
        let providers = packages
            .iter()
            .filter_map(|package| package.module.as_ref())
            .filter(|v| *v != loader.main);
        if additions.is_empty() {
            for package in &packages {
                if let Some(error) = &package.error {
                    let error = match error {
                        PackageError::Missing => {
                            format!("cannot find module providing package {}", package.path).into()
                        }
                        PackageError::Other(error) => error.clone(),
                    };
                    return Err(error.with_context(format!(
                        "failed to resolve {}: ",
                        go_quote(&package.path, '"')
                    )));
                }
            }
            return tidy_roots(loader, &roots, defaults, providers, targets)
                .map_err(|error| error.with_context("cannot tidy requirements: "));
        }
        let mut versions = roots.versions.clone();
        versions.extend(
            providers
                .filter(|v| roots.selected(v.path()).is_none())
                .cloned(),
        );
        versions.extend(additions.into_iter().filter(|v| {
            roots
                .selected(v.path())
                .is_none_or(|old| semver::compare(old, v.version()).is_lt())
        }));
        versions.sort_by(Version::compare);
        versions.dedup();
        let updated = update_roots(loader, Roots { versions, defaults })?;
        if updated.versions == roots.versions {
            return Err(
                "internal error: module resolution did not change root requirements"
                    .to_owned()
                    .into(),
            );
        }
        roots = updated;
    }
}

/// Ports modload.updateRoots' MVS loop.
fn update_roots(
    loader: &PackageLoader<'_, impl FileSystem, impl Registry, impl PackageReplacements>,
    mut roots: Roots,
) -> Result<Roots, TidyError> {
    loop {
        let requirements = Requirements::new(&roots, loader.main, loader.registry);
        let graph = requirements.graph()?;
        let mut seen = BTreeSet::from([loader.main.path()]);
        let mut upgraded = false;
        let mut updated = Vec::new();
        for root in &roots.versions {
            if !seen.insert(root.path()) {
                continue;
            }
            let version = graph.get(root.path()).map_or("none", String::as_str);
            let selected = module::new_version(root.path(), version).map_err(|_| {
                format!(
                    "internal error: cannot form module version from {}@{}",
                    go_quote(root.path(), '"'),
                    go_quote(version, '"')
                )
            })?;
            upgraded |= selected != *root;
            updated.push(selected);
        }
        roots.versions = updated;
        if !upgraded {
            return Ok(roots);
        }
    }
}

/// Ports modload.tidyRoots, retaining package providers and replacement targets.
fn tidy_roots<'a>(
    loader: &PackageLoader<'_, impl FileSystem, impl Registry, impl PackageReplacements>,
    old: &Roots,
    defaults: BTreeMap<String, String>,
    providers: impl Iterator<Item = &'a Version>,
    targets: &[Version],
) -> Result<Roots, TidyError> {
    let mut seen = BTreeSet::from([loader.main.path()]);
    let mut versions = providers
        .filter(|v| seen.insert(v.path()))
        .cloned()
        .collect::<Vec<_>>();
    for target in targets {
        let Some(selected) = old
            .selected(target.path())
            .filter(|v| !matches!(*v, "" | "none"))
        else {
            continue;
        };
        if seen.insert(target.path()) {
            versions.push(module::new_version(target.path(), selected)?);
        }
    }
    versions.sort_by(Version::compare);
    let tidy = Roots { versions, defaults };
    Requirements::new(&tidy, loader.main, loader.registry).graph()?;
    Ok(tidy)
}

/// Ports modload.mergeRequirements.
fn merge_requirements<'a>(
    views: impl Iterator<Item = &'a Roots>,
) -> (BTreeMap<String, String>, BTreeMap<String, String>) {
    let mut max = BTreeMap::new();
    let mut defaults = BTreeMap::new();
    for view in views {
        for version in view.versions.iter().filter(|v| !v.is_local()) {
            merge_version(
                max.entry(version.path().to_owned()),
                version.version(),
                semver::compare,
            );
        }
        defaults.extend(view.defaults.clone());
    }
    (max, defaults)
}

/// Ports modload.modfileFromRequirements.
pub(super) fn modfile_from_requirements(
    base: &ModuleFile,
    roots: &Roots,
    versions: &BTreeMap<String, String>,
    defaults: &BTreeMap<String, String>,
    replaces: Option<&ModuleFile>,
) -> ModuleFile {
    let directives = replaces.map_or_default(output_directives);
    let deps = roots
        .versions
        .iter()
        .filter(|v| !v.is_local())
        .map(|v| {
            let version = versions.get(v.path()).map_or(v.version(), String::as_str);
            let dep = ModuleDep {
                v: (!version.is_empty()).then(|| version.to_owned()),
                default: defaults.get(v.base_path()).map_or("", String::as_str)
                    == semver::major(version),
                replace_with: directives.get(v.path()).cloned(),
            };
            (v.path().to_owned(), dep)
        })
        .collect();
    ModuleFile {
        deps,
        ..base.clone()
    }
}
