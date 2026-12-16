//! Trait-driven CUE module registry and package loader with ancestor directory
//! inheritance, `cue.mod/{pkg,usr,gen}` resolution, local cache + OCI registry
//! fallback, and optional `rayon` parallel loading.

use std::borrow::Cow;
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{Display, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use rayon::prelude::*;
use rscue_core::{
    DiagnosticSink, FileId, FileSystem, OsFileSystem, SourceFile, SourceMap, VfsErrorKind,
    WildcardScanOptions, rawarg,
};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::cache::CueCacheLayout;
use crate::error::{LoaderError, diagnostic_filename};
use crate::filter::{
    BuildDecision, BuildFilter, BuildFilterContext, BuildOptions, DefaultBuildFilter, ExcludeReason,
};
use crate::import_path::{
    ImportPath, clean_path, is_local_relative_path, join_slash_subpath, resolve_path, semver_major,
};
use crate::mod_registry::{CacheRegistry, Registry, wrap_module_error};
use crate::modfile::{
    CueModFileParser, LOCAL_MODULE_FILE, MODULE_FILE, ModFileError, ModFileParser, ModuleFile,
    tidy_module_path, validate_strict,
};
use crate::modload::{
    FetchMode, PackageLookup, ambiguous_import, missing_package_files, resolve_absolute_package,
    resolve_module_version,
};
use crate::modload_error::{TidyError, concise, read_error};
use crate::module::{
    ImportPath as ModuleImportPath, Version, check_import_path, go_quote, new_version,
    parse_import_path,
};
use crate::registry::{OciRegistryClient, OfflineRegistryClient, UreqOciRegistryClient};
use crate::replacement::{
    Replacement, canonical_import_path, default_majors, directive, resolve_replacement,
    resolve_replacement_with_defaults, version as dependency_version,
};
use crate::scanner::{FastHeaderScanner, HeaderScanner, ScannedFileHeader};
use crate::semver;

/// Module cache key: directory and optional module version.
type ModuleCacheKey = (PathBuf, Option<String>);

const NO_MODULE_IMPORTS: &str =
    "imports are unavailable because there is no cue.mod/module.cue file";
const MODULE_PROVIDING_PACKAGE: &str = "cannot find module providing package";
const INSIDE_CUE_MOD: &str = "cannot load packages inside the cue.mod directory";

/// Minimum number of candidate files before header scanning uses `rayon`.
const PARALLEL_SCAN_MIN_FILES: usize = 64;

/// Maximum recursion depth at which wildcard directory walks still spawn per-directory `rayon` tasks.
const PARALLEL_WALK_MAX_DEPTH: usize = 5;

/// Options controlling package loading and dependency resolution.
#[derive(Clone, Debug)]
pub struct LoadOptions {
    /// Build tag, test, tool, and `@if` filtering configuration.
    pub build: BuildOptions,
    /// Enable parallel file reading and header scanning via `rayon`.
    pub parallel: bool,
    /// Skip resolving non-stdlib external imports (useful for header/single-package inspection).
    pub skip_imports: bool,
    /// Optional explicit CUE module cache roots (overrides env discovery when non-empty).
    pub cache_roots: Vec<CueCacheLayout>,
    /// Optional writable cache root where OCI downloads are extracted.
    pub writable_cache: Option<CueCacheLayout>,
    /// Skip well-known dependency/build directories (`node_modules`, Cargo/Maven `target`,
    /// Zig `zig-out`/`zig-cache`) during recursive (`...`) wildcard walks.
    pub prune_build_dirs: bool,
}

impl Default for LoadOptions {
    fn default() -> Self {
        Self {
            build: BuildOptions::default(),
            parallel: true,
            skip_imports: false,
            cache_roots: Vec::new(),
            writable_cache: None,
            prune_build_dirs: true,
        }
    }
}

/// Discovered CUE module context (`cue.mod/module.cue` + root directory).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleContext {
    /// Directory containing `cue.mod`.
    pub root: PathBuf,
    /// Parsed `cue.mod/module.cue` (with the main module's local overlay applied),
    /// or `None` if a legacy `cue.mod` exists without `module.cue`.
    pub mod_file: Option<ModuleFile>,
    /// Selected version for an external dependency, empty for replace-only dependencies.
    /// `None` identifies the main module.
    pub version: Option<String>,
    /// Reverse replacement paths, shared by the main module and replaced dependencies.
    pub replacement_imports: Option<Arc<BTreeMap<String, String>>>,
}

fn canonicalize_replaced_import<'a>(
    from_module: Option<&ModuleContext>,
    path: &'a ImportPath,
) -> Cow<'a, ImportPath> {
    let Some(reverse) = from_module
        .filter(|ctx| ctx.version.is_some())
        .and_then(|ctx| ctx.replacement_imports.as_deref())
    else {
        return Cow::Borrowed(path);
    };
    match canonical_import_path(reverse, parse_import_path(&path.to_string())) {
        Some(rewritten) => Cow::Owned(ImportPath::from(parse_import_path(&rewritten))),
        None => Cow::Borrowed(path),
    }
}

/// Destination resolved by [`ModuleRegistry::resolve_import`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedImportTarget {
    /// Built-in standard library import (handled by `rscue-stdlib`).
    Stdlib(ImportPath),
    /// Package located on the filesystem (main module, `cue.mod/{gen,usr,pkg}`, or cached/fetched module).
    Package {
        /// `(ancestor_root_bound, target_dir)` pairs.
        /// For `cue.mod/{gen,usr,pkg}`, multiple pairs may exist; otherwise 1 pair.
        dirs: Vec<(PathBuf, PathBuf)>,
        /// Owning module of this target package (used to resolve its transitive imports).
        module_ctx: Option<Box<ModuleContext>>,
        /// Whether this package belongs to the user's main module.
        in_main_module: bool,
        /// Canonical versioned import key if resolved via an external dependency.
        resolved_module_version: Option<String>,
    },
}

/// Arguments for [`resolve_import`].
pub struct ModuleRegistryResolveImportArgs<'a0, 'a1, 'a2, 'a3> {
    /// The `main_module` argument.
    pub main_module: Option<&'a0 ModuleContext>,
    /// The `from_module` argument.
    pub from_module: Option<&'a1 ModuleContext>,
    /// The `import_path` argument.
    pub import_path: &'a2 ImportPath,
    /// The `options` argument.
    pub options: &'a3 LoadOptions,
}

/// Trait resolving module boundaries (`cue.mod`) and external/local import paths.
pub trait ModuleRegistry {
    /// Walks upward from `start_dir` to find the nearest enclosing `cue.mod`.
    ///
    /// # Errors
    ///
    /// Returns an error if find module root fails.
    fn find_module_root(&self, start_dir: &Path) -> Result<Option<ModuleContext>, LoaderError>;

    /// Resolves `import_path` from the perspective of `from_module` (and optional `main_module`).
    ///
    /// # Errors
    ///
    /// Returns an error if resolve import fails.
    fn resolve_import(
        &mut self,
        args: ModuleRegistryResolveImportArgs<'_, '_, '_, '_>,
    ) -> Result<ResolvedImportTarget, LoaderError>;
}

/// A single loaded `.cue` file registered in a [`SourceMap`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedFile {
    /// The file id.
    pub file_id: FileId,
    /// The path.
    pub path: PathBuf,
    /// The header.
    pub header: ScannedFileHeader,
}

/// Record of a file skipped/ignored during package loading.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IgnoredFile {
    /// The path.
    pub path: PathBuf,
    /// The reason.
    pub reason: ExcludeReason,
}

/// A loaded CUE package instance (including inherited ancestor files).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedPackage {
    /// Canonical import path (or display path for local/standalone packages).
    pub import_path: String,
    /// Declared package name (`None` for anonymous standalone files).
    pub package_name: Option<String>,
    /// Primary directory of this package (or working dir for explicit file lists).
    pub dir: PathBuf,
    /// Enclosing module root directory, if inside a module.
    pub module_root: Option<PathBuf>,
    /// Enclosing module path (`module` field), if declared.
    pub module_path: Option<String>,
    /// Resolved concrete module version (e.g. `"v0.86.0"`) for external dependencies.
    pub module_version: Option<String>,
    /// Ordered `.cue` files belonging to this package (parent-first, lexical within dir).
    pub files: Vec<LoadedFile>,
    /// Files skipped due to `.` / `_` / `_test.cue` / `@if(...)` / `@ignore()`.
    pub ignored_files: Vec<IgnoredFile>,
    /// Non-`.cue` files observed in the target directory.
    pub orphaned_files: Vec<PathBuf>,
    /// Standard library import paths referenced by files in this package.
    pub stdlib_imports: Vec<String>,
    /// Canonical keys of non-stdlib packages imported by this package.
    pub package_imports: Vec<String>,
    /// Mapping from raw import path written in source to resolved canonical key.
    pub resolved_import_map: BTreeMap<String, String>,
}

/// Complete result of loading one or more root targets plus all transitive dependencies.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoadResult {
    /// Indices into `packages` identifying the root packages directly requested.
    pub roots: Vec<usize>,
    /// All loaded packages (roots + transitive dependencies) in deterministic order.
    pub packages: Vec<LoadedPackage>,
    /// Lookup from canonical package key to index in `packages`.
    pub by_key: BTreeMap<String, usize>,
}

impl LoadResult {
    /// Returns the primary root package (first root loaded).
    #[must_use]
    pub fn primary(&self) -> Option<&LoadedPackage> {
        self.roots.first().and_then(|&idx| self.packages.get(idx))
    }

    /// Looks up a package by its canonical key (`import_path`).
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&LoadedPackage> {
        self.by_key.get(key).and_then(|&idx| self.packages.get(idx))
    }
}

/// Arguments for [`load_args`].
pub struct PackageLoaderLoadArgsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, SM: SourceMap, D: DiagnosticSink>
{
    /// The `working_dir` argument.
    pub working_dir: &'a0 Path,
    /// The `args` argument.
    pub args: &'a1 [&'a2 str],
    /// The `options` argument.
    pub options: &'a3 LoadOptions,
    /// The `source_map` argument.
    pub source_map: &'a4 mut SM,
    /// The `diagnostics` argument.
    pub diagnostics: &'a5 mut D,
}

/// Arguments for [`load_package`].
pub struct PackageLoaderLoadPackageArgs<'a0, 'a1, 'a2, 'a3, 'a4, SM: SourceMap, D: DiagnosticSink> {
    /// The `working_dir` argument.
    pub working_dir: &'a0 Path,
    /// The `target` argument.
    pub target: &'a1 str,
    /// The `options` argument.
    pub options: &'a2 LoadOptions,
    /// The `source_map` argument.
    pub source_map: &'a3 mut SM,
    /// The `diagnostics` argument.
    pub diagnostics: &'a4 mut D,
}

/// Arguments for [`load_files`].
pub struct PackageLoaderLoadFilesArgs<
    'a0,
    'a1,
    'a2,
    'a3,
    'a4,
    'a5,
    SM: SourceMap,
    D: DiagnosticSink,
> {
    /// The `working_dir` argument.
    pub working_dir: &'a0 Path,
    /// The `files` argument.
    pub files: &'a1 [&'a2 Path],
    /// The `options` argument.
    pub options: &'a3 LoadOptions,
    /// The `source_map` argument.
    pub source_map: &'a4 mut SM,
    /// The `diagnostics` argument.
    pub diagnostics: &'a5 mut D,
}

/// Trait for loading CUE packages, directories, patterns, and standalone files.
///
/// Each failed load emits one diagnostic and returns its error to the caller.
pub trait PackageLoader {
    /// Loads CLI-style arguments (`["."]`, `["./projects/rawkode.academy"]`, `[".:cuenv"]`, `["env.cue"]`, `["./..."]`).
    ///
    /// # Errors
    ///
    /// Returns an error if load args fails.
    fn load_args<SM: SourceMap, D: DiagnosticSink>(
        &mut self,
        args: PackageLoaderLoadArgsArgs<'_, '_, '_, '_, '_, '_, SM, D>,
    ) -> Result<LoadResult, LoaderError>;

    /// Loads a single package target string (directory path, `:pkg` selector, or import path).
    ///
    /// # Errors
    ///
    /// Returns an error if load package fails.
    fn load_package<SM: SourceMap, D: DiagnosticSink>(
        &mut self,
        args: PackageLoaderLoadPackageArgs<'_, '_, '_, '_, '_, SM, D>,
    ) -> Result<LoadResult, LoaderError>;

    /// Loads an explicit list of `.cue` files (allowing dotfiles and standalone packageless files).
    ///
    /// # Errors
    ///
    /// Returns an error if load files fails.
    fn load_files<SM: SourceMap, D: DiagnosticSink>(
        &mut self,
        args: PackageLoaderLoadFilesArgs<'_, '_, '_, '_, '_, '_, SM, D>,
    ) -> Result<LoadResult, LoaderError>;
}

/// Default [`ModuleRegistry`] implementation backed by generic `<F: FileSystem, M: ModFileParser, R: OciRegistryClient>`.
#[derive(Debug)]
pub struct CueModuleRegistry<F, M, R> {
    fs: F,
    mod_parser: M,
    registry: R,
    allow_disk_cache_write: bool,
    validate_main_module: bool,
    /// Parsed `cue.mod/module.cue` contexts keyed by `(root, version)`; module files are
    /// consulted once per import, so caching avoids re-reading and re-parsing them.
    module_cache: Mutex<FxHashMap<ModuleCacheKey, ModuleContext>>,
    /// Validated directory replacements, shared by graph expansion and package loading.
    replacement_files: Mutex<FxHashMap<PathBuf, ModuleFile>>,
    /// Expanded build lists keyed by main-module root, computed at most once per load.
    build_lists: Mutex<FxHashMap<PathBuf, BTreeMap<String, String>>>,
}

impl<F: FileSystem> CueModuleRegistry<F, CueModFileParser, OfflineRegistryClient> {
    /// Creates an offline [`CueModuleRegistry`] over any [`FileSystem`] (ideal for `MemoryFileSystem` tests).
    pub fn offline(fs: F) -> Self {
        Self {
            fs,
            mod_parser: CueModFileParser,
            registry: OfflineRegistryClient,
            allow_disk_cache_write: false,
            validate_main_module: false,
            module_cache: Mutex::default(),
            replacement_files: Mutex::default(),
            build_lists: Mutex::default(),
        }
    }
}

impl CueModuleRegistry<OsFileSystem, CueModFileParser, UreqOciRegistryClient> {
    /// Creates a standard OS + OCI registry [`CueModuleRegistry`].
    #[must_use]
    pub fn os_default() -> Self {
        Self {
            fs: OsFileSystem,
            mod_parser: CueModFileParser,
            registry: UreqOciRegistryClient::default(),
            allow_disk_cache_write: true,
            validate_main_module: true,
            module_cache: Mutex::default(),
            replacement_files: Mutex::default(),
            build_lists: Mutex::default(),
        }
    }
}

/// Arguments for [`new`].
pub struct CueModuleRegistryNewArgs<F: FileSystem, M: ModFileParser, R: OciRegistryClient> {
    /// The `fs` argument.
    pub fs: F,
    /// The `mod_parser` argument.
    pub mod_parser: M,
    /// The `registry` argument.
    pub registry: R,
    /// The `allow_disk_cache_write` argument.
    pub allow_disk_cache_write: bool,
}

struct CueModuleRegistryFindImportPackageArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    main: &'a0 ModuleContext,
    defaults: Option<&'a1 ModuleFile>,
    import: &'a2 ImportPath,
    build_list: Option<&'a3 BTreeMap<String, String>>,
    options: &'a4 LoadOptions,
}

struct CueModuleRegistryPackageLookupReasonArgs<'a0, 'a1, 'a2, 'a3> {
    main: Option<&'a0 ModuleContext>,
    parsed: &'a1 ImportPath,
    import: ModuleImportPath<'a2>,
    error: &'a3 LoaderError,
}

impl<F: FileSystem, M: ModFileParser, R: OciRegistryClient> CueModuleRegistry<F, M, R> {
    /// Constructs a [`CueModuleRegistry`] with explicit components.
    pub fn new(
        CueModuleRegistryNewArgs {
            fs,
            mod_parser,
            registry,
            allow_disk_cache_write,
        }: CueModuleRegistryNewArgs<F, M, R>,
    ) -> Self {
        Self {
            fs,
            mod_parser,
            registry,
            allow_disk_cache_write,
            validate_main_module: true,
            module_cache: Mutex::default(),
            replacement_files: Mutex::default(),
            build_lists: Mutex::default(),
        }
    }

    /// Returns a reference to the underlying [`FileSystem`].
    #[inline]
    pub fn fs(&self) -> &F {
        &self.fs
    }

    #[expect(
        clippy::unused_self,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    fn effective_cache_roots(&self, options: &LoadOptions) -> Vec<CueCacheLayout> {
        if !options.cache_roots.is_empty() {
            return options.cache_roots.clone();
        }
        if let Some(discovered) = CueCacheLayout::discover_from_env() {
            return vec![discovered];
        }
        Vec::new()
    }

    fn writable_cache<'a>(
        &self,
        options: &'a LoadOptions,
        caches: &'a [CueCacheLayout],
    ) -> Result<Cow<'a, CueCacheLayout>, TidyError> {
        let cache = match options.writable_cache.as_ref().or_else(|| caches.first()) {
            Some(cache) => Cow::Borrowed(cache),
            None => Cow::Owned(CueCacheLayout::from_env()?),
        };
        cache.validate_root(&self.fs)?;
        Ok(cache)
    }

    fn can_write_cache(&self, options: &LoadOptions) -> bool {
        self.allow_disk_cache_write || options.writable_cache.is_some()
    }

    fn resolve_absolute_package(
        &self,
        target: &str,
        options: &LoadOptions,
    ) -> Result<(Version, PathBuf, PathBuf), LoaderError> {
        let caches = self.effective_cache_roots(options);
        let lookup = AbsolutePackageLookup {
            registry: self,
            options,
            caches: &caches,
            cache: OnceCell::new(),
        };
        resolve_absolute_package(&self.fs, target, &lookup)
            .map_err(|error| LoaderError::PlainDiagnostic(error.to_string()))
    }

    fn read_module_at_root(
        &self,
        root: &Path,
        module: Option<&Version>,
    ) -> Result<ModuleContext, LoaderError> {
        let key = (
            root.to_path_buf(),
            module.map(|module| module.version().to_owned()),
        );
        if let Some(ctx) = self
            .module_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
        {
            return Ok(ctx.clone());
        }
        let ctx = self.read_module_at_root_uncached(root, module)?;
        self.module_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key, ctx.clone());
        Ok(ctx)
    }

    fn read_module_at_root_uncached(
        &self,
        root: &Path,
        module: Option<&Version>,
    ) -> Result<ModuleContext, LoaderError> {
        let mod_cue_path = root.join(MODULE_FILE);
        if let Some(module) = module {
            let path = Path::new(MODULE_FILE);
            let src = self.fs.read_source(&mod_cue_path).map_err(|error| {
                LoaderError::ImportFailed(read_error(MODULE_FILE, error).to_string())
            })?;
            let file = self.mod_parser.parse_strict(path, &src).map_err(|error| {
                LoaderError::ImportFailed(format!("{module}: {}", concise(&error)))
            })?;
            return Ok(ModuleContext {
                root: root.to_path_buf(),
                mod_file: Some(file),
                version: Some(module.version().to_owned()),
                replacement_imports: None,
            });
        }
        if self.fs.is_file(&mod_cue_path) {
            let src = self.fs.read_source(&mod_cue_path)?;
            // Go's registry-aware loader uses ParseNonStrict for the main module.
            // The offline API keeps its existing parser.
            let decoded = if self.validate_main_module {
                None
            } else {
                Some(self.mod_parser.parse_mod_file(&mod_cue_path, &src)?)
            };
            let mf = match decoded {
                Some(file) if !file.module.is_empty() => file,
                _ => self
                    .mod_parser
                    .parse_non_strict(&mod_cue_path, &src)
                    .map_err(module_file_diagnostic)?,
            };
            let mut context = ModuleContext {
                root: root.to_path_buf(),
                mod_file: Some(mf),
                version: None,
                replacement_imports: None,
            };
            self.load_main_module(&mut context)?;
            return Ok(context);
        }
        Ok(ModuleContext {
            root: root.to_path_buf(),
            mod_file: None,
            version: None,
            replacement_imports: None,
        })
    }

    fn read_replacement_file(
        &self,
        root: &Path,
        parse_path: &Path,
    ) -> Result<ModuleFile, TidyError> {
        if let Some(file) = self
            .replacement_files
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(root)
        {
            return Ok(file.clone());
        }
        let path = root.join(MODULE_FILE);
        let source = self
            .fs
            .read_source(&path)
            .map_err(|error| read_error(&rawarg::decode(path.as_os_str()), error))?;
        let file = self.mod_parser.parse_non_strict(parse_path, &source)?;
        self.replacement_files
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(root.to_path_buf(), file.clone());
        Ok(file)
    }

    fn load_main_module(&self, context: &mut ModuleContext) -> Result<(), LoaderError> {
        let Some(file) = context
            .mod_file
            .as_mut()
            .filter(|file| !file.module.is_empty())
        else {
            return Ok(());
        };
        if let Some((path, _)) = file.deps.iter().find(|(_, dep)| directive(dep).is_some()) {
            return Err(LoaderError::PlainDiagnostic(format!(
                "module replace for {} is not allowed in module.cue; move it to {LOCAL_MODULE_FILE}",
                go_quote(path, '"')
            )));
        }

        let local = context.root.join(LOCAL_MODULE_FILE);
        match self.fs.read_source(&local) {
            Ok(source) => {
                *file = self
                    .mod_parser
                    .parse_local(&local, &source, file)
                    .map_err(|error| LoaderError::PlainDiagnostic(error.to_string()))?;
                let reverse = self.check_replacements(&context.root, file)?;
                if !reverse.is_empty() {
                    context.replacement_imports = Some(Arc::new(reverse));
                }
            }
            Err(error) if error.kind == VfsErrorKind::NotFound => {}
            Err(error) => {
                let message = if error.kind == VfsErrorKind::IsADirectory {
                    format!("read {}: is a directory", rawarg::decode(local.as_os_str()))
                } else {
                    format!(
                        "load: {}",
                        read_error(&rawarg::decode(local.as_os_str()), error)
                    )
                };
                return Err(LoaderError::PlainDiagnostic(message));
            }
        }
        Ok(())
    }

    fn check_replacements(
        &self,
        root: &Path,
        file: &ModuleFile,
    ) -> Result<BTreeMap<String, String>, LoaderError> {
        let defaults = default_majors(file);
        let mut directories = Vec::new();
        let mut reverse = BTreeMap::new();
        for (path, dep) in &file.deps {
            let Some(value) = directive(dep) else {
                continue;
            };
            let version = dependency_version(dep).unwrap_or_default();
            let original = new_version(path, version).map_err(|error| {
                LoaderError::PlainDiagnostic(format!(
                    "cannot make version from module {}, version {}: {error}",
                    go_quote(path, '"'),
                    go_quote(version, '"')
                ))
            })?;
            let replacement =
                resolve_replacement_with_defaults(file, &defaults, value).map_err(|error| {
                    LoaderError::PlainDiagnostic(error.for_directive(path).to_string())
                })?;
            match replacement {
                Replacement::Directory(dir) => directories.push((original, dir)),
                Replacement::Module(target) => {
                    reverse.insert(
                        target.base_path().to_owned(),
                        original.base_path().to_owned(),
                    );
                }
            }
        }

        // Check every directory replacement, including unused ones. Read and parse failures
        // are deferred until the replacement is loaded.
        for (original, dir) in directories {
            let root = resolve_path(root, &dir);
            if let Ok(replacement) = self.read_replacement_file(&root, &root.join(MODULE_FILE)) {
                let got = tidy_module_path(&replacement);
                if !got.is_empty() && got != original.path() {
                    return Err(LoaderError::PlainDiagnostic(format!(
                        "replacement directory {} has module path {}, want {}",
                        rawarg::decode(dir.as_os_str()),
                        go_quote(&got, '"'),
                        go_quote(original.path(), '"')
                    )));
                }
            }
        }
        Ok(reverse)
    }

    fn has_nested_submodule_between(&self, pkg_dir: &Path, mod_root: &Path) -> bool {
        let mut cur = clean_path(pkg_dir);
        let root = clean_path(mod_root);
        while cur != root {
            if self.fs.is_file(&cur.join(MODULE_FILE)) || self.fs.exists(&cur.join("cue.mod")) {
                return true;
            }
            let Some(parent) = cur.parent() else {
                break;
            };
            if parent == cur {
                break;
            }
            cur = parent.to_path_buf();
        }
        false
    }

    fn dir_has_cue_files(&self, dir: &Path) -> bool {
        let Ok(entries) = self.fs.read_dir(dir) else {
            return false;
        };
        entries.iter().any(|e| {
            !e.is_dir
                && std::path::Path::new(&e.file_name)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("cue"))
        })
    }

    fn find_local_cue_mod_pkg_dirs(
        &self,
        main_root: &Path,
        sub_path: &str,
    ) -> Vec<(PathBuf, PathBuf)> {
        let mut out = Vec::new();
        for sub in ["gen", "usr", "pkg"] {
            let bound = clean_path(&main_root.join("cue.mod").join(sub));
            let dir = join_slash_subpath(&bound, sub_path);
            if self.fs.is_dir(&dir) && self.dir_has_cue_files(&dir) {
                out.push((bound, dir));
            }
        }
        out
    }

    fn resolve_cached_or_fetch(
        &self,
        module: &Version,
        options: &LoadOptions,
    ) -> Result<PathBuf, LoaderError> {
        let (base_module, version) = (module.base_path(), module.version());
        let cannot_fetch = |error| {
            LoaderError::ImportRegistry(Box::new(wrap_module_error("cannot fetch", module, error)))
        };
        self.registry
            .check_config()
            .map_err(|error| cannot_fetch(error.into()))?;
        let caches = self.effective_cache_roots(options);
        for cache in &caches {
            if let Some(dir) = cache.find_extracted(&self.fs, base_module, version)? {
                return Ok(dir);
            }
        }

        if !self.can_write_cache(options) {
            return Err(LoaderError::ModuleNotFound {
                module: base_module.to_owned(),
                version: version.to_owned(),
                reason: "module not in cache and disk cache writes are disabled for VFS".to_owned(),
            });
        }

        let cache = self
            .writable_cache(options, &caches)
            .map_err(cannot_fetch)?;
        CacheRegistry::new(&self.registry, cache.into_owned(), &self.mod_parser)
            .fetch(module)
            .map_err(cannot_fetch)
    }

    #[expect(
        clippy::unused_self,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    fn replacement(
        &self,
        main: &ModuleContext,
        module: &Version,
    ) -> Result<Option<Replacement>, LoaderError> {
        let Some(file) = &main.mod_file else {
            return Ok(None);
        };
        resolve_replacement(file, module).map_err(|error| LoaderError::InvalidModuleFile {
            path: main.root.join(LOCAL_MODULE_FILE),
            message: error.to_string(),
            span: None,
        })
    }

    fn build_list(
        &self,
        main: &ModuleContext,
        options: &LoadOptions,
    ) -> Result<BTreeMap<String, String>, LoaderError> {
        let cached = self
            .build_lists
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&main.root)
            .cloned();
        if let Some(list) = cached {
            return Ok(list);
        }
        let list = self.build_list_uncached(main, options)?;
        self.build_lists
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(main.root.clone(), list.clone());
        Ok(list)
    }

    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn build_list_uncached(
        &self,
        main: &ModuleContext,
        options: &LoadOptions,
    ) -> Result<BTreeMap<String, String>, LoaderError> {
        let mut roots = BTreeMap::new();
        if let Some(file) = &main.mod_file {
            ModuleFile::merge_mvs_versions(&mut roots, &file.deps);
        }

        // Go's pruned graph reads the requirements of the main module's roots only.
        let mut selected = roots.clone();
        let caches = self.effective_cache_roots(options);
        for (path, version) in roots {
            if version == "none" {
                continue;
            }
            let module = new_version(&path, &version).expect("validated root module version");
            let file = match self.replacement(main, &module)? {
                Some(Replacement::Directory(dir)) => {
                    let root = resolve_path(&main.root, &dir);
                    let file = self
                        .read_replacement_file(&root, &dir.join(MODULE_FILE))
                        .map_err(|error| {
                            let context = TidyError::ReplacementDirectory {
                                directory: dir,
                                source: Box::new(error),
                            };
                            module_graph_error(context)
                        })?;
                    Some(file)
                }
                Some(Replacement::Module(target)) => {
                    self.registry_module_file(&target, &caches, options)?
                }
                None if version.is_empty() => continue,
                None => self.registry_module_file(&module, &caches, options)?,
            };
            if let Some(file) = file {
                ModuleFile::merge_mvs_versions(&mut selected, &file.deps);
            }
        }
        Ok(selected)
    }

    fn registry_module_file(
        &self,
        module: &Version,
        caches: &[CueCacheLayout],
        options: &LoadOptions,
    ) -> Result<Option<ModuleFile>, LoaderError> {
        self.registry.check_config().map_err(module_graph_error)?;
        // A cache hit must validate published metadata as strictly as a new download.
        let read_cached = |path: &Path| {
            let source = self.fs.read_source(path)?;
            self.mod_parser
                .parse_strict(Path::new(MODULE_FILE), &source)
                .map(Some)
                .map_err(|source| {
                    module_graph_error(TidyError::RegistryFile {
                        module: module.clone(),
                        source: Box::new(source),
                    })
                })
        };
        for cache in caches {
            let path = cache.download_file(module.base_path(), module.version(), "mod")?;
            if self.fs.is_file(&path) {
                return read_cached(&path);
            }
            if let Some(root) =
                cache.find_extracted(&self.fs, module.base_path(), module.version())?
            {
                let path = root.join(MODULE_FILE);
                if self.fs.is_file(&path) {
                    return read_cached(&path);
                }
                return Ok(None);
            }
        }

        if !self.can_write_cache(options) {
            return Err(LoaderError::ModuleNotFound {
                module: module.base_path().to_owned(),
                version: module.version().to_owned(),
                reason: "module metadata not in cache".to_owned(),
            });
        }
        let cache = self
            .writable_cache(options, caches)
            .map_err(module_graph_error)?;
        // Read only the module file when expanding the graph. Some of these
        // modules are never imported and their source archives are unnecessary.
        CacheRegistry::new(&self.registry, cache.into_owned(), &self.mod_parser)
            .mod_file(module)
            .map(Some)
            .map_err(module_graph_error)
    }

    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn find_import_package(
        &self,
        CueModuleRegistryFindImportPackageArgs {
            main,
            defaults,
            import,
            build_list,
            options,
        }: CueModuleRegistryFindImportPackageArgs<'_, '_, '_, '_, '_>,
    ) -> Result<Option<ResolvedImportTarget>, LoaderError> {
        let local_dirs = self.find_local_cue_mod_pkg_dirs(&main.root, &import.path);
        let local_path = local_dirs
            .first()
            .and_then(|(_, path)| path.strip_prefix(&main.root).ok())
            .map(Path::to_path_buf);
        let mut candidates = Vec::new();
        let mut found = (!local_dirs.is_empty()).then(|| ResolvedImportTarget::Package {
            dirs: local_dirs,
            module_ctx: Some(Box::new(main.clone())),
            in_main_module: true,
            resolved_module_version: None,
        });

        // Check every possible module prefix, since several modules can provide a package.
        let prefixes = std::iter::successors(Some(import.path.as_str()), |path| {
            path.rsplit_once('/').map(|(parent, _)| parent)
        });
        let main_file = main.mod_file.as_ref();
        for prefix in prefixes {
            let Some(major) = import
                .major_version
                .as_deref()
                .or_else(|| defaults.and_then(|file| file.default_import_major(prefix)))
            else {
                continue;
            };

            let path = format!("{prefix}@{major}");
            let is_main = main_file.is_some_and(|file| {
                file.base_module == prefix && file.major_version.as_deref().unwrap_or("v0") == major
            });
            let version = if is_main {
                Some("")
            } else if let Some(build_list) = build_list {
                build_list.get(&path).map(String::as_str)
            } else {
                main_file
                    .and_then(|file| file.dependency_for_major(&path))
                    .and_then(|dep| dep.import_version())
            };
            let Some(version) = version.filter(|v| *v != "none") else {
                continue;
            };
            let Ok(module) = new_version(&path, version) else {
                continue;
            };

            let replacement = self.replacement(main, &module)?;
            let (root, local) = match &replacement {
                _ if is_main => (main.root.clone(), true),
                Some(Replacement::Directory(dir)) => (resolve_path(&main.root, dir), true),
                Some(Replacement::Module(target)) => {
                    (self.resolve_cached_or_fetch(target, options)?, false)
                }
                None => (self.resolve_cached_or_fetch(&module, options)?, false),
            };
            let sub_path = import.path[prefix.len()..].trim_start_matches('/');
            let dir = join_slash_subpath(&root, sub_path);
            if !self.dir_has_cue_files(&dir)
                || (local && self.has_nested_submodule_between(&dir, &root))
            {
                continue;
            }
            candidates.push((module.clone(), Path::new(sub_path)));
            if found.is_some() {
                continue;
            }

            let mut context = match &replacement {
                _ if is_main => main.clone(),
                Some(Replacement::Directory(_)) => {
                    let path = Path::new(MODULE_FILE);
                    let file = self
                        .read_replacement_file(&root, path)
                        .and_then(|file| {
                            // Go's build instance checks published dependency paths after
                            // the replacement registry has read the file non-strictly.
                            validate_strict(path, &file)?;
                            Ok(file)
                        })
                        .map_err(|error| {
                            let message = match error {
                                TidyError::ModFile(error) => {
                                    format!("{module}: {}", concise(&error))
                                }
                                _ => error.to_string(),
                            };
                            LoaderError::ImportFailed(message)
                        })?;
                    ModuleContext {
                        root: root.clone(),
                        mod_file: Some(file),
                        version: Some(version.to_owned()),
                        replacement_imports: None,
                    }
                }
                Some(Replacement::Module(target)) => {
                    self.read_module_at_root(&root, Some(target))?
                }
                None => self.read_module_at_root(&root, Some(&module))?,
            };
            if !is_main && replacement.is_some() {
                context
                    .replacement_imports
                    .clone_from(&main.replacement_imports);
            }
            found = Some(ResolvedImportTarget::Package {
                dirs: vec![(root, dir)],
                module_ctx: Some(Box::new(context)),
                in_main_module: is_main,
                resolved_module_version: (!is_main).then(|| version.to_owned()),
            });
        }

        if candidates.len() + usize::from(local_path.is_some()) > 1 {
            let local = new_version("local", "").expect("valid local module");
            let locations = candidates.iter().rev().map(|(module, dir)| (module, *dir));
            return Err(ambiguous_import(
                &import.canonical_string(),
                locations.chain(local_path.as_deref().map(|dir| (&local, dir))),
            ));
        }
        Ok(found)
    }

    /// Go `cue/load.Config.localModuleHint` looks at the published file after a failed import.
    fn omitted_local_dependency(
        &self,
        context: Option<&ModuleContext>,
        import: &ImportPath,
    ) -> Option<String> {
        let context = context?;
        if !self.fs.is_file(&context.root.join(LOCAL_MODULE_FILE)) {
            return None;
        }
        let path = context.root.join(MODULE_FILE);
        let source = self.fs.read_source(&path).ok()?;
        let published = self.mod_parser.parse_mod_file(&path, &source).ok()?;
        let major = import.major_version.as_deref();
        let declared = published.resolve_dep(&import.path, major).ok()??;
        context
            .mod_file
            .as_ref()?
            .resolve_dep(&import.path, major)
            .ok()?
            .is_none()
            .then_some(declared.module_key)
    }

    fn package_lookup_reason(
        &self,
        CueModuleRegistryPackageLookupReasonArgs {
            main,
            parsed,
            import,
            error,
        }: CueModuleRegistryPackageLookupReasonArgs<'_, '_, '_, '_>,
    ) -> String {
        let mut reason = match error {
            LoaderError::PackageNotFound { reason, .. } if reason == MODULE_PROVIDING_PACKAGE => {
                format!("{reason} {}", import.canonical())
            }
            _ => error.to_string(),
        };
        if let Some(module) = self.omitted_local_dependency(main, parsed) {
            let _ = write!(
                reason,
                " (module {module} is declared in cue.mod/module.cue but missing from cue.mod/local-module.cue; try running \"cue mod tidy\")"
            );
        }
        reason
    }
}

struct AbsolutePackageLookup<'a, F, M, R> {
    registry: &'a CueModuleRegistry<F, M, R>,
    options: &'a LoadOptions,
    caches: &'a [CueCacheLayout],
    cache: OnceCell<Result<Cow<'a, CueCacheLayout>, TidyError>>,
}

impl<F: FileSystem, M: ModFileParser, R: OciRegistryClient> AbsolutePackageLookup<'_, F, M, R> {
    fn cache_layout(&self) -> Result<&CueCacheLayout, TidyError> {
        self.cache
            .get_or_init(|| {
                self.registry.registry.check_config()?;
                self.registry.writable_cache(self.options, self.caches)
            })
            .as_deref()
            .map_err(Clone::clone)
    }

    fn cache_registry<'a>(&'a self, cache: &CueCacheLayout) -> CacheRegistry<&'a R, &'a M> {
        CacheRegistry::new(
            &self.registry.registry,
            cache.clone(),
            &self.registry.mod_parser,
        )
    }

    fn fetch_source(
        &self,
        module: &Version,
        mode: FetchMode,
    ) -> Result<Option<PathBuf>, TidyError> {
        let writable = self.cache_layout()?;
        for cache in self.caches.iter().chain(std::iter::once(writable)) {
            if let Some(root) =
                cache.find_extracted(&self.registry.fs, module.base_path(), module.version())?
            {
                return Ok(Some(root));
            }
        }
        if matches!(mode, FetchMode::CacheOnly) || !self.registry.can_write_cache(self.options) {
            return Ok(None);
        }
        self.cache_registry(writable).fetch(module).map(Some)
    }
}

impl<F: FileSystem, M: ModFileParser, R: OciRegistryClient> PackageLookup
    for AbsolutePackageLookup<'_, F, M, R>
{
    fn version_for_module(&self, prefix: &str, query: &str) -> Result<Option<Version>, TidyError> {
        match resolve_module_version(
            |path| {
                self.cache_registry(self.cache_layout()?)
                    .module_versions(path)
            },
            None,
            &format!("{prefix}@{query}"),
        ) {
            Ok(version) => Ok(Some(version)),
            Err(TidyError::NoVersionsFound(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn fetch(
        &self,
        module: &Version,
        mode: FetchMode,
    ) -> Result<Option<(PathBuf, bool)>, TidyError> {
        match self.fetch_source(module, mode) {
            Ok(root) => Ok(root.map(|root| (root, false))),
            Err(error) if error.is_module_not_found() => Ok(None),
            Err(error) => Err(error),
        }
    }
}

fn module_graph_error(error: impl Display) -> LoaderError {
    LoaderError::ModuleGraph(error.to_string())
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn module_file_diagnostic(error: ModFileError) -> LoaderError {
    let message = if matches!(error, ModFileError::NoLanguageVersion(_)) {
        format!("{error}; run 'cue mod fix'")
    } else {
        error.to_string()
    };
    LoaderError::PlainDiagnostic(message)
}

impl<F: FileSystem, M: ModFileParser, R: OciRegistryClient> ModuleRegistry
    for CueModuleRegistry<F, M, R>
{
    fn find_module_root(&self, start_dir: &Path) -> Result<Option<ModuleContext>, LoaderError> {
        let clean = clean_path(start_dir);
        if is_inside_cue_mod(&clean) {
            return Err(LoaderError::InvalidPath {
                path: clean,
                reason: INSIDE_CUE_MOD.to_owned(),
            });
        }

        let mut cur = clean;
        loop {
            let cue_mod = cur.join("cue.mod");
            if self.fs.exists(&cue_mod) {
                let ctx = self.read_module_at_root(&cur, None)?;
                return Ok(Some(ctx));
            }
            let Some(parent) = cur.parent() else {
                break;
            };
            if parent.file_name().and_then(|n| n.to_str()) == Some("cue.mod") {
                // Target was inside `cue.mod/{pkg,usr,gen}`: skip through `cue.mod` to find its owning root.
                if let Some(mod_root) = parent.parent() {
                    return Ok(Some(self.read_module_at_root(mod_root, None)?));
                }
                break;
            }
            if parent == cur {
                break;
            }
            cur = parent.to_path_buf();
        }
        Ok(None)
    }

    fn resolve_import(
        &mut self,
        ModuleRegistryResolveImportArgs {
            main_module,
            from_module,
            import_path,
            options,
        }: ModuleRegistryResolveImportArgs<'_, '_, '_, '_>,
    ) -> Result<ResolvedImportTarget, LoaderError> {
        let import_path = canonicalize_replaced_import(from_module, import_path);
        self.resolve_canonical_import(CueModuleRegistryResolveCanonicalImportArgs {
            main_module,
            from_module,
            import_path: &import_path,
            options,
        })
    }
}

struct CueModuleRegistryResolveCanonicalImportArgs<'a0, 'a1, 'a2, 'a3> {
    main_module: Option<&'a0 ModuleContext>,
    from_module: Option<&'a1 ModuleContext>,
    import_path: &'a2 ImportPath,
    options: &'a3 LoadOptions,
}

impl<F: FileSystem, M: ModFileParser, R: OciRegistryClient> CueModuleRegistry<F, M, R> {
    fn resolve_canonical_import(
        &self,
        CueModuleRegistryResolveCanonicalImportArgs {
            main_module,
            from_module,
            import_path,
            options,
        }: CueModuleRegistryResolveCanonicalImportArgs<'_, '_, '_, '_>,
    ) -> Result<ResolvedImportTarget, LoaderError> {
        if import_path.is_stdlib() {
            return Ok(ResolvedImportTarget::Stdlib(import_path.clone()));
        }

        if let Some(main) = main_module.or(from_module) {
            let mut build_list = None;
            let main_defaults = main.mod_file.as_ref();
            let external_defaults = from_module
                .filter(|ctx| ctx.version.is_some() && import_path.major_version.is_none())
                .and_then(|ctx| ctx.mod_file.as_ref());
            let default_sources = external_defaults
                .into_iter()
                .map(|file| (Some(file), true))
                .chain(std::iter::once((main_defaults, false)));
            for (defaults, external) in default_sources {
                // Go tries the main module's roots before expanding the graph.
                let found = if let Some(found) =
                    self.find_import_package(CueModuleRegistryFindImportPackageArgs {
                        main,
                        defaults,
                        import: import_path,
                        build_list: None,
                        options,
                    })? {
                    Some(found)
                } else {
                    if build_list.is_none() {
                        build_list = Some(self.build_list(main, options)?);
                    }
                    self.find_import_package(CueModuleRegistryFindImportPackageArgs {
                        main,
                        defaults,
                        import: import_path,
                        build_list: build_list.as_ref(),
                        options,
                    })?
                };
                if let Some(found) = found {
                    // Go rewrites an external unqualified import only when the
                    // selected version supplies a major. Otherwise it retries
                    // the original import with the main module's defaults.
                    let dependency_major = matches!(
                        &found,
                        ResolvedImportTarget::Package { resolved_module_version: Some(v), .. }
                            if semver_major(v).is_some()
                    );
                    if !external || dependency_major {
                        return Ok(found);
                    }
                }
            }
        }

        Err(LoaderError::PackageNotFound {
            target: import_path.to_string(),
            reason: MODULE_PROVIDING_PACKAGE.to_owned(),
        })
    }
}

/// High-performance CUE package loader parameterized statically over VFS, scanner,
/// module parser, build filter, and OCI registry client.
#[derive(Debug)]
pub struct CuePackageLoader<F, S, M, B, R> {
    registry: CueModuleRegistry<F, M, R>,
    scanner: S,
    filter: B,
}

/// Convenient alias for the default production OS + OCI loader.
pub type DefaultCueLoader = CuePackageLoader<
    OsFileSystem,
    FastHeaderScanner,
    CueModFileParser,
    DefaultBuildFilter,
    UreqOciRegistryClient,
>;

impl Default for DefaultCueLoader {
    fn default() -> Self {
        Self::new(CuePackageLoaderNewArgs {
            registry: CueModuleRegistry::os_default(),
            scanner: FastHeaderScanner,
            mod_parser: CueModFileParser,
            filter: DefaultBuildFilter,
        })
    }
}

impl<F: FileSystem>
    CuePackageLoader<
        F,
        FastHeaderScanner,
        CueModFileParser,
        DefaultBuildFilter,
        OfflineRegistryClient,
    >
{
    /// Constructs an offline loader backed by `fs` (ideal for `MemoryFileSystem` tests).
    pub fn with_offline_fs(fs: F) -> Self {
        Self {
            registry: CueModuleRegistry::offline(fs),
            scanner: FastHeaderScanner,
            filter: DefaultBuildFilter,
        }
    }
}

/// A scanned leaf file awaiting package bucketing.
struct Candidate {
    path: PathBuf,
    header: ScannedFileHeader,
}

/// Arguments for [`new`].
pub struct CuePackageLoaderNewArgs<F, S, M, B, R>
where
    F: FileSystem,
    S: HeaderScanner,
    M: ModFileParser,
    B: BuildFilter,
    R: OciRegistryClient,
{
    /// The `registry` argument.
    pub registry: CueModuleRegistry<F, M, R>,
    /// The `scanner` argument.
    pub scanner: S,
    /// The `mod_parser` argument.
    pub mod_parser: M,
    /// The `filter` argument.
    pub filter: B,
}

struct CuePackageLoaderLoadWildcardPatternArgs<'a0, 'a1, 'a2, 'a3, 'a4, SM: SourceMap> {
    session: &'a0 mut LoadSession<'a1, SM>,
    working_dir: &'a2 Path,
    pattern: &'a3 str,
    requested_pkg: Option<&'a4 str>,
}

struct CuePackageLoaderVisitWildcardDirArgs<'a0, 's> {
    scope: &'a0 rayon::Scope<'s>,
    cur: PathBuf,
    depth: usize,
    prune_build_dirs: bool,
    found: &'s Mutex<Vec<PathBuf>>,
    first_err: &'s Mutex<Option<LoaderError>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PruneBuildDirs {
    Yes,
    No,
}

impl<F, S, M, B, R> CuePackageLoader<F, S, M, B, R>
where
    F: FileSystem,
    S: HeaderScanner,
    M: ModFileParser,
    B: BuildFilter,
    R: OciRegistryClient,
{
    /// Constructs a [`CuePackageLoader`] with explicit components.
    pub fn new(
        CuePackageLoaderNewArgs {
            registry,
            scanner,
            mod_parser: _,
            filter,
        }: CuePackageLoaderNewArgs<F, S, M, B, R>,
    ) -> Self {
        Self {
            registry,
            scanner,
            filter,
        }
    }

    /// Returns a reference to the underlying [`FileSystem`].
    #[inline]
    pub fn fs(&self) -> &F {
        self.registry.fs()
    }

    /// Returns a reference to the underlying [`CueModuleRegistry`].
    #[inline]
    pub fn registry(&self) -> &CueModuleRegistry<F, M, R> {
        &self.registry
    }

    /// Reads directory entries using the per-session directory cache.
    fn read_dir_cached<'s, SM: SourceMap>(
        &self,
        session: &'s mut LoadSession<'_, SM>,
        dir: &Path,
    ) -> Result<&'s [rscue_core::DirEntry], LoaderError> {
        if !session.dir_cache.contains_key(dir) {
            let entries = self.registry.fs().read_dir(dir)?;
            session.dir_cache.insert(dir.to_path_buf(), entries);
        }
        Ok(session.dir_cache.get(dir).map_or(&[], Vec::as_slice))
    }

    /// Reads and scans `paths`, reusing cached headers/sources from `session.file_cache`.
    fn read_and_scan_files_cached<SM: SourceMap>(
        &self,
        session: &mut LoadSession<'_, SM>,
        paths: &[PathBuf],
    ) -> Result<Vec<(PathBuf, ScannedFileHeader)>, LoaderError> {
        let mut misses = Vec::new();
        let mut seen_misses: FxHashSet<&PathBuf> = FxHashSet::default();
        for path in paths {
            if !session.file_cache.contains_key(path) && seen_misses.insert(path) {
                misses.push(path.clone());
            }
        }
        if !misses.is_empty() {
            let scanned = self.read_and_scan_files(&misses, session.options)?;
            for (path, source, header) in scanned {
                let existing_id = {
                    let path_str = rawarg::decode(path.as_os_str());
                    session.source_map.file_by_path(path_str.as_ref())
                };
                let entry = match existing_id {
                    Some(id) => CachedScan {
                        file_id: Some(id),
                        source: None,
                        header,
                    },
                    None => CachedScan {
                        file_id: None,
                        source: Some(source),
                        header,
                    },
                };
                session.file_cache.insert(path, entry);
            }
        }
        let mut out = Vec::with_capacity(paths.len());
        for path in paths {
            if let Some(cached) = session.file_cache.get(path) {
                out.push((path.clone(), cached.header.clone()));
            }
        }
        Ok(out)
    }

    /// Validates the working module before resolving package or file arguments.
    ///
    /// # Errors
    ///
    /// Returns an error if validate working module fails.
    pub fn validate_working_module(&self, working_dir: &Path) -> Result<(), LoaderError> {
        if is_inside_cue_mod(&clean_path(working_dir)) {
            return Err(LoaderError::PlainDiagnostic(INSIDE_CUE_MOD.to_owned()));
        }
        self.registry.find_module_root(working_dir)?;
        Ok(())
    }

    /// Reads and scans a batch of candidate files, using `rayon` when `options.parallel` is true.
    fn read_and_scan_files(
        &self,
        paths: &[PathBuf],
        options: &LoadOptions,
    ) -> Result<Vec<(PathBuf, String, ScannedFileHeader)>, LoaderError> {
        let scan_one =
            |path: &PathBuf| -> Result<(PathBuf, String, ScannedFileHeader), LoaderError> {
                let source = self.registry.fs().read_source(path)?;
                let header = self.scanner.scan_header(path, &source)?;
                Ok((path.clone(), source, header))
            };

        if options.parallel && paths.len() >= PARALLEL_SCAN_MIN_FILES {
            paths.par_iter().map(scan_one).collect()
        } else {
            paths.iter().map(scan_one).collect()
        }
    }

    #[expect(
        clippy::needless_pass_by_value,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    fn load_package_dirs<SM: SourceMap>(
        &mut self,
        session: &mut LoadSession<'_, SM>,
        spec: PackageDirSpec<'_>,
    ) -> Result<Vec<usize>, LoaderError> {
        if spec.dirs.is_empty() {
            return Err(LoaderError::PackageNotFound {
                target: spec.display_import_path.to_owned(),
                reason: "no directories to load".to_owned(),
            });
        }

        // Imported packages are requested by name, so their canonical key is known before
        // reading any files: reuse an already-loaded package instead of re-scanning it.
        if let Some(want) = spec.requested_pkg.filter(|p| *p != "*" && *p != "_") {
            let key = build_canonical_pkg_key(
                spec.display_import_path,
                Some(want),
                spec.resolved_module_version.as_deref(),
            );
            if let Some(&existing_idx) = session.result.by_key.get(&key) {
                return Ok(vec![existing_idx]);
            }
        }

        let primary_dir = spec.dirs[0].1.clone();
        for (_, d) in spec.dirs {
            if !self.registry.fs().is_dir(d) {
                return Err(LoaderError::PackageNotFound {
                    target: spec.display_import_path.to_owned(),
                    reason: format!(
                        "directory '{}' does not exist",
                        rawarg::decode(d.as_os_str())
                    ),
                });
            }
        }

        let dir_ctx = BuildFilterContext {
            in_main_module: spec.in_main_module,
            explicit_file_arg: false,
            options: &session.options.build,
        };
        let module_wildcard = spec.module_lookup && spec.requested_pkg == Some("*");
        let all_packages_mode = spec.requested_pkg == Some("*") && !spec.module_lookup;

        // 1. Scan leaf directories (`dirs[..].1`).
        let mut leaf_candidates = Vec::new();
        let mut ignored_files = Vec::new();
        let mut orphaned_files = Vec::new();

        for (_, leaf_dir) in spec.dirs {
            let entries = self.read_dir_cached(session, leaf_dir)?;
            for entry in entries {
                if entry.is_dir {
                    continue;
                }
                match self.filter.check_filename(&entry.path, &dir_ctx) {
                    BuildDecision::Include => leaf_candidates.push(entry.path.clone()),
                    BuildDecision::Exclude(ExcludeReason::NotCueFile) => {
                        orphaned_files.push(entry.path.clone());
                    }
                    BuildDecision::Exclude(ExcludeReason::TestFile | ExcludeReason::ToolFile)
                        if module_wildcard =>
                    {
                        // Go checks the requested package before the test and tool modes.
                        if entry.file_name.starts_with('_') {
                            ignored_files.push(IgnoredFile {
                                path: entry.path.clone(),
                                reason: ExcludeReason::UnderscoreFile,
                            });
                        } else {
                            leaf_candidates.push(entry.path.clone());
                        }
                    }
                    BuildDecision::Exclude(reason) => {
                        ignored_files.push(IgnoredFile {
                            path: entry.path.clone(),
                            reason,
                        });
                    }
                }
            }
        }

        let scanned_leaf = self.read_and_scan_files_cached(session, &leaf_candidates)?;

        let mut pkg_buckets: BTreeMap<String, Vec<Candidate>> = BTreeMap::new();
        let mut pkg_first_file: BTreeMap<String, String> = BTreeMap::new();

        for (path, header) in scanned_leaf {
            let file_pkg = header.package.as_deref().unwrap_or("_");
            if module_wildcard
                && file_pkg != "_"
                && let BuildDecision::Exclude(reason) =
                    self.filter.check_header(&header, &path, &dir_ctx)?
            {
                ignored_files.push(IgnoredFile { path, reason });
                continue;
            }
            if let Some(want) = spec.requested_pkg {
                if !all_packages_mode && file_pkg != want {
                    ignored_files.push(IgnoredFile {
                        path,
                        reason: if file_pkg == "_" {
                            ExcludeReason::MissingPackageDecl
                        } else {
                            ExcludeReason::PackageMismatch {
                                found: file_pkg.to_owned(),
                                expected: want.to_owned(),
                            }
                        },
                    });
                    continue;
                }
            } else if file_pkg == "_" {
                ignored_files.push(IgnoredFile {
                    path,
                    reason: ExcludeReason::MissingPackageDecl,
                });
                continue;
            }

            let base = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_owned();
            pkg_first_file.entry(file_pkg.to_owned()).or_insert(base);

            if !module_wildcard
                && let BuildDecision::Exclude(reason) =
                    self.filter.check_header(&header, &path, &dir_ctx)?
            {
                ignored_files.push(IgnoredFile { path, reason });
                continue;
            }
            pkg_buckets
                .entry(file_pkg.to_owned())
                .or_default()
                .push(Candidate { path, header });
        }

        if !all_packages_mode && pkg_first_file.len() > 1 && spec.requested_pkg.is_none() {
            let packages: Vec<String> = pkg_first_file.keys().cloned().collect();
            let files: Vec<String> = pkg_first_file.values().cloned().collect();
            return Err(LoaderError::MultiplePackages {
                dir: primary_dir,
                packages,
                files,
            });
        }

        if pkg_buckets.is_empty() {
            if spec.module_lookup
                && let Some(qualifier) = spec.requested_pkg
            {
                if module_wildcard
                    && ignored_files
                        .iter()
                        .any(|file| !matches!(file.reason, ExcludeReason::UnderscoreFile))
                {
                    ignored_files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
                    let mut reasons = String::new();
                    for file in &ignored_files {
                        let reason = match &file.reason {
                            ExcludeReason::NotCueFile => continue,
                            ExcludeReason::Dotfile => Cow::Borrowed("filename starts with a '.'"),
                            ExcludeReason::UnderscoreFile => {
                                Cow::Borrowed("filename starts with a '_'")
                            }
                            ExcludeReason::TestFile => {
                                Cow::Borrowed("_test.cue files excluded in non-test mode")
                            }
                            ExcludeReason::ToolFile => {
                                Cow::Borrowed("_tool.cue files excluded in non-cmd mode")
                            }
                            ExcludeReason::IgnoreAttr => Cow::Borrowed("@ignore() attribute found"),
                            ExcludeReason::BuildTagMismatch { expr } => {
                                Cow::Owned(format!("@if({expr}) did not match"))
                            }
                            ExcludeReason::MissingPackageDecl => Cow::Borrowed("no package name"),
                            ExcludeReason::PackageMismatch { found, expected } => {
                                Cow::Owned(format!("package is {found}, want {expected}"))
                            }
                        };
                        let path = diagnostic_filename(session.working_dir, &file.path);
                        let _ = write!(reasons, "\n    {path}: {reason}");
                    }
                    return Err(LoaderError::PlainDiagnostic(format!(
                        "build constraints exclude all CUE files in {}:{reasons}",
                        spec.instance_import_path
                    )));
                }
                let mut excluded = 0;
                for file in &ignored_files {
                    match file.reason {
                        ExcludeReason::IgnoreAttr | ExcludeReason::BuildTagMismatch { .. } => {
                            excluded += 1;
                        }
                        ExcludeReason::TestFile | ExcludeReason::ToolFile
                            if file
                                .path
                                .file_name()
                                .and_then(|name| name.to_str())
                                .is_some_and(|name| !name.starts_with('_')) =>
                        {
                            let source = self.registry.fs().read_source(&file.path)?;
                            let header = self.scanner.scan_header(&file.path, &source)?;
                            excluded += usize::from(header.package.as_deref() == Some(qualifier));
                        }
                        _ => {}
                    }
                }
                return Err(LoaderError::ModulePackageNotFound {
                    target: spec.display_import_path.to_owned(),
                    reason: missing_package_files(qualifier, excluded),
                });
            }
            return Err(LoaderError::NoCueFiles {
                target: spec.display_import_path.to_owned(),
                dir: primary_dir,
                ignored_count: ignored_files.len(),
            });
        }

        let mut loaded_indices = Vec::new();
        for (pkg_name, mut candidates) in pkg_buckets {
            let effective_pkg = if pkg_name == "_" {
                None
            } else {
                Some(pkg_name.as_str())
            };

            let canonical_key = build_canonical_pkg_key(
                spec.display_import_path,
                effective_pkg,
                spec.resolved_module_version.as_deref(),
            );

            if let Some(&existing_idx) = session.result.by_key.get(&canonical_key) {
                loaded_indices.push(existing_idx);
                continue;
            }

            if session.import_stack.contains(&canonical_key) {
                let mut cycle = session.import_stack.clone();
                cycle.push(canonical_key);
                return Err(LoaderError::ImportCycle { stack: cycle });
            }

            // 2. Ancestor Directory Inheritance:
            //    Walk upward from `leaf_dir.parent()` up to and including `bound_root`
            //    and include all `.cue` files declaring the SAME `pkg_name`.
            if let Some(target_pkg) = effective_pkg {
                let mut ancestor_candidates = Vec::new();
                for (bound_root, leaf_dir) in spec.dirs {
                    let bound_clean = clean_path(bound_root);
                    let leaf_clean = clean_path(leaf_dir);
                    if leaf_clean == bound_clean {
                        continue;
                    }
                    let mut cur = leaf_clean.parent().map(Path::to_path_buf);
                    while let Some(anc_dir) = cur {
                        if !anc_dir.starts_with(&bound_clean) {
                            break;
                        }
                        if session.dir_cache.contains_key(&anc_dir)
                            || self.registry.fs().is_dir(&anc_dir)
                        {
                            let entries = self.read_dir_cached(session, &anc_dir)?;
                            for entry in entries {
                                if entry.is_dir {
                                    continue;
                                }
                                if self
                                    .filter
                                    .check_filename(&entry.path, &dir_ctx)
                                    .is_included()
                                {
                                    ancestor_candidates.push(entry.path.clone());
                                }
                            }
                        }
                        if anc_dir == bound_clean {
                            break;
                        }
                        cur = anc_dir.parent().map(Path::to_path_buf);
                    }
                }

                let scanned_anc = self.read_and_scan_files_cached(session, &ancestor_candidates)?;
                for (path, header) in scanned_anc {
                    if header.package.as_deref() != Some(target_pkg) {
                        continue;
                    }
                    match self.filter.check_header(&header, &path, &dir_ctx)? {
                        BuildDecision::Include => {
                            candidates.push(Candidate { path, header });
                        }
                        BuildDecision::Exclude(reason) => {
                            ignored_files.push(IgnoredFile { path, reason });
                        }
                    }
                }
            }

            // 3. Deterministic CUE sort order: parent directories before subdirectories, lexical within dir.
            candidates.sort_by(|a, b| {
                let da = path_depth(&a.path);
                let db = path_depth(&b.path);
                da.cmp(&db).then_with(|| a.path.cmp(&b.path))
            });

            // 4. Register files into `SourceMap` and collect imports.
            let mut loaded_files = Vec::with_capacity(candidates.len());
            let mut raw_imports = BTreeSet::new();
            for cand in candidates {
                let file_id = if let Some(cached) = session.file_cache.get_mut(&cand.path) {
                    if let Some(id) = cached.file_id {
                        id
                    } else {
                        let path_str = rawarg::decode(cand.path.as_os_str()).into_owned();
                        let id = if let Some(id) = session.source_map.file_by_path(&path_str) {
                            cached.source = None;
                            id
                        } else {
                            let src = cached.source.take().unwrap_or_default();
                            session.source_map.add_file(path_str, src)
                        };
                        cached.file_id = Some(id);
                        id
                    }
                } else {
                    let path_str = rawarg::decode(cand.path.as_os_str()).into_owned();
                    if let Some(id) = session.source_map.file_by_path(&path_str) {
                        id
                    } else {
                        let src = self.registry.fs().read_source(&cand.path)?;
                        session.source_map.add_file(path_str, src)
                    }
                };
                for imp in &cand.header.imports {
                    raw_imports.insert(imp.raw_path.clone());
                }
                loaded_files.push(LoadedFile {
                    file_id,
                    path: cand.path,
                    header: cand.header,
                });
            }

            let pkg_idx = self.finalize_package_with_imports(
                session,
                FinalizedPackageInput {
                    canonical_key,
                    instance_import_path: spec.instance_import_path,
                    package_name: effective_pkg.map(str::to_owned),
                    dir: primary_dir.clone(),
                    from_module: spec.from_module,
                    main_module: spec.main_module,
                    module_version: spec.resolved_module_version.clone(),
                    files: loaded_files,
                    ignored_files: ignored_files.clone(),
                    orphaned_files: orphaned_files.clone(),
                    raw_imports,
                },
            )?;
            loaded_indices.push(pkg_idx);
        }

        Ok(loaded_indices)
    }

    fn finalize_package_with_imports<SM: SourceMap>(
        &mut self,
        session: &mut LoadSession<'_, SM>,
        mut input: FinalizedPackageInput<'_>,
    ) -> Result<usize, LoaderError> {
        let mut stdlib_imports = Vec::new();
        let mut package_imports = Vec::new();
        let mut resolved_import_map = BTreeMap::new();

        session.import_stack.push(input.canonical_key.clone());
        let has_module = input
            .main_module
            .or(input.from_module)
            .and_then(|ctx| ctx.mod_file.as_ref())
            .is_some_and(|file| !file.module.is_empty());

        for raw in std::mem::take(&mut input.raw_imports) {
            let import = parse_import_path(&raw);
            if !session.options.skip_imports
                && is_local_relative_path(&raw)
                && !raw.trim_start_matches('.').starts_with('\\')
            {
                let quoted = go_quote(&import.canonical().to_string(), '"');
                return Err(session.import_diagnostic(LoadSessionImportDiagnosticArgs {
                    files: &input.files,
                    raw: &raw,
                    package: String::new(),
                    reason: format!("relative import paths not allowed ({quoted})"),
                    qualifier_error: None,
                }));
            }
            let is_external = import
                .path
                .split('/')
                .next()
                .is_some_and(|part| part.contains('.'));
            if is_external && !session.options.skip_imports {
                if let Err(error) = check_import_path(&raw) {
                    return Err(if has_module {
                        input.import_failed(FinalizedPackageInputImportFailedArgs {
                            session,
                            raw: &raw,
                            import,
                            reason: &error.to_string(),
                        })
                    } else {
                        session.import_diagnostic(LoadSessionImportDiagnosticArgs {
                            files: &input.files,
                            raw: &raw,
                            package: String::new(),
                            reason: error.to_string(),
                            qualifier_error: import_qualifier_error(import),
                        })
                    });
                }
                if !has_module {
                    return Err(session.import_diagnostic(LoadSessionImportDiagnosticArgs {
                        files: &input.files,
                        raw: &raw,
                        package: String::new(),
                        reason: NO_MODULE_IMPORTS.to_owned(),
                        qualifier_error: import_qualifier_error(import),
                    }));
                }
            }
            let parsed = if is_external {
                ImportPath::from(import)
            } else {
                ImportPath::parse(&raw)?
            };
            if parsed.is_stdlib() {
                let canon = parsed.canonical_string();
                resolved_import_map.insert(raw, canon.clone());
                stdlib_imports.push(canon);
                continue;
            }
            if session.options.skip_imports {
                continue;
            }
            let parsed = canonicalize_replaced_import(input.from_module, &parsed);

            let cache_key = (input.from_module.map(|m| m.root.clone()), raw.clone());
            if let Some(&dep_idx) = session.resolved_import_cache.get(&cache_key) {
                let dep_key = session.result.packages[dep_idx].import_path.clone();
                resolved_import_map.insert(raw, dep_key.clone());
                if !package_imports.contains(&dep_key) {
                    package_imports.push(dep_key);
                }
                continue;
            }

            let target = self
                .registry
                .resolve_canonical_import(CueModuleRegistryResolveCanonicalImportArgs {
                    main_module: input.main_module,
                    from_module: input.from_module,
                    import_path: &parsed,
                    options: session.options,
                })
                .map_err(|error| {
                    if let LoaderError::ImportFailed(message) = error {
                        return session.import_diagnostic(LoadSessionImportDiagnosticArgs {
                            files: &input.files,
                            raw: &raw,
                            package: String::new(),
                            reason: message,
                            qualifier_error: import_qualifier_error(import),
                        });
                    }
                    let reason = self.registry.package_lookup_reason(
                        CueModuleRegistryPackageLookupReasonArgs {
                            main: input.main_module,
                            parsed: &parsed,
                            import,
                            error: &error,
                        },
                    );
                    input.import_failed(FinalizedPackageInputImportFailedArgs {
                        session,
                        raw: &raw,
                        import,
                        reason: &reason,
                    })
                })?;

            if let ResolvedImportTarget::Package {
                dirs,
                module_ctx: dep_mod_ctx,
                in_main_module: dep_in_main,
                resolved_module_version,
            } = target
            {
                let version = parsed
                    .major_version
                    .as_deref()
                    .or_else(|| resolved_module_version.as_deref().and_then(semver_major))
                    .unwrap_or_default();
                if import.qualifier.is_empty() {
                    return Err(session.import_diagnostic(LoadSessionImportDiagnosticArgs {
                        files: &input.files,
                        raw: &raw,
                        package: input.instance_import_path.to_owned(),
                        reason: missing_package_name(ModuleImportPath { version, ..import }),
                        qualifier_error: None,
                    }));
                }
                if import.qualifier == "_" {
                    return Err(input.import_failed(FinalizedPackageInputImportFailedArgs {
                        session,
                        raw: &raw,
                        import,
                        reason: &underscore_qualifier(import),
                    }));
                }
                let want_pkg = parsed.effective_package_name().unwrap_or(import.qualifier);
                let dep_display = parsed.unqualified();
                let dep_import = ModuleImportPath {
                    path: &parsed.path,
                    version,
                    qualifier: want_pkg,
                    explicit_qualifier: false,
                }
                .to_string();
                let dep_indices = self
                    .load_package_dirs(
                        session,
                        PackageDirSpec {
                            main_module: input.main_module,
                            from_module: dep_mod_ctx.as_deref(),
                            dirs: &dirs,
                            display_import_path: &dep_display,
                            instance_import_path: &dep_import,
                            requested_pkg: Some(want_pkg),
                            in_main_module: dep_in_main,
                            module_lookup: true,
                            resolved_module_version,
                        },
                    )
                    .map_err(|mut error| {
                        match &mut error {
                            LoaderError::ModulePackageNotFound { reason, .. } => {
                                return input.import_failed(
                                    FinalizedPackageInputImportFailedArgs {
                                        session,
                                        raw: &raw,
                                        import,
                                        reason,
                                    },
                                );
                            }
                            LoaderError::PlainDiagnostic(reason) if want_pkg == "*" => {
                                return session.import_diagnostic(
                                    LoadSessionImportDiagnosticArgs {
                                        files: &input.files,
                                        raw: &raw,
                                        package: String::new(),
                                        reason: std::mem::take(reason),
                                        qualifier_error: None,
                                    },
                                );
                            }
                            LoaderError::ImportDiagnostic {
                                packages,
                                positions,
                                ..
                            } => {
                                packages.push(input.instance_import_path.to_owned());
                                positions.extend(import_position(
                                    session.source_map,
                                    &input.files,
                                    &raw,
                                ));
                            }
                            _ => {}
                        }
                        error
                    })?;
                if let Some(&dep_idx) = dep_indices.first() {
                    session.resolved_import_cache.insert(cache_key, dep_idx);
                    let dep_key = session.result.packages[dep_idx].import_path.clone();
                    resolved_import_map.insert(raw, dep_key.clone());
                    if !package_imports.contains(&dep_key) {
                        package_imports.push(dep_key);
                    }
                }
            }
        }

        session.import_stack.pop();

        if let Some(&existing) = session.result.by_key.get(&input.canonical_key) {
            return Ok(existing);
        }

        let pkg = LoadedPackage {
            import_path: input.canonical_key.clone(),
            package_name: input.package_name,
            dir: input.dir,
            module_root: input.from_module.map(|m| m.root.clone()),
            module_path: input
                .from_module
                .and_then(|m| m.mod_file.as_ref())
                .map(|mf| mf.module.clone())
                .filter(|s| !s.is_empty()),
            module_version: input.module_version,
            files: input.files,
            ignored_files: input.ignored_files,
            orphaned_files: input.orphaned_files,
            stdlib_imports,
            package_imports,
            resolved_import_map,
        };
        let idx = session.result.packages.len();
        session.result.packages.push(pkg);
        session.result.by_key.insert(input.canonical_key, idx);
        Ok(idx)
    }

    fn load_wildcard_pattern<SM: SourceMap>(
        &mut self,
        CuePackageLoaderLoadWildcardPatternArgs {
            session,
            working_dir,
            pattern,
            requested_pkg,
        }: CuePackageLoaderLoadWildcardPatternArgs<'_, '_, '_, '_, '_, SM>,
    ) -> Result<(), LoaderError> {
        let before = pattern.split("...").next().unwrap_or("");
        let base_rel = rawarg::path(before);
        let search_root = resolve_path(working_dir, &base_rel);
        let mod_ctx = self.registry.find_module_root(&search_root)?;

        if !self.registry.fs().is_dir(&search_root) {
            return Err(LoaderError::PackageNotFound {
                target: pattern.to_owned(),
                reason: format!(
                    "directory '{}' does not exist",
                    rawarg::decode(search_root.as_os_str())
                ),
            });
        }

        // Single parallel pass: one `read_dir` per directory detects `.cue` files and nested
        // `cue.mod` boundaries (which are skipped), so every matched directory shares
        // `mod_ctx` and no per-directory module-root walk is needed.
        let matched_dirs = self.collect_wildcard_dirs(
            &search_root,
            &search_root,
            if session.options.prune_build_dirs {
                PruneBuildDirs::Yes
            } else {
                PruneBuildDirs::No
            },
        )?;

        for dir in matched_dirs {
            let active_mod = mod_ctx.as_ref();
            let bound = active_mod.map_or_else(|| dir.clone(), |m| m.root.clone());
            let display = compute_display_import_path(active_mod, &dir, requested_pkg);
            let instance_import = local_package_import_path(active_mod, &display);

            match self.load_package_dirs(
                session,
                PackageDirSpec {
                    main_module: active_mod,
                    from_module: active_mod,
                    dirs: &[(bound, dir)],
                    display_import_path: &display,
                    instance_import_path: &instance_import,
                    requested_pkg,
                    in_main_module: true,
                    module_lookup: false,
                    resolved_module_version: None,
                },
            ) {
                Ok(idxs) => {
                    for idx in idxs {
                        if !session.result.roots.contains(&idx) {
                            session.result.roots.push(idx);
                        }
                    }
                }
                Err(LoaderError::NoCueFiles { .. }) => {
                    // Wildcard skips directories where requested :pkg / build tags exclude all files.
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Collects directories under `top_root` containing `.cue` files, in sorted depth-first
    /// order. Subdirectories holding their own `cue.mod` are skipped, as are `.`/`_`-prefixed
    /// directories and nested `testdata`. Directories are read in parallel; each is read once.
    fn collect_wildcard_dirs(
        &self,
        _top_root: &Path,
        cur: &Path,
        prune_build_dirs: PruneBuildDirs,
    ) -> Result<Vec<PathBuf>, LoaderError> {
        let prune_build_dirs = matches!(prune_build_dirs, PruneBuildDirs::Yes);
        let root_scan = self.registry.fs().scan_wildcard_dir(
            cur,
            WildcardScanOptions {
                skip_testdata: false,
                prune_build_dirs,
            },
        )?;
        if root_scan.subdirs.is_empty() {
            return Ok(if root_scan.has_cue {
                vec![cur.to_path_buf()]
            } else {
                Vec::new()
            });
        }
        let found: Mutex<Vec<PathBuf>> = Mutex::default();
        let first_err: Mutex<Option<LoaderError>> = Mutex::default();
        rayon::scope(|scope| {
            if root_scan.has_cue {
                found
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(cur.to_path_buf());
            }
            for sub in root_scan.subdirs {
                scope.spawn(|scope| {
                    self.visit_wildcard_dir(CuePackageLoaderVisitWildcardDirArgs {
                        scope,
                        cur: sub,
                        depth: 1,
                        prune_build_dirs,
                        found: &found,
                        first_err: &first_err,
                    });
                });
            }
        });
        if let Some(err) = first_err
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
        {
            return Err(err);
        }
        let mut dirs = found.into_inner().unwrap_or_else(PoisonError::into_inner);
        // Component-wise path order equals a depth-first walk with name-sorted children.
        dirs.sort_unstable();
        Ok(dirs)
    }

    fn visit_wildcard_dir<'s>(
        &'s self,
        CuePackageLoaderVisitWildcardDirArgs {
            scope,
            mut cur,
            mut depth,
            prune_build_dirs,
            found,
            first_err,
        }: CuePackageLoaderVisitWildcardDirArgs<'_, 's>,
    ) {
        let sub_opts = WildcardScanOptions {
            skip_testdata: true,
            prune_build_dirs,
        };
        while depth < PARALLEL_WALK_MAX_DEPTH {
            let mut scan = match self.registry.fs().scan_wildcard_dir(&cur, sub_opts) {
                Ok(s) => s,
                Err(e) => {
                    first_err
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .get_or_insert(e.into());
                    return;
                }
            };
            if scan.has_cue_mod {
                return;
            }
            if scan.has_cue {
                found
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(cur);
            }
            let Some(first) = scan.subdirs.pop() else {
                return;
            };
            for sub in scan.subdirs {
                scope.spawn(move |scope| {
                    self.visit_wildcard_dir(CuePackageLoaderVisitWildcardDirArgs {
                        scope,
                        cur: sub,
                        depth: depth + 1,
                        prune_build_dirs,
                        found,
                        first_err,
                    });
                });
            }
            cur = first;
            depth += 1;
        }

        let mut stack = vec![cur];
        let mut local_found = Vec::new();
        while let Some(dir) = stack.pop() {
            let scan = match self.registry.fs().scan_wildcard_dir(&dir, sub_opts) {
                Ok(s) => s,
                Err(e) => {
                    first_err
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .get_or_insert(e.into());
                    break;
                }
            };
            if scan.has_cue_mod {
                continue;
            }
            if scan.has_cue {
                local_found.push(dir);
            }
            stack.extend(scan.subdirs);
        }
        if !local_found.is_empty() {
            found
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend(local_found);
        }
    }
}

struct CachedScan {
    file_id: Option<FileId>,
    source: Option<String>,
    header: ScannedFileHeader,
}

struct LoadSession<'a, SM> {
    working_dir: &'a Path,
    options: &'a LoadOptions,
    source_map: &'a mut SM,
    import_stack: Vec<String>,
    result: LoadResult,
    dir_cache: FxHashMap<PathBuf, Vec<rscue_core::DirEntry>>,
    file_cache: FxHashMap<PathBuf, CachedScan>,
    resolved_import_cache: FxHashMap<(Option<PathBuf>, String), usize>,
}

impl<'a, SM> LoadSession<'a, SM> {
    fn new(working_dir: &'a Path, options: &'a LoadOptions, source_map: &'a mut SM) -> Self {
        Self {
            working_dir,
            options,
            source_map,
            import_stack: Vec::new(),
            result: LoadResult::default(),
            dir_cache: FxHashMap::default(),
            file_cache: FxHashMap::default(),
            resolved_import_cache: FxHashMap::default(),
        }
    }
}

struct LoadSessionImportDiagnosticArgs<'a0, 'a1> {
    files: &'a0 [LoadedFile],
    raw: &'a1 str,
    package: String,
    reason: String,
    qualifier_error: Option<String>,
}

impl<SM: SourceMap> LoadSession<'_, SM> {
    fn import_diagnostic(
        &self,
        LoadSessionImportDiagnosticArgs {
            files,
            raw,
            package,
            reason,
            qualifier_error,
        }: LoadSessionImportDiagnosticArgs<'_, '_>,
    ) -> LoaderError {
        LoaderError::ImportDiagnostic {
            packages: vec![package],
            positions: import_position(self.source_map, files, raw)
                .into_iter()
                .collect(),
            working_dir: self.working_dir.to_path_buf(),
            reasons: qualifier_error
                .into_iter()
                .chain(std::iter::once(reason))
                .collect(),
        }
    }
}

struct PackageDirSpec<'a> {
    main_module: Option<&'a ModuleContext>,
    from_module: Option<&'a ModuleContext>,
    dirs: &'a [(PathBuf, PathBuf)],
    display_import_path: &'a str,
    instance_import_path: &'a str,
    requested_pkg: Option<&'a str>,
    in_main_module: bool,
    module_lookup: bool,
    resolved_module_version: Option<String>,
}

struct FinalizedPackageInput<'a> {
    canonical_key: String,
    instance_import_path: &'a str,
    package_name: Option<String>,
    dir: PathBuf,
    from_module: Option<&'a ModuleContext>,
    main_module: Option<&'a ModuleContext>,
    module_version: Option<String>,
    files: Vec<LoadedFile>,
    ignored_files: Vec<IgnoredFile>,
    orphaned_files: Vec<PathBuf>,
    raw_imports: BTreeSet<String>,
}

struct FinalizedPackageInputImportFailedArgs<'a0, 'a1, 'a2, 'a3, 'a4, Impl0: SourceMap> {
    session: &'a0 LoadSession<'a1, Impl0>,
    raw: &'a2 str,
    import: ModuleImportPath<'a3>,
    reason: &'a4 str,
}

impl FinalizedPackageInput<'_> {
    fn import_failed(
        &self,
        FinalizedPackageInputImportFailedArgs {
            session,
            raw,
            import,
            reason,
        }: FinalizedPackageInputImportFailedArgs<'_, '_, '_, '_, '_, impl SourceMap>,
    ) -> LoaderError {
        session.import_diagnostic(LoadSessionImportDiagnosticArgs {
            files: &self.files,
            raw,
            package: self.instance_import_path.to_owned(),
            reason: package_lookup_error(import, reason),
            qualifier_error: import_qualifier_error(import),
        })
    }
}

impl<F, S, M, B, R> PackageLoader for CuePackageLoader<F, S, M, B, R>
where
    F: FileSystem,
    S: HeaderScanner,
    M: ModFileParser,
    B: BuildFilter,
    R: OciRegistryClient,
{
    fn load_args<SM: SourceMap, D: DiagnosticSink>(
        &mut self,
        PackageLoaderLoadArgsArgs {
            working_dir,
            args,
            options,
            source_map,
            diagnostics,
        }: PackageLoaderLoadArgsArgs<'_, '_, '_, '_, '_, '_, SM, D>,
    ) -> Result<LoadResult, LoaderError> {
        self.validate_working_module(working_dir)
            .inspect_err(|error| diagnostics.emit(error.to_diagnostic()))?;
        let effective_args: Vec<&str> = if args.is_empty() {
            vec!["."]
        } else {
            args.to_vec()
        };
        let mut pkg_targets: Vec<&str> = Vec::new();
        let mut file_targets: Vec<PathBuf> = Vec::new();

        for &arg in &effective_args {
            let import = parse_import_path(arg);
            if !import.explicit_qualifier && import.version.contains('/') {
                let name = arg
                    .rsplit(std::path::is_separator)
                    .next()
                    .unwrap_or_default();
                let extension = name
                    .rfind('.')
                    .filter(|&dot| dot > 0)
                    .map(|dot| &name[dot..]);
                let message = match extension {
                    Some(".cue") => {
                        file_targets.push(rawarg::path(arg).into_owned());
                        continue;
                    }
                    Some(ext) => format!("unknown file extension {ext}"),
                    None => format!("no encoding specified for file {}", go_quote(arg, '"')),
                };
                let error = LoaderError::PlainDiagnostic(message);
                diagnostics.emit(error.to_diagnostic());
                return Err(error);
            }
            if is_file_arg(self.registry.fs(), working_dir, arg) {
                file_targets.push(rawarg::path(arg).into_owned());
            } else {
                pkg_targets.push(arg);
            }
        }
        if pkg_targets.len() > 1 && pkg_targets.iter().any(|target| is_absolute_package(target)) {
            let error = LoaderError::PlainDiagnostic(
                "only a single package with absolute version may be specified".to_owned(),
            );
            diagnostics.emit(error.to_diagnostic());
            return Err(error);
        }

        let mut result = LoadResult::default();
        for target in pkg_targets {
            let sub = self.load_package(PackageLoaderLoadPackageArgs {
                working_dir,
                target,
                options,
                source_map,
                diagnostics,
            })?;
            merge_load_results(&mut result, sub);
        }

        if !file_targets.is_empty() {
            let refs: Vec<&Path> = file_targets.iter().map(PathBuf::as_path).collect();
            let sub = self.load_files(PackageLoaderLoadFilesArgs {
                working_dir,
                files: &refs,
                options,
                source_map,
                diagnostics,
            })?;
            merge_load_results(&mut result, sub);
        }

        Ok(result)
    }

    fn load_package<SM: SourceMap, D: DiagnosticSink>(
        &mut self,
        PackageLoaderLoadPackageArgs {
            working_dir,
            target,
            options,
            source_map,
            diagnostics,
        }: PackageLoaderLoadPackageArgs<'_, '_, '_, '_, '_, SM, D>,
    ) -> Result<LoadResult, LoaderError> {
        self.load_package_target(CuePackageLoaderLoadPackageTargetArgs {
            working_dir,
            target,
            options,
            source_map,
        })
        .inspect_err(|error| diagnostics.emit(error.to_diagnostic()))
    }

    fn load_files<SM: SourceMap, D: DiagnosticSink>(
        &mut self,
        PackageLoaderLoadFilesArgs {
            working_dir,
            files,
            options,
            source_map,
            diagnostics,
        }: PackageLoaderLoadFilesArgs<'_, '_, '_, '_, '_, '_, SM, D>,
    ) -> Result<LoadResult, LoaderError> {
        self.load_explicit_files(CuePackageLoaderLoadExplicitFilesArgs {
            working_dir,
            files,
            options,
            source_map,
        })
        .inspect_err(|error| diagnostics.emit(error.to_diagnostic()))
    }
}

struct CuePackageLoaderLoadPackageTargetArgs<'a0, 'a1, 'a2, 'a3, SM: SourceMap> {
    working_dir: &'a0 Path,
    target: &'a1 str,
    options: &'a2 LoadOptions,
    source_map: &'a3 mut SM,
}

struct CuePackageLoaderLoadExplicitFilesArgs<'a0, 'a1, 'a2, 'a3, 'a4, SM: SourceMap> {
    working_dir: &'a0 Path,
    files: &'a1 [&'a2 Path],
    options: &'a3 LoadOptions,
    source_map: &'a4 mut SM,
}

impl<F, S, M, B, R> CuePackageLoader<F, S, M, B, R>
where
    F: FileSystem,
    S: HeaderScanner,
    M: ModFileParser,
    B: BuildFilter,
    R: OciRegistryClient,
{
    fn load_package_target<SM: SourceMap>(
        &mut self,
        CuePackageLoaderLoadPackageTargetArgs {
            working_dir,
            target,
            options,
            source_map,
        }: CuePackageLoaderLoadPackageTargetArgs<'_, '_, '_, '_, SM>,
    ) -> Result<LoadResult, LoaderError> {
        let clean_wd = clean_path(working_dir);
        let (base_target, explicit_pkg) = split_target_qualifier(target);

        let mut session = LoadSession::new(&clean_wd, options, source_map);

        if is_absolute_package(target) {
            self.load_absolute_package(&mut session, target)?;
            return Ok(session.result);
        }

        let import = parse_import_path(target);
        if import.explicit_qualifier && import.qualifier.is_empty() {
            return Err(LoaderError::PlainDiagnostic(format!(
                "scoped qualifier {} without file",
                go_quote(target, '"')
            )));
        }
        if import.qualifier == "_" {
            return Err(LoaderError::PlainDiagnostic(format!(
                "invalid import path qualifier _ in {}",
                go_quote(target, '"')
            )));
        }

        if base_target.contains("...") {
            self.load_wildcard_pattern(CuePackageLoaderLoadWildcardPatternArgs {
                session: &mut session,
                working_dir: &clean_wd,
                pattern: base_target,
                requested_pkg: explicit_pkg,
            })?;
            return Ok(session.result);
        }

        let trimmed_dir = base_target.trim_end_matches(['/', '\\']);
        let dir = rawarg::path(if trimmed_dir.is_empty() {
            "."
        } else {
            trimmed_dir
        });
        let resolved_dir = resolve_path(&clean_wd, &dir);
        let is_local = is_local_relative_path(base_target)
            || Path::new(base_target).is_absolute()
            || base_target.ends_with('/')
            || self.registry.fs().is_dir(&resolved_dir);

        if is_local {
            let mod_ctx = self.registry.find_module_root(&resolved_dir)?;
            let bound = mod_ctx
                .as_ref()
                .map_or_else(|| resolved_dir.clone(), |m| m.root.clone());
            let display = compute_display_import_path(mod_ctx.as_ref(), &resolved_dir, None);
            let instance_import = local_package_import_path(mod_ctx.as_ref(), &display);

            let dirs = [(bound, resolved_dir)];
            let root_indices = self.load_package_dirs(
                &mut session,
                PackageDirSpec {
                    main_module: mod_ctx.as_ref(),
                    from_module: mod_ctx.as_ref(),
                    dirs: &dirs,
                    display_import_path: &display,
                    instance_import_path: &instance_import,
                    requested_pkg: explicit_pkg,
                    in_main_module: true,
                    module_lookup: false,
                    resolved_module_version: None,
                },
            )?;
            for idx in root_indices {
                if !session.result.roots.contains(&idx) {
                    session.result.roots.push(idx);
                }
            }
            return Ok(session.result);
        }

        // External / module-qualified import path target (e.g. `github.com/cuenv/cuenv/schema` or `:pkg`).
        let main_mod = self.registry.find_module_root(&clean_wd)?;
        let has_main_module = main_mod
            .as_ref()
            .and_then(|ctx| ctx.mod_file.as_ref())
            .is_some_and(|file| !file.module.is_empty());
        let qualifier_error = import_qualifier_error(import);
        // Go classifies bare stdlib targets before validating their import path bytes.
        if rawarg::has_escaped_bytes(target) && ImportPath::from(import).is_stdlib() {
            return Err(package_target_error(
                qualifier_error.as_deref(),
                stdlib_target_error(target),
            ));
        }
        check_import_path(target).map_err(|error| {
            let reason = error.to_string();
            let lookup_error = if has_main_module {
                package_lookup_error(import, &reason)
            } else {
                reason
            };
            package_target_error(qualifier_error.as_deref(), lookup_error)
        })?;
        let parsed = ImportPath::from(import);
        if parsed.is_stdlib() {
            return Err(LoaderError::PlainDiagnostic(stdlib_target_error(target)));
        }
        if !has_main_module {
            if let Some(major) = &parsed.major_version {
                return Err(LoaderError::PlainDiagnostic(format!(
                    "package {target}: {major} is not a valid version to use as an argument; use a fully qualified version like {major}.0.0, {major}.latest, or @latest"
                )));
            }
            return Err(package_target_error(
                qualifier_error.as_deref(),
                NO_MODULE_IMPORTS.to_owned(),
            ));
        }
        let resolved = self
            .registry
            .resolve_import(ModuleRegistryResolveImportArgs {
                main_module: main_mod.as_ref(),
                from_module: main_mod.as_ref(),
                import_path: &parsed,
                options,
            })
            .map_err(|error| {
                if let LoaderError::ImportFailed(message) = error {
                    return package_target_error(qualifier_error.as_deref(), message);
                }
                let reason =
                    self.registry
                        .package_lookup_reason(CueModuleRegistryPackageLookupReasonArgs {
                            main: main_mod.as_ref(),
                            parsed: &parsed,
                            import,
                            error: &error,
                        });
                package_target_error(
                    qualifier_error.as_deref(),
                    package_lookup_error(import, &reason),
                )
            })?;

        if let Some(message) = qualifier_error {
            return Err(LoaderError::PlainDiagnostic(message));
        }
        if let ResolvedImportTarget::Package {
            dirs,
            module_ctx,
            in_main_module,
            resolved_module_version,
        } = resolved
        {
            let dep_display = parsed.unqualified();
            let root_indices = self.load_package_dirs(
                &mut session,
                PackageDirSpec {
                    main_module: main_mod.as_ref(),
                    from_module: module_ctx.as_deref(),
                    dirs: &dirs,
                    display_import_path: &dep_display,
                    instance_import_path: target,
                    requested_pkg: Some(import.qualifier),
                    in_main_module,
                    module_lookup: true,
                    resolved_module_version,
                },
            )?;
            for idx in root_indices {
                if !session.result.roots.contains(&idx) {
                    session.result.roots.push(idx);
                }
            }
        }
        Ok(session.result)
    }

    fn load_absolute_package<SM: SourceMap>(
        &mut self,
        session: &mut LoadSession<'_, SM>,
        target: &str,
    ) -> Result<(), LoaderError> {
        // Validate the working module before resolving independently of its dependencies.
        let working_module = self.registry.find_module_root(session.working_dir)?;
        let path = rawarg::path(target);
        let normalized = path.is_absolute().then(|| {
            let normalized = diagnostic_filename(session.working_dir, &clean_path(&path));
            if normalized.starts_with("../") {
                format!("./{normalized}")
            } else {
                normalized
            }
        });
        let target = normalized.as_deref().unwrap_or(target);
        if target.ends_with(':') {
            return Err(LoaderError::PlainDiagnostic(format!(
                "scoped qualifier {} without file",
                go_quote(target, '"')
            )));
        }
        let (module, root, dir) = self
            .registry
            .resolve_absolute_package(target, session.options)?;
        let mod_path = Path::new(MODULE_FILE);
        let source = self
            .registry
            .fs()
            .read_source(&root.join(mod_path))
            .map_err(|error| {
                LoaderError::PlainDiagnostic(read_error(MODULE_FILE, error).to_string())
            })?;
        let file = self
            .registry
            .mod_parser
            .parse_strict(mod_path, &source)
            .map_err(module_file_diagnostic)?;
        let version = module.version();
        let mod_ctx = ModuleContext {
            root: root.clone(),
            mod_file: Some(file),
            version: Some(version.to_owned()),
            replacement_imports: None,
        };
        let mut import = parse_import_path(target);
        import.version = semver::major(version);
        // Go seeds the absolute root under its written qualifier, then looks it up
        // by canonical path. A redundant qualifier is dropped from the lookup key.
        if import.explicit_qualifier && !import.canonical().explicit_qualifier {
            return Err(LoaderError::PlainDiagnostic(format!(
                "no dependency found for package {}",
                go_quote(&import.unqualified().to_string(), '"')
            )));
        }
        if import.qualifier == "_" {
            let reason = underscore_qualifier(import);
            return Err(package_target_error(
                Some(&reason),
                package_lookup_error(import, &reason),
            ));
        }
        if import.qualifier.is_empty() {
            return Err(LoaderError::PlainDiagnostic(missing_package_name(import)));
        }
        let dirs = [(root, dir)];
        let dep_display = import.unqualified().to_string();
        let in_main_module = import.qualifier != "*"
            || working_module
                .as_ref()
                .and_then(|ctx| ctx.mod_file.as_ref())
                .is_some_and(|file| tidy_module_path(file) == module.path());
        let roots = self.load_package_dirs(
            session,
            PackageDirSpec {
                main_module: Some(&mod_ctx),
                from_module: Some(&mod_ctx),
                dirs: &dirs,
                display_import_path: &dep_display,
                instance_import_path: &import.to_string(),
                requested_pkg: Some(import.qualifier),
                in_main_module,
                module_lookup: true,
                resolved_module_version: Some(version.to_owned()),
            },
        )?;
        session.result.roots = roots;
        Ok(())
    }

    fn load_explicit_files<SM: SourceMap>(
        &mut self,
        CuePackageLoaderLoadExplicitFilesArgs {
            working_dir,
            files,
            options,
            source_map,
        }: CuePackageLoaderLoadExplicitFilesArgs<'_, '_, '_, '_, '_, SM>,
    ) -> Result<LoadResult, LoaderError> {
        if files.is_empty() {
            return Err(LoaderError::NoCueFiles {
                target: String::new(),
                dir: working_dir.to_path_buf(),
                ignored_count: 0,
            });
        }
        let clean_wd = clean_path(working_dir);
        let abs_files: Vec<PathBuf> = files.iter().map(|f| resolve_path(&clean_wd, f)).collect();
        for f in &abs_files {
            if !self.registry.fs().is_file(f) {
                return Err(LoaderError::PackageNotFound {
                    target: rawarg::decode(f.as_os_str()).into_owned(),
                    reason: "file does not exist".to_owned(),
                });
            }
        }

        let probe_dir = abs_files[0].parent().unwrap_or(&clean_wd);
        let mod_ctx = self.registry.find_module_root(probe_dir)?;
        let scanned = self.read_and_scan_files(&abs_files, options)?;

        let file_ctx = BuildFilterContext {
            in_main_module: true,
            explicit_file_arg: true,
            options: &options.build,
        };

        let mut pkg_name: Option<String> = None;
        let mut first_pkg_file: Option<String> = None;
        let mut loaded_files = Vec::new();
        let mut ignored_files = Vec::new();
        let mut raw_imports = BTreeSet::new();

        for (path, source, header) in scanned {
            if let Some(p) = &header.package {
                match &pkg_name {
                    None => {
                        pkg_name = Some(p.clone());
                        first_pkg_file =
                            path.file_name().and_then(|n| n.to_str()).map(str::to_owned);
                    }
                    Some(existing) if existing != p => {
                        let cur_name = path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("")
                            .to_owned();
                        return Err(LoaderError::MultiplePackages {
                            dir: probe_dir.to_path_buf(),
                            packages: vec![existing.clone(), p.clone()],
                            files: vec![first_pkg_file.unwrap_or_default(), cur_name],
                        });
                    }
                    _ => {}
                }
            }

            match self.filter.should_include(&header, &path, &file_ctx)? {
                BuildDecision::Include => {
                    let path_str = rawarg::decode(path.as_os_str()).into_owned();
                    let file_id = match source_map.file_by_path(&path_str) {
                        Some(id) => id,
                        None => source_map.add_file(path_str, source),
                    };
                    for imp in &header.imports {
                        raw_imports.insert(imp.raw_path.clone());
                    }
                    loaded_files.push(LoadedFile {
                        file_id,
                        path,
                        header,
                    });
                }
                BuildDecision::Exclude(reason) => {
                    ignored_files.push(IgnoredFile { path, reason });
                }
            }
        }

        if loaded_files.is_empty() {
            return Err(LoaderError::NoCueFiles {
                target: "command-line-arguments".to_owned(),
                dir: probe_dir.to_path_buf(),
                ignored_count: ignored_files.len(),
            });
        }

        let mut session = LoadSession::new(&clean_wd, options, source_map);
        let idx = self.finalize_package_with_imports(
            &mut session,
            FinalizedPackageInput {
                canonical_key: "command-line-arguments".to_owned(),
                instance_import_path: "",
                package_name: pkg_name,
                dir: probe_dir.to_path_buf(),
                from_module: mod_ctx.as_ref(),
                main_module: mod_ctx.as_ref(),
                module_version: None,
                files: loaded_files,
                ignored_files,
                orphaned_files: Vec::new(),
                raw_imports,
            },
        )?;
        session.result.roots.push(idx);
        Ok(session.result)
    }
}

fn missing_package_name(import: ModuleImportPath<'_>) -> String {
    let path = go_quote(&import.to_string(), '"');
    format!("cannot determine package name for {path}; set it explicitly with ':'")
}

fn underscore_qualifier(import: ModuleImportPath<'_>) -> String {
    let path = go_quote(&import.to_string(), '"');
    format!("_ is not a valid import path qualifier in {path}")
}

fn import_qualifier_error(import: ModuleImportPath<'_>) -> Option<String> {
    match import.qualifier {
        "" => Some(missing_package_name(import)),
        "_" => Some(underscore_qualifier(import)),
        _ => None,
    }
}

fn package_target_error(qualifier_error: Option<&str>, reason: String) -> LoaderError {
    LoaderError::PlainDiagnostic(match qualifier_error {
        Some(error) => format!("{error}\n{reason}"),
        None => reason,
    })
}

fn stdlib_target_error(target: &str) -> String {
    format!(
        "standard library import path {} cannot be imported as a CUE package",
        go_quote(target, '"')
    )
}

fn package_lookup_error(import: ModuleImportPath<'_>, reason: &str) -> String {
    let path = go_quote(&import.unqualified().to_string(), '"');
    format!("cannot find package {path}: {reason}")
}

fn import_position(
    source_map: &impl SourceMap,
    files: &[LoadedFile],
    raw: &str,
) -> Option<(PathBuf, u32, u32)> {
    let canonical = parse_import_path(raw).canonical();
    let (file, import) = files
        .iter()
        .filter_map(|file| {
            let import = file
                .header
                .imports
                .iter()
                .find(|import| parse_import_path(&import.raw_path).canonical() == canonical)?;
            Some((file, import))
        })
        .min_by_key(|(file, _)| &file.path)?;
    let source = source_map.get_file(file.file_id)?;
    let position = source.byte_line_col(import.position);
    Some((file.path.clone(), position.line, position.col))
}

fn split_target_qualifier(target: &str) -> (&str, Option<&str>) {
    if let Some(colon_idx) = target.rfind(':') {
        let left = &target[..colon_idx];
        let right = &target[colon_idx + 1..];
        // Avoid splitting Windows drive prefixes like `C:\...`
        if !(left.len() == 1 && right.starts_with(['\\', '/'])) {
            let dir_part = if left.is_empty() { "." } else { left };
            return (dir_part, Some(right));
        }
    }
    (target, None)
}

fn is_absolute_package(target: &str) -> bool {
    let version = parse_import_path(target).version;
    !version.is_empty() && semver::major(version) != version
}

fn is_file_arg<F: FileSystem>(fs: &F, working_dir: &Path, arg: &str) -> bool {
    if arg.contains("...") || arg.contains(':') || arg.ends_with('/') || arg.ends_with('\\') {
        return false;
    }
    if parse_import_path(arg).has_target_version() {
        return false;
    }
    let resolved = resolve_path(working_dir, &rawarg::path(arg));
    if fs.is_dir(&resolved) {
        return false;
    }
    std::path::Path::new(arg)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cue"))
        || fs.is_file(&resolved)
}

fn compute_display_import_path(
    mod_ctx: Option<&ModuleContext>,
    dir: &Path,
    pkg: Option<&str>,
) -> String {
    let base = if let Some(ctx) = mod_ctx
        && let Some(mf) = &ctx.mod_file
        && !mf.base_module.is_empty()
    {
        if let Ok(rel) = dir.strip_prefix(&ctx.root) {
            let rel_s = rawarg::decode(rel.as_os_str()).replace('\\', "/");
            if rel_s.is_empty() {
                mf.base_module.clone()
            } else {
                format!("{}/{}", mf.base_module, rel_s)
            }
        } else {
            rawarg::decode(dir.as_os_str()).into_owned()
        }
    } else {
        rawarg::decode(dir.as_os_str()).into_owned()
    };

    match pkg {
        Some(p) if p != "*" && p != "_" => {
            let last = base.rsplit('/').next().unwrap_or("");
            if p == last {
                base
            } else {
                format!("{base}:{p}")
            }
        }
        _ => base,
    }
}

fn local_package_import_path(module: Option<&ModuleContext>, display: &str) -> String {
    let Some(file) = module
        .and_then(|ctx| ctx.mod_file.as_ref())
        .filter(|file| !file.module.is_empty())
    else {
        return String::new();
    };
    let qualified = tidy_module_path(file);
    // Relative CLI targets inherit the main module's version in Go's newRelInstance.
    let mut import = parse_import_path(&qualified).unqualified();
    import.path = parse_import_path(display).path;
    import.to_string()
}

fn build_canonical_pkg_key(
    base_import: &str,
    pkg_name: Option<&str>,
    module_version: Option<&str>,
) -> String {
    let (base_no_qual, _) = split_target_qualifier(base_import);
    let mut out = if let Some(ver) = module_version
        && let Some(maj) = semver_major(ver)
        && !base_no_qual.contains('@')
    {
        format!("{base_no_qual}@{maj}")
    } else {
        base_no_qual.to_owned()
    };

    if let Some(pkg) = pkg_name {
        let last = base_no_qual
            .split('@')
            .next()
            .unwrap_or(base_no_qual)
            .rsplit('/')
            .next()
            .unwrap_or("");
        if pkg != last {
            out.push(':');
            out.push_str(pkg);
        }
    }
    out
}

fn merge_load_results(dst: &mut LoadResult, src: LoadResult) {
    let mut remapped: FxHashMap<usize, usize> = FxHashMap::default();
    for (old_idx, pkg) in src.packages.into_iter().enumerate() {
        let new_idx = if let Some(&existing) = dst.by_key.get(&pkg.import_path) {
            existing
        } else {
            let idx = dst.packages.len();
            dst.by_key.insert(pkg.import_path.clone(), idx);
            dst.packages.push(pkg);
            idx
        };
        remapped.insert(old_idx, new_idx);
    }
    for old_root in src.roots {
        if let Some(&new_root) = remapped.get(&old_root)
            && !dst.roots.contains(&new_root)
        {
            dst.roots.push(new_root);
        }
    }
}

fn path_depth(p: &Path) -> usize {
    p.components().count()
}

fn is_inside_cue_mod(abs_dir: &Path) -> bool {
    let mut last_part = "";
    let mut cur = abs_dir;
    loop {
        let base = cur.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if base == "cue.mod" {
            return !matches!(last_part, "pkg" | "usr" | "gen");
        }
        let Some(parent) = cur.parent() else {
            return false;
        };
        if parent == cur {
            return false;
        }
        cur = parent;
        last_part = base;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::CueCacheLayoutWriteExtractedToMemoryArgs;
    use rscue_core::{InMemorySourceMap, MemoryFileSystem, VecDiagnosticSink};
    use std::io::Write;
    use std::sync::Arc;

    #[cfg(unix)]
    #[test]
    #[expect(
        clippy::similar_names,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    fn loads_raw_byte_file_and_package_arguments() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt as _;

        let file = Path::new(OsStr::from_bytes(b"/repo/dir\xff/file\xfe.cue"));
        let fs = MemoryFileSystem::new().with_file(file, "package app\nx: 1\n");
        let mut loader = CuePackageLoader::with_offline_fs(&fs);
        for arg in [
            b"./dir\xff/file\xfe.cue".as_slice(),
            b"./dir\xff",
            b"./dir\xff/...",
        ] {
            let arg = rawarg::decode(OsStr::from_bytes(arg));
            let mut source_map = InMemorySourceMap::new();
            let loaded = loader
                .load_args(PackageLoaderLoadArgsArgs {
                    working_dir: Path::new("/repo"),
                    args: &[&arg],
                    options: &LoadOptions::default(),
                    source_map: &mut source_map,
                    diagnostics: &mut VecDiagnosticSink::new(),
                })
                .unwrap();
            let loaded_file = &loaded.primary().unwrap().files[0];
            assert_eq!(loaded_file.path, file);
            let source = source_map.get_file(loaded_file.file_id).unwrap();
            assert_eq!(
                rawarg::to_bytes(source.path()).as_ref(),
                file.as_os_str().as_bytes()
            );
        }
    }

    #[test]
    fn memory_fs_ancestor_inheritance_and_submodule_isolation() {
        let fs = MemoryFileSystem::new()
            .with_file(
                "/repo/cue.mod/module.cue",
                r#"module: "example.com/root"
language: version: "v0.18.0"
"#,
            )
            .with_file("/repo/env.cue", "package cuenv\nrootVal: 1\n")
            .with_file("/repo/other.cue", "package other\nignoreMe: 2\n")
            .with_file("/repo/projects/env.cue", "package cuenv\nprojVal: 3\n")
            .with_file("/repo/projects/app/env.cue", "package cuenv\nappVal: 4\n")
            .with_file(
                "/repo/projects/app/env_test.cue",
                "package cuenv\ntestVal: 5\n",
            )
            .with_file(
                "/repo/projects/app/.rules.cue",
                "package cuenv\ndotVal: 6\n",
            )
            // Nested submodule with its own cue.mod/module.cue
            .with_file(
                "/repo/projects/submod/cue.mod/module.cue",
                r#"module: "example.com/sub@v0"
language: version: "v0.18.0"
"#,
            )
            .with_file(
                "/repo/projects/submod/sub.cue",
                "package cuenv\nsubVal: 7\n",
            );

        let mut loader = CuePackageLoader::with_offline_fs(&fs);
        let mut sm = InMemorySourceMap::new();
        let mut diags = VecDiagnosticSink::new();
        let opts = LoadOptions::default();

        // Loading /repo/projects/app inherits /repo/env.cue & /repo/projects/env.cue (same package cuenv)
        // and excludes env_test.cue and .rules.cue and /repo/other.cue!
        let res = loader
            .load_package(PackageLoaderLoadPackageArgs {
                working_dir: Path::new("/repo"),
                target: "./projects/app",
                options: &opts,
                source_map: &mut sm,
                diagnostics: &mut diags,
            })
            .unwrap();
        assert!(!diags.has_errors());
        let pkg = res.primary().unwrap();
        let loaded_paths: Vec<&Path> = pkg.files.iter().map(|f| f.path.as_path()).collect();
        assert_eq!(
            loaded_paths,
            vec![
                Path::new("/repo/env.cue"),
                Path::new("/repo/projects/env.cue"),
                Path::new("/repo/projects/app/env.cue"),
            ]
        );
        assert_eq!(pkg.package_name.as_deref(), Some("cuenv"));
        assert_eq!(pkg.ignored_files.len(), 2);

        // Loading inside nested submodule stops at submod's cue.mod and does NOT inherit /repo/env.cue!
        let sub_res = loader
            .load_package(PackageLoaderLoadPackageArgs {
                working_dir: Path::new("/repo"),
                target: "./projects/submod",
                options: &opts,
                source_map: &mut sm,
                diagnostics: &mut diags,
            })
            .unwrap();
        let sub_pkg = sub_res.primary().unwrap();
        let sub_paths: Vec<&Path> = sub_pkg.files.iter().map(|f| f.path.as_path()).collect();
        assert_eq!(sub_paths, vec![Path::new("/repo/projects/submod/sub.cue")]);
        assert_eq!(sub_pkg.module_path.as_deref(), Some("example.com/sub@v0"));
    }

    #[test]
    fn memory_fs_pkg_qualifier_build_tags_and_cue_mod_pkg_usr_gen() {
        let fs = MemoryFileSystem::new()
            .with_file(
                "/app/cue.mod/module.cue",
                "module: \"example.com/app\"\nlanguage: version: \"v0.18.0\"\n",
            )
            .with_file(
                "/app/main.cue",
                r#"package app
import (
    "example.com/vendored/lib"
    "example.com/localgen/x:custom"
)
a: lib.val + x.v
"#,
            )
            .with_file("/app/alt.cue", "package alt\nb: 2\n")
            .with_file(
                "/app/prod.cue",
                "@if(prod && !dryrun)\npackage app\nenv: \"production\"\n",
            )
            .with_file("/app/dev.cue", "@if(!prod)\npackage app\nenv: \"dev\"\n")
            .with_file("/app/.hidden.cue", "package app\nh: 1\n")
            .with_file(
                "/app/cue.mod/pkg/example.com/vendored/lib/lib.cue",
                "package lib\nval: 10\n",
            )
            .with_file(
                "/app/cue.mod/gen/example.com/localgen/x/g.cue",
                "package custom\nv: 1\n",
            )
            .with_file(
                "/app/cue.mod/usr/example.com/localgen/x/u.cue",
                "package custom\nw: 2\n",
            );

        let mut loader = CuePackageLoader::with_offline_fs(&fs);
        let mut sm = InMemorySourceMap::new();
        let mut diags = VecDiagnosticSink::new();

        // Without `:pkg` selector, /app has two packages (app and alt) -> MultiplePackages error
        let err = loader
            .load_package(PackageLoaderLoadPackageArgs {
                working_dir: Path::new("/app"),
                target: ".",
                options: &LoadOptions::default(),
                source_map: &mut sm,
                diagnostics: &mut diags,
            })
            .unwrap_err();
        assert!(matches!(err, LoaderError::MultiplePackages { .. }));

        // With `.:app` and `prod` tag -> loads main.cue, prod.cue, plus vendored + gen/usr deps!
        let mut opts = LoadOptions::default();
        opts.build.tags = vec!["prod".to_owned()];
        diags.clear();
        let res = loader
            .load_package(PackageLoaderLoadPackageArgs {
                working_dir: Path::new("/app"),
                target: ".:app",
                options: &opts,
                source_map: &mut sm,
                diagnostics: &mut diags,
            })
            .unwrap();
        assert!(!diags.has_errors());
        let root_pkg = res.primary().unwrap();
        let root_files: Vec<&Path> = root_pkg.files.iter().map(|f| f.path.as_path()).collect();
        assert_eq!(
            root_files,
            vec![Path::new("/app/main.cue"), Path::new("/app/prod.cue")]
        );
        assert_eq!(root_pkg.package_imports.len(), 2);

        let gen_pkg = res.get("example.com/localgen/x:custom").unwrap();
        let gen_files: Vec<&Path> = gen_pkg.files.iter().map(|f| f.path.as_path()).collect();
        assert_eq!(
            gen_files,
            vec![
                Path::new("/app/cue.mod/gen/example.com/localgen/x/g.cue"),
                Path::new("/app/cue.mod/usr/example.com/localgen/x/u.cue"),
            ]
        );

        // Explicit file mode allows dotfiles and standalone files without package decl
        let fs_standalone = MemoryFileSystem::new()
            .with_file("/tmp/standalone.cue", "a: 1\nb: \"hello\"\n")
            .with_file("/tmp/.rules.cue", "package rules\nx: true\n");
        let mut s_loader = CuePackageLoader::with_offline_fs(&fs_standalone);
        let standalone = s_loader
            .load_files(PackageLoaderLoadFilesArgs {
                working_dir: Path::new("/tmp"),
                files: &[Path::new("standalone.cue")],
                options: &LoadOptions::default(),
                source_map: &mut sm,
                diagnostics: &mut diags,
            })
            .unwrap();
        assert_eq!(standalone.primary().unwrap().package_name, None);
        assert_eq!(standalone.primary().unwrap().files.len(), 1);

        let dot = s_loader
            .load_args(PackageLoaderLoadArgsArgs {
                working_dir: Path::new("/tmp"),
                args: &[".rules.cue"],
                options: &LoadOptions::default(),
                source_map: &mut sm,
                diagnostics: &mut diags,
            })
            .unwrap();
        assert_eq!(
            dot.primary().unwrap().package_name.as_deref(),
            Some("rules")
        );
    }

    #[test]
    fn resolves_cached_modules_and_oci_download_into_cache() {
        let mem = Arc::new(
            MemoryFileSystem::new()
                .with_file(
                    "/work/cue.mod/module.cue",
                    r#"module: "example.com/consumer"
language: version: "v0.18.0"
deps: {
    "example.com/remote@v0": {
        v: "v0.3.0"
    }
}
"#,
                )
                .with_file(
                    "/work/app.cue",
                    "package consumer\nimport \"example.com/remote/schema\"\nx: schema.#Cfg\n",
                ),
        );

        // Build module zip and populate MemoryFileSystem cache via CueCacheLayout
        let mut zip_bytes = Vec::new();
        {
            let mut zw = zip::ZipWriter::new(std::io::Cursor::new(&mut zip_bytes));
            let zopts = zip::write::SimpleFileOptions::default();
            zw.start_file("cue.mod/module.cue", zopts).unwrap();
            zw.write_all(b"module: \"example.com/remote@v0\"\nlanguage: version: \"v0.18.0\"\n")
                .unwrap();
            zw.start_file("schema/cfg.cue", zopts).unwrap();
            zw.write_all(b"package schema\nimport \"strings\"\n#Cfg: strings.MinRunes(1)\n")
                .unwrap();
            zw.finish().unwrap();
        }
        let cache = CueCacheLayout::from_cue_cache_dir("/cuecache");
        cache
            .write_extracted_to_memory(CueCacheLayoutWriteExtractedToMemoryArgs {
                mem_fs: &mem,
                base_module: "example.com/remote",
                version: "v0.3.0",
                mod_file_bytes: b"module: \"example.com/remote@v0\"\n",
                zip_bytes: &zip_bytes,
            })
            .unwrap();

        let mut loader = CuePackageLoader::with_offline_fs(Arc::clone(&mem));
        let mut sm = InMemorySourceMap::new();
        let mut diags = VecDiagnosticSink::new();
        let opts = LoadOptions {
            cache_roots: vec![cache],
            ..Default::default()
        };
        let res = loader
            .load_package(PackageLoaderLoadPackageArgs {
                working_dir: Path::new("/work"),
                target: ".",
                options: &opts,
                source_map: &mut sm,
                diagnostics: &mut diags,
            })
            .unwrap();
        assert!(!diags.has_errors());
        let root = res.primary().unwrap();
        assert_eq!(
            root.resolved_import_map
                .get("example.com/remote/schema")
                .map(String::as_str),
            Some("example.com/remote/schema@v0")
        );
        let dep = res.get("example.com/remote/schema@v0").unwrap();
        assert_eq!(dep.module_version.as_deref(), Some("v0.3.0"));
        assert_eq!(dep.stdlib_imports, vec!["strings"]);
        assert_eq!(dep.files.len(), 1);
    }

    #[test]
    fn parallel_and_sequential_loading_produce_identical_sourcemap_and_file_order() {
        let fs = MemoryFileSystem::new()
            .with_file(
                "/pkg/cue.mod/module.cue",
                "module: \"example.com/par\"\nlanguage: version: \"v0.18.0\"\n",
            )
            .with_file("/pkg/z.cue", "package par\nz: 1\n")
            .with_file("/pkg/a.cue", "package par\na: 2\n")
            .with_file("/pkg/m.cue", "package par\nm: 3\n")
            .with_file("/pkg/sub/b.cue", "package par\nb: 4\n");

        let mut sm_par = InMemorySourceMap::new();
        let mut sm_seq = InMemorySourceMap::new();
        let mut d1 = VecDiagnosticSink::new();
        let mut d2 = VecDiagnosticSink::new();

        let mut l1 = CuePackageLoader::with_offline_fs(&fs);
        let mut l2 = CuePackageLoader::with_offline_fs(&fs);

        let r_par = l1
            .load_package(PackageLoaderLoadPackageArgs {
                working_dir: Path::new("/pkg"),
                target: "./sub",
                options: &LoadOptions {
                    parallel: true,
                    ..Default::default()
                },
                source_map: &mut sm_par,
                diagnostics: &mut d1,
            })
            .unwrap();
        let r_seq = l2
            .load_package(PackageLoaderLoadPackageArgs {
                working_dir: Path::new("/pkg"),
                target: "./sub",
                options: &LoadOptions {
                    parallel: false,
                    ..Default::default()
                },
                source_map: &mut sm_seq,
                diagnostics: &mut d2,
            })
            .unwrap();

        assert_eq!(r_par, r_seq);
        assert_eq!(sm_par.len(), sm_seq.len());
        let paths: Vec<&Path> = r_par
            .primary()
            .unwrap()
            .files
            .iter()
            .map(|f| f.path.as_path())
            .collect();
        assert_eq!(
            paths,
            vec![
                Path::new("/pkg/a.cue"),
                Path::new("/pkg/m.cue"),
                Path::new("/pkg/z.cue"),
                Path::new("/pkg/sub/b.cue"),
            ]
        );
    }

    #[test]
    fn detects_import_cycles_and_guards_cue_mod_dir() {
        let fs = MemoryFileSystem::new()
            .with_file(
                "/cyc/cue.mod/module.cue",
                "module: \"example.com/cyc\"\nlanguage: version: \"v0.18.0\"\n",
            )
            .with_file(
                "/cyc/a/a.cue",
                "package a\nimport \"example.com/cyc/b\"\nx: b.y\n",
            )
            .with_file(
                "/cyc/b/b.cue",
                "package b\nimport \"example.com/cyc/a\"\ny: a.x\n",
            );

        let mut loader = CuePackageLoader::with_offline_fs(&fs);
        let mut sm = InMemorySourceMap::new();
        let mut diags = VecDiagnosticSink::new();
        let err = loader
            .load_package(PackageLoaderLoadPackageArgs {
                working_dir: Path::new("/cyc"),
                target: "./a",
                options: &LoadOptions::default(),
                source_map: &mut sm,
                diagnostics: &mut diags,
            })
            .unwrap_err();
        assert!(matches!(err, LoaderError::ImportCycle { .. }));
        assert_eq!(diags.diagnostics().len(), 1);

        let cue_mod_err = loader
            .load_package(PackageLoaderLoadPackageArgs {
                working_dir: Path::new("/cyc/cue.mod"),
                target: ".",
                options: &LoadOptions::default(),
                source_map: &mut sm,
                diagnostics: &mut diags,
            })
            .unwrap_err();
        assert!(matches!(cue_mod_err, LoaderError::InvalidPath { .. }));
        assert_eq!(diags.diagnostics().len(), 2);
    }

    #[test]
    fn wildcard_patterns_test_files_all_cue_files_and_local_replace() {
        let fs = MemoryFileSystem::new()
            .with_file(
                "/ws/cue.mod/module.cue",
                "module: \"example.com/ws\"\nlanguage: version: \"v0.18.0\"\ndeps: \"example.com/repl@v0\": v: \"v0.1.0\"\n",
            )
            .with_file(
                "/ws/cue.mod/local-module.cue",
                "deps: \"example.com/repl@v0\": replaceWith: \"../repl\"\n",
            )
            .with_file(
                "/repl/cue.mod/module.cue",
                "module: \"example.com/repl@v0\"\nlanguage: version: \"v0.18.0\"\n",
            )
            .with_file("/repl/api/api.cue", "package api\nok: true\n")
            .with_file(
                "/ws/svc/svc.cue",
                "package svc\nimport \"example.com/repl/api\"\nres: api.ok\n",
            )
            .with_file("/ws/svc/svc_test.cue", "package svc\ntestOk: true\n")
            .with_file("/ws/svc/ignored.cue", "@ignore()\npackage svc\nign: 1\n")
            .with_file("/ws/submod/cue.mod/module.cue", "module: \"example.com/sub\"\nlanguage: version: \"v0.18.0\"\n")
            .with_file("/ws/submod/x.cue", "package sub\nx: 1\n");

        let mut loader = CuePackageLoader::with_offline_fs(&fs);
        let mut sm = InMemorySourceMap::new();
        let mut diags = VecDiagnosticSink::new();

        // Wildcard `./...` skips `submod`, skips `cue.mod`, loads `/ws/svc` with local replacement `/repl/api`
        let wild = loader
            .load_args(PackageLoaderLoadArgsArgs {
                working_dir: Path::new("/ws"),
                args: &["./...:svc"],
                options: &LoadOptions::default(),
                source_map: &mut sm,
                diagnostics: &mut diags,
            })
            .unwrap();
        assert_eq!(wild.roots.len(), 1);
        assert!(wild.get("example.com/repl/api@v0").is_some());
        assert!(wild.get("example.com/sub").is_none());

        // `include_tests` and `all_cue_files` include test + @ignore files
        let mut opts = LoadOptions::default();
        opts.build.include_tests = true;
        opts.build.all_cue_files = true;
        let full = loader
            .load_package(PackageLoaderLoadPackageArgs {
                working_dir: Path::new("/ws"),
                target: "./svc",
                options: &opts,
                source_map: &mut sm,
                diagnostics: &mut diags,
            })
            .unwrap();
        assert_eq!(full.primary().unwrap().files.len(), 3);
    }

    #[test]
    fn oci_cache_miss_downloads_extracts_to_disk_and_hits_cache_on_reload() {
        use crate::registry::{CueRegistryConfig, UreqOciRegistryClient, sha256_digest};
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::thread;

        let temp_base = std::env::temp_dir().join(format!(
            "rscue_loader_oci_e2e_{}_{}",
            std::process::id(),
            0xfeed_u32
        ));
        let _ = crate::cache::remove_cache_dir(&temp_base);
        let work_dir = temp_base.join("work");
        let cache_dir = temp_base.join("cache");
        std::fs::create_dir_all(work_dir.join("cue.mod")).unwrap();
        std::fs::write(
            work_dir.join("cue.mod/module.cue"),
            "module: \"example.com/consumer\"\nlanguage: version: \"v0.18.0\"\ndeps: \"example.com/oci/pkg@v0\": v: \"v0.2.1\"\n",
        )
        .unwrap();
        std::fs::write(
            work_dir.join("main.cue"),
            "package consumer\nimport \"example.com/oci/pkg/sub\"\nx: sub.val\n",
        )
        .unwrap();

        let ext_mod = b"module: \"example.com/oci/pkg@v0\"\nlanguage: version: \"v0.18.0\"\n";
        let mut zip_bytes = Vec::new();
        {
            let mut zw = zip::ZipWriter::new(std::io::Cursor::new(&mut zip_bytes));
            let zopts = zip::write::SimpleFileOptions::default();
            zw.start_file("cue.mod/module.cue", zopts).unwrap();
            zw.write_all(ext_mod).unwrap();
            zw.start_file("sub/sub.cue", zopts).unwrap();
            zw.write_all(b"package sub\nval: \"from-oci\"\n").unwrap();
            zw.finish().unwrap();
        }
        let zip_digest = sha256_digest(&zip_bytes);
        let mod_digest = sha256_digest(ext_mod);
        let manifest_json = serde_json::json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "config": {
                "mediaType": "application/vnd.cue.module.v1+json",
                "digest": "sha256:44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a",
                "size": 2
            },
            "layers": [
                { "mediaType": "application/zip", "digest": zip_digest, "size": zip_bytes.len() },
                { "mediaType": "application/vnd.cue.modulefile.v1", "digest": mod_digest, "size": ext_mod.len() }
            ]
        })
        .to_string();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            // Like Go cue, source loading fetches the manifest and zip.
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let first = req.lines().next().unwrap_or("");
                if first.contains("/manifests/") {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.oci.image.manifest.v1+json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        manifest_json.len()
                    );
                    stream.write_all(hdr.as_bytes()).unwrap();
                    stream.write_all(manifest_json.as_bytes()).unwrap();
                } else if first.contains(&zip_digest) {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/zip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        zip_bytes.len()
                    );
                    stream.write_all(hdr.as_bytes()).unwrap();
                    stream.write_all(&zip_bytes).unwrap();
                }
            }
        });

        let reg_cfg = CueRegistryConfig::parse(&format!("{addr}+insecure")).unwrap();
        let oci = UreqOciRegistryClient::with_environment(
            reg_cfg,
            crate::auth::Environment::from_vars([(
                "CUE_CONFIG_DIR",
                "/nonexistent/rscue-test-config",
            )]),
        );
        let reg = CueModuleRegistry::new(CueModuleRegistryNewArgs {
            fs: OsFileSystem,
            mod_parser: CueModFileParser,
            registry: oci,
            allow_disk_cache_write: true,
        });
        let mut loader = CuePackageLoader::new(CuePackageLoaderNewArgs {
            registry: reg,
            scanner: FastHeaderScanner,
            mod_parser: CueModFileParser,
            filter: DefaultBuildFilter,
        });

        let cache_layout = CueCacheLayout::from_cue_cache_dir(&cache_dir);
        let opts = LoadOptions {
            cache_roots: vec![cache_layout.clone()],
            writable_cache: Some(cache_layout.clone()),
            ..Default::default()
        };

        let mut sm = InMemorySourceMap::new();
        let mut diags = VecDiagnosticSink::new();
        let res = loader
            .load_package(PackageLoaderLoadPackageArgs {
                working_dir: &work_dir,
                target: ".",
                options: &opts,
                source_map: &mut sm,
                diagnostics: &mut diags,
            })
            .unwrap();
        assert!(!diags.has_errors());
        let metadata = cache_layout
            .download_file("example.com/oci/pkg", "v0.2.1", "mod")
            .unwrap();
        assert!(!metadata.exists());
        let dep = res.get("example.com/oci/pkg/sub@v0").unwrap();
        assert_eq!(dep.module_version.as_deref(), Some("v0.2.1"));
        assert!(
            cache_layout
                .find_extracted(&OsFileSystem, "example.com/oci/pkg", "v0.2.1")
                .unwrap()
                .is_some()
        );

        handle.join().unwrap();

        // Reload using offline loader -> zero network access, hits extracted disk cache!
        let mut offline_loader = CuePackageLoader::with_offline_fs(OsFileSystem);
        let res2 = offline_loader
            .load_package(PackageLoaderLoadPackageArgs {
                working_dir: &work_dir,
                target: ".",
                options: &opts,
                source_map: &mut sm,
                diagnostics: &mut diags,
            })
            .unwrap();
        assert_eq!(
            res2.get("example.com/oci/pkg/sub@v0").unwrap().files.len(),
            1
        );

        let _ = crate::cache::remove_cache_dir(&temp_base);
    }

    #[test]
    fn wildcard_prunes_build_and_dep_dirs_safely_and_honors_explicit_paths() {
        let fs = MemoryFileSystem::new()
            .with_file(
                "/ws/cue.mod/module.cue",
                "module: \"example.com/ws\"\nlanguage: version: \"v0.18.0\"\n",
            )
            .with_file("/ws/app/app.cue", "package app\nok: true\n")
            // Unconditional skip for node_modules under wildcard
            .with_file("/ws/node_modules/pkg/a.cue", "package pkg\nnm: 1\n")
            // Cargo.toml + target/ -> target skipped
            .with_file("/ws/rust_app/Cargo.toml", "[package]\nname = \"x\"\n")
            .with_file("/ws/rust_app/target/gen/a.cue", "package gen\nr: 1\n")
            .with_file("/ws/rust_app/cue/r.cue", "package r\nok: true\n")
            // pom.xml + target/ -> target skipped
            .with_file("/ws/java_app/pom.xml", "<project/>")
            .with_file("/ws/java_app/target/gen/j.cue", "package gen\nj: 1\n")
            // build.zig + zig-out/ + zig-cache/ -> skipped
            .with_file("/ws/zig_app/build.zig", "pub fn build() void {}")
            .with_file("/ws/zig_app/zig-out/o.cue", "package o\nz: 1\n")
            .with_file("/ws/zig_app/zig-cache/c.cue", "package c\nz: 2\n")
            // User directory named `target/` WITHOUT Cargo.toml/pom.xml -> preserved!
            .with_file("/ws/target/user.cue", "package target\nkept: true\n");

        let mut loader = CuePackageLoader::with_offline_fs(&fs);
        let mut sm = InMemorySourceMap::new();
        let mut diags = VecDiagnosticSink::new();
        let res = loader
            .load_package(PackageLoaderLoadPackageArgs {
                working_dir: Path::new("/ws"),
                target: "./...",
                options: &LoadOptions::default(),
                source_map: &mut sm,
                diagnostics: &mut diags,
            })
            .unwrap();
        let keys: Vec<&str> = res
            .packages
            .iter()
            .map(|p| p.import_path.as_str())
            .collect();
        assert_eq!(
            keys,
            vec![
                "example.com/ws/app",
                "example.com/ws/rust_app/cue:r",
                "example.com/ws/target",
            ]
        );

        // Explicit direct paths still load even when prune_build_dirs is true.
        let mut sm_exp = InMemorySourceMap::new();
        let mut d_exp = VecDiagnosticSink::new();
        let r_nm = loader
            .load_package(PackageLoaderLoadPackageArgs {
                working_dir: Path::new("/ws"),
                target: "./node_modules/pkg",
                options: &LoadOptions::default(),
                source_map: &mut sm_exp,
                diagnostics: &mut d_exp,
            })
            .unwrap();
        assert_eq!(r_nm.primary().unwrap().package_name.as_deref(), Some("pkg"));

        let r_target = loader
            .load_package(PackageLoaderLoadPackageArgs {
                working_dir: Path::new("/ws"),
                target: "./rust_app/target/gen",
                options: &LoadOptions::default(),
                source_map: &mut sm_exp,
                diagnostics: &mut d_exp,
            })
            .unwrap();
        assert_eq!(
            r_target.primary().unwrap().package_name.as_deref(),
            Some("gen")
        );

        // Disabling `prune_build_dirs` walks everything including node_modules and Cargo target.
        let mut sm_all = InMemorySourceMap::new();
        let mut d_all = VecDiagnosticSink::new();
        let r_all = loader
            .load_package(PackageLoaderLoadPackageArgs {
                working_dir: Path::new("/ws"),
                target: "./...",
                options: &LoadOptions {
                    prune_build_dirs: false,
                    ..Default::default()
                },
                source_map: &mut sm_all,
                diagnostics: &mut d_all,
            })
            .unwrap();
        assert_eq!(r_all.packages.len(), 8);
    }
}
