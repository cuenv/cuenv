//! Shared module replacement target parsing and resolution.

use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::modfile::{ModuleDep, ModuleFile, tidy_module_path};
use crate::module::{self, Version, go_quote};
use crate::semver;

/// Errors reported when resolving a module replacement directive.
#[derive(Clone, Debug, thiserror::Error)]
pub enum ReplacementError {
    #[error("invalid replacement module path {}: {source}", go_quote(.path, '"'))]
    InvalidPath {
        path: String,
        #[source]
        source: module::Error,
    },
    #[error(
        "invalid version {} in replacement {}",
        go_quote(.version, '"'),
        go_quote(.replacement, '"')
    )]
    InvalidVersion {
        version: String,
        replacement: String,
    },
    #[error(
        "replacement {} has no major version and no default major version is set for it",
        go_quote(.0, '"')
    )]
    MissingDefaultMajor(String),
    #[error(
        "replacement target {} must be listed as a dependency with a version",
        go_quote(.0, '"')
    )]
    MissingTargetVersion(String),
    #[error(transparent)]
    Module(#[from] module::Error),
    #[error("invalid replace value for {path}: {source}")]
    InvalidDirective {
        path: String,
        #[source]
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

pub(crate) enum Replacement {
    Directory(PathBuf),
    Module(Version),
}

/// Ports Replacements.CanonicalImportPath using the reverse module replacement map.
pub(crate) fn canonical_import_path(
    reverse: &BTreeMap<String, String>,
    import: module::ImportPath<'_>,
) -> Option<String> {
    let prefixes = std::iter::successors(Some(import.path), |path| {
        path.rsplit_once('/').map(|(parent, _)| parent)
    });
    for prefix in prefixes {
        if let Some(original) = reverse.get(prefix) {
            let rewritten = format!("{original}{}", &import.path[prefix.len()..]);
            let rewritten = module::ImportPath { path: &rewritten, ..import };
            return Some(rewritten.canonical().to_string());
        }
    }
    None
}

pub(crate) enum Target<'a> {
    Directory(&'a str),
    Module { base: &'a str, version: &'a str },
}

/// Ports modpkgload.ReplaceTarget.
pub(crate) fn replace_target(value: &str) -> Result<Target<'_>, ReplacementError> {
    let bytes = value.as_bytes();
    let has_drive =
        bytes.first().is_some_and(u8::is_ascii_alphabetic) && bytes.get(1) == Some(&b':');
    if value.starts_with(['.', '/']) || has_drive || value.starts_with("\\\\") {
        return Ok(Target::Directory(value));
    }
    let (base, version, found) = module::split_package_version(value);
    if !found {
        module::check_path_without_version(base).map_err(|source| {
            ReplacementError::InvalidPath {
                path: base.to_owned(),
                source,
            }
        })?;
    } else if !semver::is_major(version) && semver::canonical(version) != version {
        return Err(ReplacementError::InvalidVersion {
            version: version.to_owned(),
            replacement: value.to_owned(),
        });
    }
    Ok(Target::Module { base, version })
}

pub(crate) fn directive(dep: &ModuleDep) -> Option<&str> {
    dep.replace_with.as_deref().filter(|s| !s.is_empty())
}

pub(crate) fn version(dep: &ModuleDep) -> Option<&str> {
    dep.v.as_deref().filter(|s| !s.is_empty())
}

/// Ports modfile.DefaultMajorVersions.
pub(crate) fn default_majors(file: &ModuleFile) -> BTreeMap<String, String> {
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
pub(crate) fn resolve_replacement_with_defaults(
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

pub(crate) fn resolve_replacement(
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
