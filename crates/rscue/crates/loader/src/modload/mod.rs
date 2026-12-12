//! Module dependency tidying, ported from Go CUE's internal/mod/modload.

mod imports;
mod mvs;
mod pkgload;
mod replace;
mod requirements;
mod tidy;

pub use crate::mod_registry::{CacheRegistry, Registry};
pub use crate::modload_error::{TidyError, format_path_error, format_vfs_path_error};
pub use tidy::{TidyOptions, TidyResult, check_tidy, tidy};

use crate::modload_error::read_error;
