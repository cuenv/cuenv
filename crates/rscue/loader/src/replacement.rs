//! Shared module replacement target parsing and resolution.

use std::collections::BTreeMap;
use std::path::PathBuf;

use rscue_core::rawarg;

use crate::modfile::{ModuleDep, ModuleFile, tidy_module_path};
use crate::module::{self, Version, go_quote};
use crate::semver;

/// Errors reported when resolving a module replacement directive.
#[derive(Clone, Debug, thiserror::Error)]
pub enum ReplacementError {
    #[error("invalid replacement module path {}: {source}", go_quote(.path, '"'))]
    /// The invalid path variant.
    InvalidPath {
        /// The path.
        path: String,
        #[source]
        /// The source.
        source: module::Error,
    },
    #[error(
        "invalid version {} in replacement {}",
        go_quote(.version, '"'),
        go_quote(.replacement, '"')
    )]
    /// The invalid version variant.
    InvalidVersion {
        /// The version.
        version: String,
        /// The replacement.
        replacement: String,
    },
    #[error(
        "replacement {} has no major version and no default major version is set for it",
        go_quote(.0, '"')
    )]
    /// The missing default major variant.
    MissingDefaultMajor(String),
    #[error(
        "replacement target {} must be listed as a dependency with a version",
        go_quote(.0, '"')
    )]
    /// The missing target version variant.
    MissingTargetVersion(String),
    #[error(transparent)]
    /// The module variant.
    Module(#[from] module::Error),
    #[error("invalid replace value for {path}: {source}")]
    /// The invalid directive variant.
    InvalidDirective {
        /// The path.
        path: String,
        #[source]
        /// The source.
        source: Box<Self>,
    },
}

impl ReplacementError {
    pub(crate) fn for_directive(self, path: &str) -> Self {
        Self::InvalidDirective {
            path: path.to_owned(),
            source: Box::new(self),
        }
    }
}

pub enum Replacement {
    Directory(PathBuf),
    Module(Version),
}

/// Ports Replacements.CanonicalImportPath using the reverse module replacement map.
pub fn canonical_import_path(
    reverse: &BTreeMap<String, String>,
    import: module::ImportPath<'_>,
) -> Option<String> {
    let prefixes = std::iter::successors(Some(import.path), |path| {
        path.rsplit_once('/').map(|(parent, _)| parent)
    });
    for prefix in prefixes {
        if let Some(original) = reverse.get(prefix) {
            let rewritten = format!("{original}{}", &import.path[prefix.len()..]);
            let rewritten = module::ImportPath {
                path: &rewritten,
                ..import
            };
            return Some(rewritten.canonical().to_string());
        }
    }
    None
}

pub enum Target<'a> {
    Directory(&'a str),
    Module { base: &'a str, version: &'a str },
}

/// Ports modpkgload.ReplaceTarget.
pub fn replace_target(value: &str) -> Result<Target<'_>, ReplacementError> {
    if value.starts_with(['.', '/']) || has_windows_volume(value) {
        return Ok(Target::Directory(value));
    }
    let (base, version, found) = module::split_package_version(value);
    if !found {
        module::check_path_without_version(value).map_err(|source| {
            ReplacementError::InvalidPath {
                path: value.to_owned(),
                source,
            }
        })?;
        return Ok(Target::Module {
            base: value,
            version: "",
        });
    }
    if !semver::is_major(version) && semver::canonical(version) != version {
        return Err(ReplacementError::InvalidVersion {
            version: version.to_owned(),
            replacement: value.to_owned(),
        });
    }
    Ok(Target::Module { base, version })
}

/// Checks for the drive, UNC, and device volumes recognized by CUE on every OS.
fn has_windows_volume(value: &str) -> bool {
    if value.as_bytes().get(1) == Some(&b':')
        || rawarg::take_escaped_byte(value).is_some_and(|(_, rest)| rest.starts_with(':'))
    {
        return true;
    }
    let Some(path) = value.strip_prefix('\\') else {
        return false;
    };
    let mut parts = path.split(['\\', '/']);
    match parts.next() {
        Some("") if !path.is_empty() => match parts.next() {
            Some("..") => return false,
            Some("." | "?") => {}
            _ => return parts.next() != Some(".."),
        },
        Some("??") => {}
        _ => return false,
    }
    match parts.next() {
        Some(part)
            if part.eq_ignore_ascii_case("UNC") || part.eq_ignore_ascii_case("GLOBALROOT") =>
        {
            parts.take(2).all(|part| part != "..")
        }
        part => part != Some(".."),
    }
}

pub fn directive(dep: &ModuleDep) -> Option<&str> {
    dep.replace_with.as_deref().filter(|s| !s.is_empty())
}

pub fn version(dep: &ModuleDep) -> Option<&str> {
    dep.v.as_deref().filter(|s| !s.is_empty())
}

/// Ports modfile.DefaultMajorVersions.
pub fn default_majors(file: &ModuleFile) -> BTreeMap<String, String> {
    let main = tidy_module_path(file);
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

/// Ports modpkgload.resolveReplacement.
pub fn resolve_replacement_with_defaults(
    file: &ModuleFile,
    defaults: &BTreeMap<String, String>,
    value: &str,
) -> Result<Replacement, ReplacementError> {
    let (base, requested) = match replace_target(value)? {
        Target::Directory(dir) => return Ok(Replacement::Directory(dir.into())),
        Target::Module { base, version } => (base, version),
    };
    let mut major = semver::major(requested);
    if major.is_empty() {
        major = defaults
            .get(base)
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ReplacementError::MissingDefaultMajor(value.to_owned()))?;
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
        .ok_or_else(|| ReplacementError::MissingTargetVersion(path.clone()))?;
    Ok(Replacement::Module(module::new_version(&path, selected)?))
}

pub fn resolve_replacement(
    main_file: &ModuleFile,
    module: &Version,
) -> Result<Option<Replacement>, ReplacementError> {
    main_file
        .dependency_for_major(module.path())
        .and_then(directive)
        .map(|value| {
            resolve_replacement_with_defaults(main_file, &default_majors(main_file), value)
                .map_err(|error| error.for_directive(module.path()))
        })
        .transpose()
}
