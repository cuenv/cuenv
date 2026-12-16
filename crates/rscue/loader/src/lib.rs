//! CUE module discovery, package loading, ancestor inheritance, and OCI registry resolution.
//!
//! `rscue-loader` uses a trait-first architecture with static dispatch on hot paths:
//! - [`HeaderScanner`] (with [`FastHeaderScanner`] decoupled from `rscue-parser`)
//! - [`ModFileParser`] (with [`CueModFileParser`] for `cue.mod/module.cue`)
//! - [`BuildFilter`] (with [`DefaultBuildFilter`] for `@if(...)`, `@ignore()`, dotfiles, `_test.cue`)
//! - [`OciRegistryClient`] (with [`UreqOciRegistryClient`] and [`OfflineRegistryClient`])
//! - [`ModuleRegistry`] (with [`CueModuleRegistry`])
//! - [`PackageLoader`] (with [`CuePackageLoader`] and [`DefaultCueLoader`])

pub mod auth;
pub mod cache;
pub mod cueversion;
pub mod error;
pub mod filter;
pub mod import_path;
pub mod loader;
pub mod mirror;
mod mod_registry;
pub mod modedit;
pub mod modfile;
pub mod modload;
mod modload_error;
pub mod module;
pub mod modzip;
pub mod publish;
pub mod registry;
pub mod registry_config;
mod replacement;
mod scan_cursor;
pub mod scanner;
pub mod semver;
#[cfg(feature = "mock-registry")]
pub mod testing;
pub mod vcs;

pub use cache::{
    CueCacheLayout, escape_cue_path, escape_cue_version, read_validated_zip_entries,
    remove_cache_dir,
};
pub use error::LoaderError;
pub use filter::{
    BuildDecision, BuildFilter, BuildFilterContext, BuildOptions, DefaultBuildFilter, ExcludeReason,
};
pub use import_path::{
    ImportPath, clean_path, compare_semver, is_local_relative_path, is_valid_cue_package_ident,
    is_valid_major_version, join_slash_subpath, resolve_path, semver_major, split_module_version,
};
pub use loader::{
    CueModuleRegistry, CuePackageLoader, DefaultCueLoader, IgnoredFile, LoadOptions, LoadResult,
    LoadedFile, LoadedPackage, ModuleContext, ModuleRegistry, PackageLoader,
    PackageLoaderLoadArgsArgs, PackageLoaderLoadFilesArgs, PackageLoaderLoadPackageArgs,
    ResolvedImportTarget,
};
pub use modfile::{
    CueModFileParser, LOCAL_MODULE_FILE, LanguageConfig, MODULE_FILE, ModFileError, ModFileParser,
    ModValue, ModuleDep, ModuleFile, ResolvedDep, SourceConfig, SourceKind,
};
pub use registry::{
    CueRegistryConfig, DEFAULT_CUE_REGISTRY, DownloadedModuleArchive, ManifestFetchError,
    OciDescriptor, OciMirrorDestination, OciMirrorSource, OciModuleManifest, OciPushClient,
    OciRegistryClient, OfflineRegistryClient, RawManifest, RegistryHost, RegistryLocation,
    UreqOciRegistryClient,
};
pub use replacement::ReplacementError;
pub use scanner::{
    BuildAttr, BuildExpr, FastHeaderScanner, HeaderScanner, ScannedFileHeader, ScannedImport,
    eval_build_expr, parse_build_expr,
};
