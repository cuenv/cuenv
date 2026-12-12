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
pub mod modfile;
pub mod modload;
pub mod module;
pub mod registry;
pub mod registry_config;
mod scan_cursor;
pub mod scanner;
pub mod semver;
#[cfg(feature = "test-support")]
pub mod testing;

pub use cache::{
    CueCacheLayout, escape_cue_path, escape_cue_version, read_validated_zip_entries, remove_cache_dir,
};
pub use error::LoaderError;
pub use filter::{
    BuildDecision, BuildFilter, BuildFilterContext, BuildOptions, DefaultBuildFilter, ExcludeReason,
};
pub use import_path::{
    ImportPath, clean_path, compare_semver, is_local_relative_path, is_valid_cue_package_ident,
    is_valid_major_version, is_valid_semver, join_slash_subpath, resolve_path, semver_major,
    split_module_version,
};
pub use loader::{
    CueModuleRegistry, CuePackageLoader, DefaultCueLoader, IgnoredFile, LoadOptions, LoadResult,
    LoadedFile, LoadedPackage, ModuleContext, ModuleRegistry, PackageLoader, ResolvedImportTarget,
};
pub use modfile::{
    CueModFileParser, LanguageConfig, ModFileParser, ModValue, ModuleDep, ModuleFile, ResolvedDep,
    SourceConfig,
};
pub use registry::{
    CueRegistryConfig, DEFAULT_CUE_REGISTRY, DownloadedModuleArchive, OciDescriptor,
    OciModuleManifest, OciRegistryClient, OfflineRegistryClient, RegistryHost, RegistryLocation,
    UreqOciRegistryClient,
};
pub use scanner::{
    BuildAttr, BuildExpr, FastHeaderScanner, HeaderScanner, ScannedFileHeader, ScannedImport,
    eval_build_expr, parse_build_expr,
};
