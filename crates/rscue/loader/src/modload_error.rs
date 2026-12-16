use std::fmt::Display;
use std::path::PathBuf;

use rscue_core::{VfsError, VfsErrorKind};

use crate::error::LoaderError;
use crate::modfile::ModFileError;
use crate::module::{self, Version, go_quote};
use crate::replacement::ReplacementError;

/// Errors reported while resolving or checking a module's dependencies.
#[derive(Clone, Debug, thiserror::Error)]
pub enum TidyError {
    /// Go's ErrModuleNotTidy, with an optional reason.
    #[error("module is not tidy{}", if .0.is_empty() { String::new() } else { format!(": {}", .0) })]
    NotTidy(String),
    /// The query matched no versions, or its module path could not be queried.
    #[error("no versions found{0}")]
    NoVersionsFound(String),
    /// A registry error that already identifies its module version.
    #[error("{0}")]
    RegistryModule(String),
    #[error(transparent)]
    /// The mod file variant.
    ModFile(#[from] ModFileError),
    #[error(transparent)]
    /// The module variant.
    Module(#[from] module::Error),
    #[error(transparent)]
    /// The loader variant.
    Loader(#[from] LoaderError),
    #[error(transparent)]
    /// The replacement variant.
    Replacement(#[from] ReplacementError),
    #[error("{}", .0.message)]
    /// The io variant.
    Io(#[from] VfsError),
    #[error("{}", format_vfs_path_error(.operation, .path, .source))]
    /// The path variant.
    Path {
        /// The operation.
        operation: &'static str,
        /// The path.
        path: String,
        /// The source.
        source: VfsError,
    },
    #[error("{prefix}{source}")]
    /// The context variant.
    Context {
        /// The prefix.
        prefix: String,
        /// The source.
        source: Box<Self>,
        /// The preserve language error.
        preserve_language_error: bool,
    },
    #[error("cannot resolve published module.cue: {0}{LOCAL_ONLY_HINT}")]
    /// The published variant.
    Published(Box<Self>),
    #[error("replacement directory {}: {}", go_quote(&.directory.to_string_lossy(), '"'), concise(.source))]
    /// The replacement directory variant.
    ReplacementDirectory {
        /// The directory.
        directory: PathBuf,
        /// The source.
        source: Box<Self>,
    },
    #[error("module {module}: {}", concise(.source))]
    /// The registry file variant.
    RegistryFile {
        /// The module.
        module: Version,
        /// The source.
        source: Box<ModFileError>,
    },
    #[error("module {module}: invalid module file syntax: {source}")]
    /// The registry encoding variant.
    RegistryEncoding {
        /// The module.
        module: Version,
        /// The source.
        source: std::str::Utf8Error,
    },
    #[error("{}", registry_failure(.module, .source))]
    /// The registry failure variant.
    RegistryFailure {
        /// The module.
        module: String,
        /// The source.
        source: LoaderError,
    },
    #[error("bad value for registry: {}", registry_message(.0))]
    /// The registry config variant.
    RegistryConfig(#[source] LoaderError),
    /// Another error with the diagnostic text to present to the caller.
    #[error("{0}")]
    Other(String),
}

impl From<String> for TidyError {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}

impl From<module::InvalidPathError> for TidyError {
    fn from(error: module::InvalidPathError) -> Self {
        Self::Module(error.into())
    }
}

impl TidyError {
    /// Whether the module command should suggest fixing a missing language version.
    #[must_use]
    pub fn is_no_language_version(&self) -> bool {
        match self {
            Self::ModFile(ModFileError::NoLanguageVersion(_)) => true,
            Self::RegistryFile { source, .. } => {
                matches!(source.as_ref(), ModFileError::NoLanguageVersion(_))
            }
            Self::Context {
                source,
                preserve_language_error: true,
                ..
            } => source.is_no_language_version(),
            _ => false,
        }
    }

    pub(crate) fn has_registry_context(&self) -> bool {
        match self {
            Self::RegistryModule(_) | Self::RegistryEncoding { .. } | Self::RegistryFile { .. } => {
                true
            }
            Self::RegistryFailure { source, .. } => match source {
                LoaderError::ModuleNotFound { .. }
                | LoaderError::RegistryError {
                    status: Some(403), ..
                } => true,
                LoaderError::RegistryError { host, .. } => !host.is_empty(),
                _ => false,
            },
            _ => false,
        }
    }

    pub(crate) fn is_module_not_found(&self) -> bool {
        match self {
            Self::RegistryFailure { source, .. } | Self::Loader(source) => matches!(
                source,
                LoaderError::ModuleNotFound { .. }
                    | LoaderError::RegistryError {
                        status: Some(403 | 404),
                        ..
                    }
            ),
            _ => false,
        }
    }

    pub(crate) fn module_context(self, prefix: String) -> Self {
        Self::Context {
            prefix,
            source: Box::new(self),
            preserve_language_error: true,
        }
    }

    pub(crate) fn with_context(self, prefix: impl Into<String>) -> Self {
        Self::Context {
            prefix: prefix.into(),
            source: Box::new(self),
            preserve_language_error: false,
        }
    }
}

pub const LOCAL_ONLY_HINT: &str =
    "\n\t(if a replaced module is not available in a registry, use 'cue mod tidy --local-only')";

/// Go uses the short CUE error when an enclosing module error supplies its own context.
pub fn concise(error: &impl Display) -> String {
    let message = error.to_string();
    let Some((first, details)) = message.split_once('\n') else {
        return message;
    };
    let more = details
        .lines()
        .filter(|line| !line.starts_with(' '))
        .count();
    let first = if first.ends_with("errors in empty disjunction:") {
        first
    } else {
        first.trim_end_matches(':')
    };
    if more == 0 {
        if let Some((field, reason)) =
            first.split_once(": internal error: cannot decode into modFile struct: ")
        {
            return format!("internal error: cannot decode into modFile struct: {field}: {reason}");
        }
        first.to_owned()
    } else {
        format!("{first} (and {more} more errors)")
    }
}

fn registry_failure(module: &str, error: &LoaderError) -> String {
    match error {
        LoaderError::ModuleNotFound { .. }
        | LoaderError::RegistryError {
            status: Some(403), ..
        } => {
            format!("module {module} not found")
        }
        LoaderError::RegistryError { host, message, .. } if !host.is_empty() => {
            format!(
                "module {module} in registry {}: {message}",
                go_quote(host, '"')
            )
        }
        error => registry_message(error),
    }
}

pub fn registry_message(error: &LoaderError) -> String {
    match error {
        LoaderError::RegistryError { message, .. } | LoaderError::AuthError { message } => {
            message.clone()
        }
        error => error.to_string(),
    }
}

pub fn read_error(path: &str, error: VfsError) -> TidyError {
    let operation = if error.kind == VfsErrorKind::IsADirectory {
        "read"
    } else {
        "open"
    };
    TidyError::Path {
        operation,
        path: path.to_owned(),
        source: error,
    }
}

/// Formats a virtual filesystem error like Go's module commands.
#[must_use]
pub fn format_vfs_path_error(operation: &str, path: &str, error: &VfsError) -> String {
    format_path_message(operation, path, &error.message)
}

/// Formats an operating system error like Go's module commands.
#[must_use]
pub fn format_path_error(operation: &str, path: &str, error: &std::io::Error) -> String {
    format_path_message(operation, path, &error.to_string())
}

fn format_path_message(operation: &str, path: &str, message: &str) -> String {
    let mut reason = message
        .split_once(" (os error ")
        .map_or(message, |(reason, _)| reason)
        .to_owned();
    if let Some(first) = reason.get_mut(..1) {
        first.make_ascii_lowercase();
    }
    format!("{operation} {path}: {reason}")
}
