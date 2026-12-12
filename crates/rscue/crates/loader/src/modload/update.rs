use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rscue_core::FileSystem;

use crate::modfile::{MODULE_FILE, ModFileParser, ModuleFile, tidy_module_path};
use crate::module::{self, Version, go_quote, parse_import_path};
use crate::semver;

use super::pkgload::{PackageLocation, ambiguous_import, find_package_locations, latest_version};
use super::requirements::{Requirements, Roots};
use super::tidy::{modfile_from_requirements, read_published};
use super::{Registry, TidyError};

/// Resolves a versioned command-line package independently of the working module.
pub(crate) fn resolve_absolute_package(
    fs: &impl FileSystem,
    package: &str,
    list_versions: impl Fn(&str) -> Result<Vec<String>, TidyError>,
    fetch: impl Fn(&Version, bool) -> Result<Option<PathBuf>, TidyError>,
) -> Result<(Version, PathBuf, PathBuf), TidyError> {
    if Path::new(package).is_absolute() {
        return Err(format!("{} is not a package path", go_quote(package, '"')).into());
    }
    let mut import = parse_import_path(package);
    let query = import.version;
    import.version = "";
    module::check_import_path(&import.to_string())?;

    let try_resolve = |cache_only| {
        let mut locations = find_package_locations(
            fs,
            import.path,
            |prefix| match resolve_module_version(&list_versions, None, &format!("{prefix}@{query}")) {
                Ok(version) => Ok(Some(version)),
                Err(TidyError::NoVersionsFound(_)) => Ok(None),
                Err(error) => Err(error),
            },
            |version| match fetch(version, cache_only) {
                Ok(root) => Ok(root.map(|root| (root, false))),
                Err(error) if error.is_module_not_found() => Ok(None),
                Err(error) => Err(error),
            },
        )?;
        if locations.len() > 1 {
            return Err(TidyError::from(ambiguous_import(
                package,
                locations.iter().map(PackageLocation::display_location),
            )));
        }
        Ok(locations.pop().map(|location| {
            let dir = location.root.join(&location.dirs[0]);
            (location.module, location.root, dir)
        }))
    };
    if semver::canonical(query) == query
        && let Some(location) = try_resolve(true)?
    {
        return Ok(location);
    }
    try_resolve(false)?.ok_or_else(|| format!("cannot find module providing package {package}").into())
}

/// Returns the published module file with the requested dependencies selected by MVS.
///
/// Queries take the form `module[@version]`. An omitted version uses an explicit
/// default major when present. Partial versions and `latest` prefer stable releases.
/// The caller is responsible for formatting and writing the returned file.
pub fn update_versions(
    fs: &impl FileSystem,
    parser: &impl ModFileParser,
    root: &Path,
    registry: &impl Registry,
    queries: &[String],
) -> Result<ModuleFile, TidyError> {
    let file = read_published(fs, parser, root)?;
    let main = module::new_version(&tidy_module_path(&file), "").map_err(|error| {
        TidyError::from(error).with_context(format!("{MODULE_FILE}: invalid module path: "))
    })?;
    let mut roots = Roots::from_file(&file)?;
    let updates = resolve_update_versions(registry, &roots, &main, queries)?;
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
    Ok(modfile_from_requirements(
        &file,
        &roots,
        &BTreeMap::new(),
        &roots.defaults,
        None,
    ))
}

fn resolve_update_versions(
    registry: &impl Registry,
    roots: &Roots,
    main: &Version,
    queries: &[String],
) -> Result<Vec<Version>, TidyError> {
    let updates = queries
        .iter()
        .map(|query| {
            resolve_module_version(|path| registry.module_versions(path), Some(&roots.defaults), query)
        })
        .collect::<Result<Vec<_>, _>>()?;
    if updates.iter().any(|version| version.path() == main.path()) {
        return Err("cannot update version of main module".to_owned().into());
    }
    Ok(updates)
}

/// Resolves one query, using explicit default majors for queries without a suffix.
pub(crate) fn resolve_module_version(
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
