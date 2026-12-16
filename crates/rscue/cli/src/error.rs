//! CLI error types for `rscue-cli`.

use std::io;
use std::path::{Path, PathBuf};

use rscue_core::{VfsError, VfsErrorKind, rawarg};
use rscue_evaluator::EvalError;
use rscue_export::ExportError;
use rscue_loader::import_path::relative_path;
use rscue_loader::{LoaderError, ModFileError};
use thiserror::Error;

/// Top-level error returned by CLI parsing, loading, evaluation, exporting, or I/O.
#[derive(Debug, Error)]
pub enum CliError {
    #[error(transparent)]
    /// The eval variant.
    Eval(#[from] EvalError),

    #[error(transparent)]
    /// The loader variant.
    Loader(#[from] LoaderError),

    #[error(transparent)]
    /// The export variant.
    Export(#[from] ExportError),

    #[error("I/O error: {0}")]
    /// The io variant.
    Io(#[from] std::io::Error),

    #[error("failed to parse data file '{}': {message}", rawarg::decode(.path.as_os_str()))]
    /// The data parse variant.
    DataParse {
        /// The path.
        path: PathBuf,
        /// The message.
        message: String,
    },

    #[error("{0}")]
    /// The usage variant.
    Usage(String),

    /// A failure printed as the bare message, as Go `cue` prints it.
    #[error("{0}")]
    Plain(String),

    /// Diagnostics were already rendered to `stderr`; exit non-zero without duplicating output.
    #[error("command failed with {count} error(s)")]
    Reported {
        /// The count.
        count: usize,
    },
}

impl From<ModFileError> for CliError {
    fn from(error: ModFileError) -> Self {
        Self::Plain(error.to_string())
    }
}

/// A loader error's own message, without the category prefix `LoaderError` displays, so the
/// wording matches Go `cue`.
#[must_use]
pub fn plain_message(err: LoaderError) -> String {
    match err {
        LoaderError::AuthError { message } | LoaderError::RegistryError { message, .. } => message,
        other => other.to_string(),
    }
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
pub(crate) fn path_error(operation: &str, path: &Path, error: io::Error) -> CliError {
    CliError::Plain(rscue_loader::modload::format_path_error(
        operation,
        &rawarg::decode(path.as_os_str()),
        &error,
    ))
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
pub(crate) fn vfs_path_error(operation: &str, path: &Path, error: VfsError) -> CliError {
    CliError::Plain(rscue_loader::modload::format_vfs_path_error(
        operation,
        &rawarg::decode(path.as_os_str()),
        &error,
    ))
}

pub(crate) fn read_path_error(path: &Path, error: VfsError) -> CliError {
    let operation = if error.kind == VfsErrorKind::IsADirectory {
        "read"
    } else {
        "open"
    };
    vfs_path_error(operation, path, error)
}

/// Makes module-file source positions relative to the working directory, as Go does.
pub(crate) fn relative_module_locations(message: &str, cwd: &Path) -> String {
    let mut output = String::with_capacity(message.len());
    for line in message.split_inclusive('\n') {
        let location = line.strip_prefix("    ").and_then(|line| {
            let (before_column, column) = line.rsplit_once(':')?;
            let (file, row) = before_column.rsplit_once(':')?;
            let path = rawarg::path(file);
            let path = path.as_ref();
            if !path.is_absolute()
                || !matches!(
                    path.file_name()?.to_str()?,
                    "module.cue" | "local-module.cue"
                )
            {
                return None;
            }
            let mut relative = relative_path(cwd, path)?;
            if path.starts_with(cwd) {
                relative = Path::new(".").join(relative);
            }
            Some(format!(
                "    {}:{row}:{column}",
                rawarg::decode(relative.as_os_str())
            ))
        });
        output.push_str(location.as_deref().unwrap_or(line));
    }
    output
}
