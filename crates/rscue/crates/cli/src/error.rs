//! CLI error types for `rscue-cli`.

use std::path::PathBuf;

use rscue_evaluator::EvalError;
use rscue_export::ExportError;
use rscue_loader::LoaderError;
use thiserror::Error;

/// Top-level error returned by CLI parsing, loading, evaluation, exporting, or I/O.
#[derive(Debug, Error)]
pub enum CliError {
    #[error(transparent)]
    Eval(#[from] EvalError),

    #[error(transparent)]
    Loader(#[from] LoaderError),

    #[error(transparent)]
    Export(#[from] ExportError),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("failed to parse data file '{}': {message}", path.display())]
    DataParse { path: PathBuf, message: String },

    #[error("{0}")]
    Usage(String),

    /// A failure printed as the bare message, as Go `cue` prints it.
    #[error("{0}")]
    Plain(String),

    /// Diagnostics were already rendered to `stderr`; exit non-zero without duplicating output.
    #[error("command failed with {count} error(s)")]
    Reported { count: usize },
}

/// A loader error's own message, without the category prefix `LoaderError` displays, so the
/// wording matches Go `cue`.
pub fn plain_message(err: LoaderError) -> String {
    match err {
        LoaderError::AuthError { message } | LoaderError::RegistryError { message, .. } => message,
        other => other.to_string(),
    }
}
