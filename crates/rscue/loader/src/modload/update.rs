//! Module version updates, ported from Go CUE's internal/mod/modload.

use std::collections::BTreeMap;
use std::path::Path;

use rscue_core::FileSystem;

use crate::modfile::{MODULE_FILE, ModFileParser, ModuleFile, tidy_module_path};
use crate::module::{self, Version, go_quote};
use crate::semver;

use super::pkgload::latest_version;
use super::requirements::{Requirements, Roots};
use super::tidy::{modfile_from_requirements, read_published};
use super::{Registry, TidyError};
use crate::modload::tidy::ModfileFromRequirementsArgs;

/// Arguments for [`update_versions`].
pub struct UpdateVersionsArgs<
    'a0,
    'a1,
    'a2,
    'a3,
    'a4,
    Impl0: FileSystem,
    Impl1: ModFileParser,
    Impl2: Registry,
> {
    /// The `fs` argument.
    pub fs: &'a0 Impl0,
    /// The `parser` argument.
    pub parser: &'a1 Impl1,
    /// The `root` argument.
    pub root: &'a2 Path,
    /// The `registry` argument.
    pub registry: &'a3 Impl2,
    /// The `queries` argument.
    pub queries: &'a4 [String],
}

/// Ports Go's `modload.UpdateVersions`, selecting the requested dependencies by MVS.
///
/// Queries take the form `module[@version]`. An omitted version uses an explicit
/// default major when present. Partial versions and `latest` prefer stable releases.
/// The caller is responsible for formatting and writing the returned file.
///
/// # Errors
///
/// Returns an error if update versions fails.
pub fn update_versions(
    UpdateVersionsArgs {
        fs,
        parser,
        root,
        registry,
        queries,
    }: UpdateVersionsArgs<
        '_,
        '_,
        '_,
        '_,
        '_,
        impl FileSystem,
        impl ModFileParser,
        impl Registry,
    >,
) -> Result<ModuleFile, TidyError> {
    let file = read_published(fs, parser, root)?;
    let main = module::new_version(&tidy_module_path(&file), "").map_err(|error| {
        TidyError::from(error).with_context(format!("{MODULE_FILE}: invalid module path: "))
    })?;
    let mut roots = Roots::from_file(&file)?;
    let updates = resolve_update_versions(ResolveUpdateVersionsArgs {
        registry,
        roots: &roots,
        main: &main,
        queries,
    })?;
    let mut by_path: BTreeMap<_, &Version> = BTreeMap::new();
    for update in &updates {
        if let Some(previous) = by_path.insert(update.path(), update)
            && previous.version() != update.version()
        {
            return Err(
                format!("conflicting version update requirements {previous} vs {update}").into(),
            );
        }
    }

    // A requested version can replace a root that the registry no longer has.
    roots.versions.retain(|root| {
        !by_path.contains_key(root.path())
            || !registry
                .mod_file(root)
                .is_err_and(|error| error.is_module_not_found())
    });
    let original = Requirements::new(&roots, &main, registry);
    let selected = original
        .graph()
        .map_err(|error| error.with_context("cannot determine module graph: "))?;
    let mut versions = build_list(selected, &main)?;
    versions.retain(|v| !by_path.contains_key(v.path()));
    versions.extend(by_path.into_values().cloned());
    versions.sort_by(Version::compare);
    roots.versions = versions;

    let requirements = Requirements::new(&roots, &main, registry);
    let selected = requirements
        .graph()
        .map_err(|error| error.with_context("cannot determine new module graph: "))?;
    for update in &updates {
        let actual = selected.get(update.path()).map_or("none", String::as_str);
        if actual != update.version() {
            return Err(format!(
                "other requirements prevent changing module {} to version {} (actual selected version: {actual})",
                update.path(),
                update.version()
            )
            .into());
        }
    }
    roots.versions = build_list(selected, &main)?;
    Ok(modfile_from_requirements(ModfileFromRequirementsArgs {
        base: &file,
        roots: &roots,
        versions: &BTreeMap::new(),
        defaults: &roots.defaults,
        replaces: None,
    }))
}

struct ResolveUpdateVersionsArgs<'a0, 'a1, 'a2, 'a3, Impl0: Registry> {
    registry: &'a0 Impl0,
    roots: &'a1 Roots,
    main: &'a2 Version,
    queries: &'a3 [String],
}

/// Ports Go's `modload.resolveUpdateVersions`, validating the requested versions.
fn resolve_update_versions(
    ResolveUpdateVersionsArgs {
        registry,
        roots,
        main,
        queries,
    }: ResolveUpdateVersionsArgs<'_, '_, '_, '_, impl Registry>,
) -> Result<Vec<Version>, TidyError> {
    let updates = queries
        .iter()
        .map(|query| {
            resolve_module_version(
                |path| registry.module_versions(path),
                Some(&roots.defaults),
                query,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    if updates.iter().any(|version| version.path() == main.path()) {
        return Err("cannot update version of main module".to_owned().into());
    }
    Ok(updates)
}

/// Ports Go's `modload.resolveModuleVersion`, using explicit defaults for bare queries.
pub fn resolve_module_version(
    list_versions: impl FnOnce(&str) -> Result<Vec<String>, TidyError>,
    defaults: Option<&BTreeMap<String, String>>,
    query: &str,
) -> Result<Version, TidyError> {
    if let Ok(version) = module::parse_version(query) {
        return Ok(version);
    }
    let (path, suffix) = query.split_once('@').unwrap_or_else(|| {
        let major = defaults
            .and_then(|defaults| defaults.get(query))
            .filter(|major| !major.is_empty());
        (query, major.map_or("latest", String::as_str))
    });
    if module::check_path_without_version(path).is_err() {
        return Err(TidyError::NoVersionsFound(format!(
            ": invalid module path in {}",
            go_quote(query, '"')
        )));
    }

    let prefix = if suffix == "latest" {
        String::new()
    } else if let Some(prefix) = suffix.strip_suffix(".latest") {
        if !semver::is_valid(prefix) {
            return Err(format!("invalid version specified {}", go_quote(suffix, '"')).into());
        }
        if semver::canonical(prefix) == prefix {
            return Err(format!(
                "cannot use .latest on canonical version {}",
                go_quote(suffix, '"')
            )
            .into());
        }
        // Go matches the .latest prefix literally, including across component boundaries.
        prefix.to_owned()
    } else {
        if !semver::is_valid(suffix) {
            return Err(format!(
                "{} does not specify a valid semantic version",
                go_quote(query, '"')
            )
            .into());
        }
        if !semver::build(suffix).is_empty() {
            return Err(format!("build version suffixes not supported ({query})").into());
        }
        format!("{suffix}.")
    };
    let mut versions = list_versions(path)?;
    versions.retain(|v| v.starts_with(&prefix));
    let chosen = latest_version(&versions)
        .ok_or_else(|| TidyError::NoVersionsFound(format!(" for module {query}")))?;
    Ok(module::new_version(path, chosen)?)
}

/// Ports Go's `ModuleGraph.BuildList` filtering in `modload.UpdateVersions`.
fn build_list(
    selected: &BTreeMap<String, String>,
    main: &Version,
) -> Result<Vec<Version>, TidyError> {
    selected
        .iter()
        .filter(|(path, version)| path.as_str() != main.path() && version.as_str() != "none")
        .map(|(path, version)| module::new_version(path, version).map_err(TidyError::from))
        .collect()
}
