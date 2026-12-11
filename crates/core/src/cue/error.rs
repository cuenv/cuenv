//! Error types for CUE evaluation
//!
//! This module provides standalone error types for the CUE evaluation engine,
//! allowing it to be used independently of the cuenv ecosystem.

use std::path::Path;
use thiserror::Error;

/// Value-free reasons a frozen CUE operation could not complete its worker wait.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum FrozenWorkerFailure {
    /// The caller's deadline elapsed; the underlying operation may still run.
    #[error("timed out")]
    TimedOut,
    /// All process-wide frozen evaluation slots are still occupied.
    #[error("cannot start because the worker limit is reached")]
    Capacity,
    /// The operating system could not start a worker.
    #[error("could not start its worker")]
    SpawnFailed,
    /// The worker exited without returning its result.
    #[error("worker stopped unexpectedly")]
    Stopped,
    /// The configured duration cannot be represented as a monotonic deadline.
    #[error("has an unsupported timeout")]
    InvalidDeadline,
    /// Provenance analysis could not finish, which says nothing about the values.
    #[error("could not analyse what the configuration depends on")]
    Analysis,
    /// The bridge itself failed, which says nothing about the configuration.
    #[error("failed inside the CUE bridge")]
    Bridge,
}

/// What kind of error a [`Diagnostic`] reports. Only kinds whose message holds
/// no configuration value have one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DiagnosticKind {
    /// A package that could not be resolved.
    Import,
    /// A file that could not be parsed.
    Syntax,
}

/// One error of a failed instance, reduced to a kind and a position (and the
/// import path an import failure names), without the CUE message.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Diagnostic {
    /// What went wrong.
    pub kind: DiagnosticKind,
    /// File, relative to the module root.
    pub file: String,
    /// Line, from 1.
    pub line: usize,
    /// Column, from 1.
    pub column: usize,
    /// The import path of an unresolved import.
    #[serde(default)]
    pub import_path: Option<String>,
}

/// An instance that could not be evaluated.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct FailedInstance {
    /// The instance key: its directory relative to the module root and its
    /// package, as `directory:package`.
    pub instance: String,
    /// Diagnostics of its errors that are safe to show.
    #[serde(default)]
    pub diagnostics: Vec<Diagnostic>,
}

/// Errors that can occur during CUE evaluation
#[derive(Error, Debug)]
#[non_exhaustive]
pub enum CueEngineError {
    /// Worker availability or waiting failed, independently of CUE validity.
    #[error("Frozen CUE evaluation {reason}")]
    FrozenWorker {
        /// A fixed reason containing no source, fill or bridge diagnostic data.
        reason: FrozenWorkerFailure,
    },

    /// Configuration error (invalid paths, settings, etc.)
    #[error("Configuration error: {message}")]
    Configuration {
        /// Error message describing the configuration problem
        message: String,
    },

    /// FFI operation failed
    #[error("FFI operation failed in {function}: {message}")]
    Ffi {
        /// Name of the FFI function that failed
        function: &'static str,
        /// Error message from the FFI layer
        message: String,
    },

    /// CUE parsing or evaluation failed
    #[error("CUE evaluation failed at {}: {message}", path.display())]
    CueParse {
        /// Path to the CUE file that failed to parse
        path: Box<Path>,
        /// Error message from the CUE parser
        message: String,
        /// The instances that failed, with the diagnostics of their errors
        /// that are safe to show without `message`. Empty for an error the
        /// bridge did not break down.
        failures: Vec<FailedInstance>,
    },
}

impl CueEngineError {
    /// Create a configuration error
    #[must_use]
    pub fn configuration(message: impl Into<String>) -> Self {
        Self::Configuration {
            message: message.into(),
        }
    }

    /// Create an FFI error
    #[must_use]
    pub fn ffi(function: &'static str, message: impl Into<String>) -> Self {
        Self::Ffi {
            function,
            message: message.into(),
        }
    }

    /// Create a CUE parse error
    #[must_use]
    pub fn cue_parse(path: &Path, message: impl Into<String>) -> Self {
        Self::cue_parse_failed(path, message, Vec::new())
    }

    /// Create a CUE parse error that names the failed instances.
    #[must_use]
    pub fn cue_parse_failed(
        path: &Path,
        message: impl Into<String>,
        failures: Vec<FailedInstance>,
    ) -> Self {
        Self::CueParse {
            path: path.into(),
            message: message.into(),
            failures,
        }
    }
}

/// Result type for CUE evaluation operations
pub type Result<T> = std::result::Result<T, CueEngineError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_configuration_error() {
        let err = CueEngineError::configuration("invalid setting");
        assert!(err.to_string().contains("Configuration error"));
        assert!(err.to_string().contains("invalid setting"));
    }

    #[test]
    fn test_ffi_error() {
        let err = CueEngineError::ffi("cue_eval_package", "null pointer");
        assert!(err.to_string().contains("FFI operation failed"));
        assert!(err.to_string().contains("cue_eval_package"));
        assert!(err.to_string().contains("null pointer"));
    }

    #[test]
    fn test_cue_parse_error() {
        let path = Path::new("/some/path");
        let err = CueEngineError::cue_parse(path, "syntax error");
        assert!(err.to_string().contains("CUE evaluation failed"));
        assert!(err.to_string().contains("/some/path"));
        assert!(err.to_string().contains("syntax error"));
    }

    #[test]
    fn test_error_is_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<CueEngineError>();
    }
}
