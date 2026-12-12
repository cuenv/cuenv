//! Module dependency tidying, ported from Go CUE's internal/mod/modload.

mod imports;
mod mvs;
mod pkgload;
mod registry;
pub(crate) mod replace;
mod requirements;
mod tidy;

pub use registry::{CacheRegistry, Registry};
pub use tidy::{TidyOptions, TidyResult, check_tidy, tidy};

/// Errors reported while resolving or checking a module's dependencies.
#[derive(Clone, Debug, thiserror::Error)]
pub enum TidyError {
    /// Go's ErrModuleNotTidy, with an optional reason.
    #[error("module is not tidy{}", if .0.is_empty() { String::new() } else { format!(": {}", .0) })]
    NotTidy(String),
    /// Go's modfile.ErrNoLanguageVersion, retaining any enclosing context.
    #[error("{0}")]
    NoLanguageVersion(String),
    /// A registry error that already identifies its module version.
    #[error("{0}")]
    RegistryModule(String),
    /// Another error with the diagnostic text to present to the caller.
    #[error("{0}")]
    Other(String),
}

impl From<String> for TidyError {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}

impl TidyError {
    fn context(self, prefix: &str) -> Self {
        let message = format!("{prefix}{self}");
        match self {
            Self::NoLanguageVersion(_) => Self::NoLanguageVersion(message),
            _ => Self::Other(message),
        }
    }
}

fn read_error(path: &str, error: &std::io::Error) -> String {
    use std::io::ErrorKind;
    let reason = match error.kind() {
        ErrorKind::NotFound => "no such file or directory",
        ErrorKind::PermissionDenied => "permission denied",
        ErrorKind::IsADirectory => return format!("read {path}: is a directory"),
        ErrorKind::NotADirectory => "not a directory",
        _ => return format!("open {path}: {error}"),
    };
    format!("open {path}: {reason}")
}
