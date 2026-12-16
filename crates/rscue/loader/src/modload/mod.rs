//! Module dependency maintenance, ported from Go CUE's internal/mod/modload.

mod imports;
mod mvs;
mod pkgload;
mod replace;
mod requirements;
mod tidy;
mod update;

pub use crate::mod_registry::{CacheRegistry, Registry, module_versions};
pub use crate::modload_error::{TidyError, format_path_error, format_vfs_path_error};
pub use pkgload::latest_version;
pub(crate) use pkgload::{
    FetchMode, PackageLookup, ambiguous_import, missing_package_files, resolve_absolute_package,
};
pub use requirements::{dep_versions, module_for_import_path};
pub use tidy::{CheckTidyArgs, TidyArgs, TidyOptions, TidyResult, check_tidy, tidy};
pub(crate) use update::resolve_module_version;
pub use update::{UpdateVersionsArgs, update_versions};

use crate::modload_error::read_error;
