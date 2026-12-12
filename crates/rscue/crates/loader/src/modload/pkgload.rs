//! Package lookup and dependency discovery for module tidy.

use std::collections::{BTreeSet, HashSet, VecDeque};
use std::fmt::Write;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::module::{Version, check_import_path, go_quote, new_version, parse_import_path};
use crate::semver;

use super::imports::package_imports;
use super::registry::wrap_module_error;
use super::{Registry, TidyError, read_error};

/// Ports the states of Go's modrequirements.MajorVersionDefaultStatus.
pub(super) enum DefaultMajor<'a> {
    None,
    Ambiguous,
    Selected(&'a str),
}

/// Supplies the Go modrequirements selections used by package loading.
pub(super) trait PackageRequirements {
    fn root_selected(&self, path: &str) -> Option<&str>;
    fn load_graph(&self) -> Result<(), TidyError>;
    fn selected(&self, path: &str) -> Result<Option<&str>, TidyError>;
    fn default_major(&self, prefix: &str) -> DefaultMajor<'_>;
    fn dependency_default_major(
        &self,
        importing: &Version,
        prefix: &str,
    ) -> Result<Option<String>, TidyError>;
}

/// Supplies the Go modpkgload.Replacements information used by package loading.
pub(super) trait PackageReplacements {
    fn is_directory(&self, path: &str) -> bool;
    fn canonical_import_path(&self, provider: &Version, path: &str) -> String;
}

impl PackageReplacements for () {
    fn is_directory(&self, _path: &str) -> bool {
        false
    }

    fn canonical_import_path(&self, _provider: &Version, path: &str) -> String {
        path.to_owned()
    }
}

/// Ports the fields of Go's modpkgload.Package used during tidy.
pub(super) struct Package {
    pub(super) path: String,
    pub(super) module: Option<Version>,
    pub(super) error: Option<PackageError>,
}

/// Distinguishes Go's modpkgload.ImportMissingError from other loading errors.
pub(super) enum PackageError {
    Missing,
    Other(TidyError),
}

impl From<TidyError> for PackageError {
    fn from(error: TidyError) -> Self {
        Self::Other(error)
    }
}

/// Ports Go's modpkgload.LoadPackages and Packages.buildStacks in breadth-first order.
pub(super) fn load_packages(
    main: &Version,
    root: &Path,
    reg: &impl Registry,
    requirements: &impl PackageRequirements,
    replacements: &impl PackageReplacements,
    paths: &[String],
) -> Vec<Package> {
    let loader = PackageLoader {
        main,
        root,
        reg,
        requirements,
        replacements,
    };
    let mut pending = VecDeque::from(paths.to_vec());
    let mut seen = HashSet::new();
    let mut packages = Vec::new();
    while let Some(path) = pending.pop_front() {
        if !seen.insert(path.clone()) {
            continue;
        }
        let mut package = Package {
            path,
            module: None,
            error: None,
        };
        loader.load(&mut package, &mut pending);
        packages.push(package);
    }
    packages
}

struct PackageLoader<'a, R, Q, P> {
    main: &'a Version,
    root: &'a Path,
    reg: &'a R,
    requirements: &'a Q,
    replacements: &'a P,
}

/// Ports Go's modpkgload.PackageLoc with directories relative to the module root.
struct PackageLocation {
    module: Version,
    root: PathBuf,
    dirs: Vec<PathBuf>,
}

impl<R: Registry, Q: PackageRequirements, P: PackageReplacements> PackageLoader<'_, R, Q, P> {
    /// Ports Go's modpkgload.Packages.load.
    fn load(&self, package: &mut Package, pending: &mut VecDeque<String>) {
        if is_stdlib_package(&package.path) {
            return;
        }
        let location = match self.import_from_modules(&package.path, None) {
            Ok(location) => location,
            Err(error) => {
                package.error = Some(error);
                return;
            }
        };
        package.module = Some(location.module.clone());
        let qualifier = parse_import_path(&package.path).qualifier;
        if qualifier.is_empty() {
            // A path without an implied qualifier still contributes its module.
            return;
        }
        if qualifier == "_" {
            package.error = Some(
                TidyError::from(format!(
                    "_ is not a valid import path qualifier in {}",
                    go_quote(&package.path, '"')
                ))
                .into(),
            );
            return;
        }

        let external = location.module != *self.main;
        let mut imports = BTreeSet::new();
        let mut found = false;
        let mut excluded = 0;
        for dir in &location.dirs {
            match package_imports(&location.root, dir, qualifier, external) {
                Ok(files) => {
                    if let Some(paths) = files.imports {
                        found = true;
                        imports.extend(paths);
                    }
                    excluded += files.excluded;
                }
                Err(error) => {
                    package.error =
                        Some(TidyError::from(format!("cannot get imports: {error}")).into());
                    return;
                }
            }
        }
        if !found {
            let mut reason = format!(
                "no files in package directory with package name {}",
                go_quote(qualifier, '"')
            );
            if excluded != 0 {
                let _ = write!(reason, " ({excluded} files were excluded)");
            }
            package.error = Some(TidyError::from(reason).into());
            return;
        }

        for import in imports {
            let mut import = self
                .replacements
                .canonical_import_path(&location.module, &import);
            let mut parts = parse_import_path(&import);
            if external && parts.version.is_empty() {
                // External imports use their importing module's defaults.
                match self.import_from_modules(&import, Some(&location.module)) {
                    Ok(provider) => {
                        parts.version = semver::major(provider.module.version());
                        import = parts.canonical().to_string();
                    }
                    Err(PackageError::Missing) => {}
                    Err(error) => package.error = Some(error),
                }
            }
            pending.push_back(import);
        }
    }

    /// Ports Go's modpkgload.Packages.importFromModules.
    fn import_from_modules(
        &self,
        import: &str,
        importing: Option<&Version>,
    ) -> Result<PackageLocation, PackageError> {
        let parts = parse_import_path(import);
        if Path::new(parts.path).is_absolute() || parts.path.starts_with('/') {
            return Err(TidyError::from(format!(
                "{} is not a package path",
                go_quote(import, '"')
            ))
            .into());
        }
        check_import_path(import).map_err(|error| TidyError::from(error.to_string()))?;

        let locals = self.find_local_package(parts.path)?;
        let mut locations: Vec<_> = locals.into_iter().collect();
        locations.extend(self.find_package_locations(import, importing, false)?);
        if locations.is_empty() {
            self.requirements
                .load_graph()
                .map_err(|error| TidyError::from(format!("cannot expand module graph: {error}")))?;
            locations = self.find_package_locations(import, importing, true)?;
        }
        match locations.len() {
            0 => Err(PackageError::Missing),
            1 => Ok(locations.pop().expect("one package location")),
            _ => Err(TidyError::from(ambiguous_import(import, locations)).into()),
        }
    }

    /// Ports Go's modpkgload.FindPackageLocations.
    fn find_package_locations(
        &self,
        import: &str,
        importing: Option<&Version>,
        full_graph: bool,
    ) -> Result<Vec<PackageLocation>, TidyError> {
        let parts = parse_import_path(import);
        let mut locations = Vec::new();
        for prefix in path_ancestors(parts.path) {
            let dependency_major;
            let major = if !parts.version.is_empty() {
                parts.version
            } else if let Some(importing) = importing {
                dependency_major = self
                    .requirements
                    .dependency_default_major(importing, prefix)?;
                let Some(major) = dependency_major.as_deref() else {
                    continue;
                };
                major
            } else {
                let DefaultMajor::Selected(major) = self.requirements.default_major(prefix) else {
                    continue;
                };
                major
            };
            if major.is_empty() {
                continue;
            }
            let path = format!("{prefix}@{major}");
            let version = if full_graph {
                self.requirements.selected(&path)?
            } else {
                self.requirements.root_selected(&path)
            };
            let Some(version) = version.filter(|version| *version != "none") else {
                continue;
            };
            let Ok(module) = new_version(&path, version) else {
                // Some valid import paths cannot be module paths.
                continue;
            };
            let (root, local) = self.fetch(&module)?;
            let suffix = parts.path[prefix.len()..].trim_start_matches('/');
            let dir = PathBuf::from(suffix);
            if loc_in_module(&root, &dir, local)
                .map_err(|error| TidyError::from(format!("cannot find package: {error}")))?
            {
                locations.push(PackageLocation {
                    module,
                    root,
                    dirs: vec![dir],
                });
            }
        }
        Ok(locations)
    }

    /// Ports Go's modpkgload.Packages.findLocalPackage.
    fn find_local_package(&self, path: &str) -> Result<Option<PackageLocation>, TidyError> {
        let mut dirs = Vec::new();
        for root in ["cue.mod/gen", "cue.mod/usr", "cue.mod/pkg"] {
            let dir = Path::new(root).join(path);
            if is_dir_with_cue_files(self.root, &dir)? {
                dirs.push(dir);
            }
        }
        Ok((!dirs.is_empty()).then(|| PackageLocation {
            module: new_version("local", "").expect("valid local module"),
            root: self.root.to_owned(),
            dirs,
        }))
    }

    /// Ports Go's modpkgload.Packages.fetch.
    fn fetch(&self, module: &Version) -> Result<(PathBuf, bool), TidyError> {
        if module == self.main {
            return Ok((self.root.to_owned(), true));
        }
        let root = self
            .reg
            .fetch(module)
            .map_err(|error| wrap_module_error("cannot fetch", module, error))?;
        Ok((root, self.replacements.is_directory(module.path())))
    }
}

/// Ports Go's modpkgload.locInModule after computing the path suffix.
fn loc_in_module(root: &Path, dir: &Path, local: bool) -> Result<bool, TidyError> {
    if local
        && dir
            .ancestors()
            .take_while(|path| !path.as_os_str().is_empty())
            .any(|path| {
                root.join(path)
                    .join("cue.mod/module.cue")
                    .metadata()
                    .is_ok()
            })
    {
        return Ok(false);
    }
    is_dir_with_cue_files(root, dir)
}

/// Ports Go's modpkgload.isDirWithCUEFiles, including regular-file symlinks.
fn is_dir_with_cue_files(root: &Path, dir: &Path) -> Result<bool, TidyError> {
    let entries = match fs::read_dir(root.join(dir)) {
        Ok(entries) => entries,
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(false);
        }
        Err(error) => {
            return Err(TidyError::from(read_error(&relative_dir(dir), &error)));
        }
    };
    for entry in entries {
        let entry = entry.map_err(|error| TidyError::from(error.to_string()))?;
        if !entry.file_name().to_string_lossy().ends_with(".cue") {
            continue;
        }
        let file_type = entry
            .file_type()
            .map_err(|error| TidyError::from(error.to_string()))?;
        if file_type.is_file()
            || (file_type.is_symlink() && entry.path().metadata().is_ok_and(|info| info.is_file()))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Ports Go's modpkgload.AmbiguousImportError.Error.
fn ambiguous_import(import: &str, locations: Vec<PackageLocation>) -> String {
    let mut message = format!("ambiguous import: found package {import} in multiple locations:");
    for location in locations.into_iter().rev() {
        let _ = write!(message, "\n\t{}", location.module.path());
        if !location.module.version().is_empty() {
            let _ = write!(message, " {}", location.module.version());
        }
        let _ = write!(message, " ({})", relative_dir(&location.dirs[0]));
    }
    message
}

fn relative_dir(dir: &Path) -> std::borrow::Cow<'_, str> {
    if dir.as_os_str().is_empty() {
        ".".into()
    } else {
        dir.to_string_lossy()
    }
}

/// Ports Go's modpkgload.pathAncestors.
fn path_ancestors(path: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(path), |path| {
        path.rsplit_once('/').map(|(parent, _)| parent)
    })
}

/// Ports Go's modpkgload.IsStdlibPackage.
fn is_stdlib_package(path: &str) -> bool {
    !path.split('/').next().unwrap_or_default().contains('.')
}

/// Ports Go's modload.queryImport and queryLatestModules.
pub(super) fn query_import(
    path: &str,
    reg: &impl Registry,
    requirements: &impl PackageRequirements,
) -> Result<(Vec<Version>, bool), TidyError> {
    let parts = parse_import_path(path);
    let mut candidates = Vec::new();
    if !is_stdlib_package(path) {
        for prefix in path_ancestors(parts.path) {
            let major = if parts.version.is_empty() {
                match requirements.default_major(prefix) {
                    DefaultMajor::Ambiguous => continue,
                    DefaultMajor::None => "",
                    DefaultMajor::Selected(major) => major,
                }
            } else {
                parts.version
            };
            let module = if major.is_empty() {
                prefix.to_owned()
            } else {
                let path = format!("{prefix}@{major}");
                if requirements.root_selected(&path).is_some() {
                    continue;
                }
                path
            };
            let versions = reg.module_versions(&module)?;
            if let Some(version) = latest_version(&versions) {
                candidates.push(
                    new_version(prefix, version)
                        .map_err(|error| TidyError::from(error.to_string()))?,
                );
            }
        }
    }
    if candidates.is_empty() {
        return Err(TidyError::from(format!(
            "cannot find module providing package {path}"
        )));
    }
    Ok((candidates, parts.version.is_empty()))
}

/// Ports Go's modload.LatestVersion, preferring stable versions when available.
fn latest_version(versions: &[String]) -> Option<&str> {
    // max_by picks the last tied element; Go keeps the first version.
    versions
        .iter()
        .rev()
        .map(String::as_str)
        .max_by(|left, right| {
            semver::prerelease(left)
                .is_empty()
                .cmp(&semver::prerelease(right).is_empty())
                .then_with(|| semver::compare(left, right))
        })
}
