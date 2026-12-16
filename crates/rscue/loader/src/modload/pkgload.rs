//! Package lookup for module tidy and standalone versioned package targets.

use std::collections::{BTreeSet, VecDeque};
use std::fmt::Write;
use std::path::{Path, PathBuf};

use rscue_core::{FileSystem, VfsErrorKind};
use rustc_hash::FxHashSet;

use crate::error::LoaderError;
use crate::mod_registry::wrap_module_error;
use crate::modfile::MODULE_FILE;
use crate::module::{
    ImportPath, Version, check_import_path, go_quote, new_version, parse_import_path,
    path_ancestors,
};
use crate::semver;

use super::imports::package_imports;
use super::{Registry, TidyError, read_error};
use crate::modload::imports::PackageImportsArgs;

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

pub(super) struct PackageLoader<'a, F, R, P> {
    pub(super) fs: &'a F,
    pub(super) main: &'a Version,
    pub(super) root: &'a Path,
    pub(super) registry: &'a R,
    pub(super) replacements: &'a P,
}

/// Ports Go's modpkgload.PackageLoc with directories relative to the module root.
pub(super) struct PackageLocation {
    pub(super) module: Version,
    pub(super) root: PathBuf,
    pub(super) dirs: Vec<PathBuf>,
}

struct PackageLoaderFindPackageLocationsArgs<'a0, 'a1, 'a2, Impl0: PackageRequirements> {
    requirements: &'a0 Impl0,
    import: &'a1 str,
    importing: Option<&'a2 Version>,
    full_graph: bool,
}

impl<F: FileSystem, R: Registry, P: PackageReplacements> PackageLoader<'_, F, R, P> {
    /// Ports Go's modpkgload.LoadPackages and Packages.buildStacks in breadth-first order.
    pub(super) fn load_packages(
        &self,
        requirements: &impl PackageRequirements,
        paths: &[String],
    ) -> Vec<Package> {
        let mut pending = VecDeque::from(paths.to_vec());
        let mut seen = FxHashSet::default();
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
            self.load(requirements, &mut package, &mut pending);
            packages.push(package);
        }
        packages
    }

    /// Ports Go's modpkgload.Packages.load.
    fn load(
        &self,
        requirements: &impl PackageRequirements,
        package: &mut Package,
        pending: &mut VecDeque<String>,
    ) {
        if is_stdlib_package(&package.path) {
            return;
        }
        let location = match self.import_from_modules(requirements, &package.path, None) {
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
            match package_imports(PackageImportsArgs {
                fs: self.fs,
                root: &location.root,
                dir,
                qualifier,
                external,
            }) {
                Ok(files) => {
                    if let Some(paths) = files.imports {
                        found = true;
                        imports.extend(paths);
                    }
                    excluded += files.excluded;
                }
                Err(error) => {
                    package.error = Some(error.with_context("cannot get imports: ").into());
                    return;
                }
            }
        }
        if !found {
            package.error =
                Some(TidyError::from(missing_package_files(qualifier, excluded)).into());
            return;
        }

        for import in imports {
            let mut import = self
                .replacements
                .canonical_import_path(&location.module, &import);
            let mut parts = parse_import_path(&import);
            if external && parts.version.is_empty() {
                // External imports use their importing module's defaults.
                match self.import_from_modules(requirements, &import, Some(&location.module)) {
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
    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn import_from_modules(
        &self,
        requirements: &impl PackageRequirements,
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
        check_import_path(import).map_err(TidyError::from)?;

        let locals = self.find_local_package(parts.path)?;
        let mut locations: Vec<_> = locals.into_iter().collect();
        locations.extend(
            self.find_package_locations(PackageLoaderFindPackageLocationsArgs {
                requirements,
                import,
                importing,
                full_graph: false,
            })?,
        );
        if locations.is_empty() {
            requirements
                .load_graph()
                .map_err(|error| error.with_context("cannot expand module graph: "))?;
            locations = self.find_package_locations(PackageLoaderFindPackageLocationsArgs {
                requirements,
                import,
                importing,
                full_graph: true,
            })?;
        }
        match locations.len() {
            0 => Err(PackageError::Missing),
            1 => Ok(locations.pop().expect("one package location")),
            _ => Err(TidyError::from(ambiguous_import(
                import,
                locations
                    .iter()
                    .rev()
                    .map(PackageLocation::display_location),
            ))
            .into()),
        }
    }

    fn find_package_locations(
        &self,
        PackageLoaderFindPackageLocationsArgs {
            requirements,
            import,
            importing,
            full_graph,
        }: PackageLoaderFindPackageLocationsArgs<'_, '_, '_, impl PackageRequirements>,
    ) -> Result<Vec<PackageLocation>, TidyError> {
        let lookup = SelectedPackageLookup {
            loader: self,
            requirements,
            importing,
            full_graph,
        };
        find_package_locations(FindPackageLocationsArgs {
            fs: self.fs,
            import: parse_import_path(import),
            lookup: &lookup,
            mode: FetchMode::AllowDownload,
        })
    }

    /// Ports Go's modpkgload.Packages.findLocalPackage.
    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn find_local_package(&self, path: &str) -> Result<Option<PackageLocation>, TidyError> {
        let mut dirs = Vec::new();
        for root in ["cue.mod/gen", "cue.mod/usr", "cue.mod/pkg"] {
            let dir = Path::new(root).join(path);
            if is_dir_with_cue_files(self.fs, self.root, &dir)? {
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
        let root = self.registry.fetch(module)?;
        Ok((root, self.replacements.is_directory(module.path())))
    }
}

#[derive(Clone, Copy)]
pub enum FetchMode {
    CacheOnly,
    AllowDownload,
}

/// Selects candidate modules and locates their sources for package lookup.
pub trait PackageLookup {
    fn version_for_module(&self, prefix: &str, query: &str) -> Result<Option<Version>, TidyError>;
    fn fetch(
        &self,
        module: &Version,
        mode: FetchMode,
    ) -> Result<Option<(PathBuf, bool)>, TidyError>;
}

struct SelectedPackageLookup<'a, L, Q> {
    loader: &'a L,
    requirements: &'a Q,
    importing: Option<&'a Version>,
    full_graph: bool,
}

impl<F: FileSystem, R: Registry, P: PackageReplacements, Q: PackageRequirements> PackageLookup
    for SelectedPackageLookup<'_, PackageLoader<'_, F, R, P>, Q>
{
    fn version_for_module(&self, prefix: &str, query: &str) -> Result<Option<Version>, TidyError> {
        let dependency_major;
        let major = if !query.is_empty() {
            query
        } else if let Some(importing) = self.importing {
            dependency_major = self
                .requirements
                .dependency_default_major(importing, prefix)?;
            let Some(major) = dependency_major.as_deref() else {
                return Ok(None);
            };
            major
        } else {
            let DefaultMajor::Selected(major) = self.requirements.default_major(prefix) else {
                return Ok(None);
            };
            major
        };
        if major.is_empty() {
            return Ok(None);
        }
        let path = format!("{prefix}@{major}");
        let version = if self.full_graph {
            self.requirements.selected(&path)?
        } else {
            self.requirements.root_selected(&path)
        };
        let Some(version) = version.filter(|version| *version != "none") else {
            return Ok(None);
        };
        // Some valid import paths cannot be module paths.
        Ok(new_version(&path, version).ok())
    }

    fn fetch(
        &self,
        module: &Version,
        _mode: FetchMode,
    ) -> Result<Option<(PathBuf, bool)>, TidyError> {
        self.loader.fetch(module).map(Some)
    }
}

/// Ports Go's `modload.ResolveAbsolutePackage`, independently of the working module.
pub fn resolve_absolute_package(
    fs: &impl FileSystem,
    package: &str,
    lookup: &impl PackageLookup,
) -> Result<(Version, PathBuf, PathBuf), TidyError> {
    if Path::new(package).is_absolute() {
        return Err(format!("{} is not a package path", go_quote(package, '"')).into());
    }
    let import = parse_import_path(package);
    let unversioned = ImportPath {
        version: "",
        ..import
    };
    check_import_path(&unversioned.to_string())?;

    let try_resolve = |mode| {
        let mut locations = find_package_locations(FindPackageLocationsArgs {
            fs,
            import,
            lookup,
            mode,
        })?;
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
    if semver::canonical(import.version) == import.version
        && let Some(location) = try_resolve(FetchMode::CacheOnly)?
    {
        return Ok(location);
    }
    try_resolve(FetchMode::AllowDownload)?
        .ok_or_else(|| format!("cannot find module providing package {package}").into())
}

struct FindPackageLocationsArgs<'a0, 'a1, 'a2, Impl0: FileSystem, Impl1: PackageLookup> {
    fs: &'a0 Impl0,
    import: ImportPath<'a1>,
    lookup: &'a2 Impl1,
    mode: FetchMode,
}

/// Ports Go's modpkgload.FindPackageLocations.
fn find_package_locations(
    FindPackageLocationsArgs {
        fs,
        import,
        lookup,
        mode,
    }: FindPackageLocationsArgs<'_, '_, '_, impl FileSystem, impl PackageLookup>,
) -> Result<Vec<PackageLocation>, TidyError> {
    let path = import.path;
    let mut locations = Vec::new();
    for prefix in path_ancestors(path) {
        let Some(module) = lookup.version_for_module(prefix, import.version)? else {
            continue;
        };
        let Some((root, local)) = lookup
            .fetch(&module, mode)
            .map_err(|error| wrap_module_error("cannot fetch", &module, error))?
        else {
            continue;
        };
        let dir = PathBuf::from(path[prefix.len()..].trim_start_matches('/'));
        if loc_in_module(LocInModuleArgs {
            fs,
            root: &root,
            dir: &dir,
            local,
        })
        .map_err(|error| error.with_context("cannot find package: "))?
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

struct LocInModuleArgs<'a0, 'a1, 'a2, Impl0: FileSystem> {
    fs: &'a0 Impl0,
    root: &'a1 Path,
    dir: &'a2 Path,
    local: bool,
}

/// Ports Go's modpkgload.locInModule after computing the path suffix.
fn loc_in_module(
    LocInModuleArgs {
        fs,
        root,
        dir,
        local,
    }: LocInModuleArgs<'_, '_, '_, impl FileSystem>,
) -> Result<bool, TidyError> {
    if local
        && dir
            .ancestors()
            .take_while(|path| !path.as_os_str().is_empty())
            .any(|path| fs.exists(&root.join(path).join(MODULE_FILE)))
    {
        return Ok(false);
    }
    is_dir_with_cue_files(fs, root, dir)
}

/// Ports Go's modpkgload.isDirWithCUEFiles, including regular-file symlinks.
fn is_dir_with_cue_files(fs: &impl FileSystem, root: &Path, dir: &Path) -> Result<bool, TidyError> {
    let path = root.join(dir);
    let entries = match fs.read_dir(&path) {
        Ok(entries) => entries,
        Err(error)
            if matches!(
                error.kind,
                VfsErrorKind::NotFound | VfsErrorKind::NotADirectory
            ) =>
        {
            return Ok(false);
        }
        Err(error) => return Err(read_error(&relative_dir(dir), error)),
    };
    Ok(entries.iter().any(|entry| {
        std::path::Path::new(&entry.file_name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cue"))
            && (entry.is_file || (!entry.is_dir && fs.is_regular_file(&entry.path)))
    }))
}

impl PackageLocation {
    pub(super) fn display_location(&self) -> (&Version, &Path) {
        (&self.module, &self.dirs[0])
    }
}

/// Ports Go's `modpkgload.Packages.load` diagnostic for a missing package qualifier match.
pub fn missing_package_files(qualifier: &str, excluded: usize) -> String {
    let mut reason = format!(
        "no files in package directory with package name {}",
        go_quote(qualifier, '"')
    );
    if excluded != 0 {
        let _ = write!(reason, " ({excluded} files were excluded)");
    }
    reason
}

/// Ports Go's modpkgload.AmbiguousImportError.Error.
pub fn ambiguous_import<'a>(
    import: &str,
    locations: impl Iterator<Item = (&'a Version, &'a Path)>,
) -> LoaderError {
    LoaderError::AmbiguousImport {
        import_path: import.to_owned(),
        candidates: locations
            .map(|(module, dir)| {
                let path = module.path();
                let version = module.version();
                let dir = relative_dir(dir);
                if version.is_empty() {
                    format!("{path} ({dir})")
                } else {
                    format!("{path} {version} ({dir})")
                }
            })
            .collect(),
    }
}

fn relative_dir(dir: &Path) -> std::borrow::Cow<'_, str> {
    if dir.as_os_str().is_empty() {
        ".".into()
    } else {
        dir.to_string_lossy()
    }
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
                candidates.push(new_version(prefix, version)?);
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
pub fn latest_version(versions: &[String]) -> Option<&str> {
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
