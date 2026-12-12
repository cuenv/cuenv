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

    /// Go uses the short CUE error when an enclosing module error supplies its own context.
    fn concise(&self) -> String {
        let message = self.to_string();
        let Some((first, details)) = message.split_once('\n') else {
            return message;
        };
        let more = details.lines().filter(|line| !line.starts_with(' ')).count();
        let first = if first.ends_with("errors in empty disjunction:") {
            first
        } else {
            first.trim_end_matches(':')
        };
        if more == 0 {
            if let Some((field, reason)) = first.split_once(": internal error: cannot decode into modFile struct: ") {
                return format!("internal error: cannot decode into modFile struct: {field}: {reason}");
            }
            first.to_owned()
        } else {
            format!("{first} (and {more} more errors)")
        }
    }
}

fn read_error(path: &str, error: &std::io::Error) -> String {
    use std::io::ErrorKind;
    let operation = if error.kind() == ErrorKind::IsADirectory {
        "read"
    } else {
        "open"
    };
    format_path_error(operation, path, error)
}

/// Formats an operating system error in the form used by the Go module commands.
pub fn format_path_error(operation: &str, path: &str, error: &std::io::Error) -> String {
    let message = error.to_string();
    let mut reason = message
        .split_once(" (os error ")
        .map_or(message.as_str(), |(reason, _)| reason)
        .to_owned();
    if let Some(first) = reason.get_mut(..1) {
        first.make_ascii_lowercase();
    }
    format!("{operation} {path}: {reason}")
}
