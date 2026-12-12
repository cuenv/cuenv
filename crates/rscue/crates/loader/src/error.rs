//! Structured error types and diagnostic conversions for `rscue-loader`.

use std::path::PathBuf;

use rscue_core::{Diagnostic, Span, VfsError};
use thiserror::Error;

/// Errors produced while discovering modules, scanning headers, resolving
/// dependencies, fetching OCI modules, or loading CUE packages.
#[derive(Clone, Debug, Error)]
pub enum LoaderError {
    #[error(transparent)]
    Vfs(#[from] VfsError),

    #[error("invalid module file '{}': {message}", path.display())]
    InvalidModuleFile {
        path: PathBuf,
        message: String,
        span: Option<Span>,
    },

    #[error("invalid import path '{path}': {reason}")]
    InvalidImportPath { path: String, reason: String },

    #[error("invalid build attribute in '{}': {message}", path.display())]
    InvalidBuildAttr {
        path: PathBuf,
        message: String,
        span: Option<Span>,
    },

    #[error("syntax error in '{}': {message}", path.display())]
    SyntaxError {
        path: PathBuf,
        message: String,
        span: Option<Span>,
    },

    #[error(
        "found multiple packages ({}) in directory '{}' ({})",
        packages.join(", "),
        dir.display(),
        files.join(", ")
    )]
    MultiplePackages {
        dir: PathBuf,
        packages: Vec<String>,
        files: Vec<String>,
    },

    #[error("no CUE files found for '{target}' in '{}' ({ignored_count} ignored)", dir.display())]
    NoCueFiles {
        target: String,
        dir: PathBuf,
        ignored_count: usize,
    },

    #[error("cannot find package '{target}': {reason}")]
    PackageNotFound { target: String, reason: String },

    #[error("import failed: {0}")]
    ImportFailed(String),

    #[error(transparent)]
    ImportRegistry(Box<crate::modload::TidyError>),

    #[error("cannot expand module graph: {0}")]
    ModuleGraph(String),

    #[error("cannot find module '{module}@{version}': {reason}")]
    ModuleNotFound {
        module: String,
        version: String,
        reason: String,
    },

    #[error("import cycle detected: {}", stack.join(" -> "))]
    ImportCycle { stack: Vec<String> },

    #[error("ambiguous import '{import_path}': multiple candidates ({})", candidates.join(", "))]
    AmbiguousImport {
        import_path: String,
        candidates: Vec<String>,
    },

    #[error("invalid path '{path}': {reason}")]
    InvalidPath { path: PathBuf, reason: String },

    #[error("OCI registry error for '{host}': {message}")]
    RegistryError {
        host: String,
        status: Option<u16>,
        message: String,
    },

    #[error("module cache error at '{}': {message}", path.display())]
    CacheError { path: PathBuf, message: String },

    #[error("module archive error: {message}")]
    ZipError { message: String },

    #[error("registry authentication error: {message}")]
    AuthError { message: String },

    /// A diagnostic with source location and presentation already included.
    #[error("{0}")]
    PlainDiagnostic(String),
}

impl LoaderError {
    /// Converts this loader error into a structured [`Diagnostic`].
    pub fn to_diagnostic(&self) -> Diagnostic {
        let span = match self {
            Self::InvalidModuleFile { span, .. }
            | Self::InvalidBuildAttr { span, .. }
            | Self::SyntaxError { span, .. } => span.unwrap_or_else(Span::dummy),
            _ => Span::dummy(),
        };
        let code = match self {
            Self::Vfs(_) => "L001",
            Self::InvalidModuleFile { .. } => "L002",
            Self::InvalidImportPath { .. } => "L003",
            Self::InvalidBuildAttr { .. } => "L004",
            Self::SyntaxError { .. } => "L005",
            Self::MultiplePackages { .. } => "L006",
            Self::NoCueFiles { .. } => "L007",
            Self::PackageNotFound { .. } => "L008",
            Self::ImportFailed(_) | Self::ModuleGraph(_) => "L002",
            Self::ModuleNotFound { .. } => "L009",
            Self::ImportCycle { .. } => "L010",
            Self::AmbiguousImport { .. } => "L011",
            Self::InvalidPath { .. } => "L012",
            Self::RegistryError { .. } | Self::ImportRegistry(_) => "L013",
            Self::CacheError { .. } => "L014",
            Self::ZipError { .. } => "L015",
            Self::AuthError { .. } => "L016",
            Self::PlainDiagnostic(_) => return Diagnostic::error(span, self.to_string()),
        };
        Diagnostic::error(span, self.to_string()).with_code(code)
    }
}
