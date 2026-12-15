//! Structured error types and diagnostic conversions for `rscue-loader`.

use std::fmt::Write;
use std::path::{Path, PathBuf};

use rscue_core::{Diagnostic, Span, VfsError, rawarg};
use thiserror::Error;

/// Errors produced while discovering modules, scanning headers, resolving
/// dependencies, fetching OCI modules, or loading CUE packages.
#[derive(Clone, Debug, Error)]
pub enum LoaderError {
    #[error(transparent)]
    Vfs(#[from] VfsError),

    #[error("invalid module file '{}': {message}", rawarg::decode(.path.as_os_str()))]
    InvalidModuleFile {
        path: PathBuf,
        message: String,
        span: Option<Span>,
    },

    #[error("invalid import path '{path}': {reason}")]
    InvalidImportPath { path: String, reason: String },

    #[error("invalid build attribute in '{}': {message}", rawarg::decode(.path.as_os_str()))]
    InvalidBuildAttr {
        path: PathBuf,
        message: String,
        span: Option<Span>,
    },

    #[error("syntax error in '{}': {message}", rawarg::decode(.path.as_os_str()))]
    SyntaxError {
        path: PathBuf,
        message: String,
        span: Option<Span>,
    },

    #[error(
        "found multiple packages ({}) in directory '{}' ({})",
        packages.join(", "),
        rawarg::decode(.dir.as_os_str()),
        files.join(", ")
    )]
    MultiplePackages {
        dir: PathBuf,
        packages: Vec<String>,
        files: Vec<String>,
    },

    #[error("no CUE files found for '{target}' in '{}' ({ignored_count} ignored)", rawarg::decode(.dir.as_os_str()))]
    NoCueFiles {
        target: String,
        dir: PathBuf,
        ignored_count: usize,
    },

    #[error("cannot find package '{target}': {reason}")]
    PackageNotFound { target: String, reason: String },

    #[error("cannot find package {}: {reason}", crate::module::go_quote(.target.as_str(), '"'))]
    ModulePackageNotFound { target: String, reason: String },

    #[error("import failed: {0}")]
    ImportFailed(String),

    #[error("{}", format_import_diagnostic(.packages, .positions, .working_dir, .reasons))]
    ImportDiagnostic {
        packages: Vec<String>,
        positions: Vec<(PathBuf, u32, u32)>,
        working_dir: PathBuf,
        reasons: Vec<String>,
    },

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

    #[error("ambiguous import: found package {import_path} in multiple locations:\n\t{}", candidates.join("\n\t"))]
    AmbiguousImport {
        import_path: String,
        candidates: Vec<String>,
    },

    #[error("invalid path '{}': {reason}", rawarg::decode(.path.as_os_str()))]
    InvalidPath { path: PathBuf, reason: String },

    #[error("OCI registry error for '{host}': {message}")]
    RegistryError {
        host: String,
        status: Option<u16>,
        message: String,
    },

    #[error("bad value for registry: {0}")]
    RegistryConfig(String),

    #[error("cannot read registry configuration '{}': {}", rawarg::decode(.0.path.as_os_str()), .0.message)]
    RegistryConfigFile(#[source] VfsError),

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
    /// Creates a registry error without HTTP or host context.
    pub(crate) fn registry_error(message: impl Into<String>) -> Self {
        Self::RegistryError {
            host: String::new(),
            status: None,
            message: message.into(),
        }
    }

    /// Returns whether this error already includes its diagnostic presentation.
    #[must_use]
    pub fn is_plain(&self) -> bool {
        self.diagnostic_code().is_none()
    }

    /// Converts this loader error into a structured [`Diagnostic`].
    pub fn to_diagnostic(&self) -> Diagnostic {
        let span = match self {
            Self::InvalidModuleFile { span, .. }
            | Self::InvalidBuildAttr { span, .. }
            | Self::SyntaxError { span, .. } => span.unwrap_or_else(Span::dummy),
            _ => Span::dummy(),
        };
        let diagnostic = Diagnostic::error(span, self.to_string());
        match self.diagnostic_code() {
            Some(code) => diagnostic.with_code(code),
            None => diagnostic,
        }
    }

    fn diagnostic_code(&self) -> Option<&'static str> {
        Some(match self {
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
            Self::RegistryError { .. }
            | Self::RegistryConfig(_)
            | Self::RegistryConfigFile(_)
            | Self::ImportRegistry(_) => "L013",
            Self::CacheError { .. } => "L014",
            Self::ZipError { .. } => "L015",
            Self::AuthError { .. } => "L016",
            Self::PlainDiagnostic(_)
            | Self::ImportDiagnostic { .. }
            | Self::ModulePackageNotFound { .. } => return None,
        })
    }
}

fn format_import_diagnostic(
    packages: &[String],
    positions: &[(PathBuf, u32, u32)],
    working_dir: &Path,
    reasons: &[String],
) -> String {
    let path = packages
        .iter()
        .rev()
        .filter(|pkg| !pkg.is_empty())
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(".");
    let mut prefix = String::new();
    if !path.is_empty() {
        let _ = write!(prefix, "{path}: ");
    }
    for _ in packages {
        prefix.push_str("import failed: ");
    }
    let mut locations = String::new();
    if let Some((primary, rest)) = positions.split_last() {
        locations.push(':');
        let mut rest = rest
            .iter()
            .filter(|pos| *pos != primary)
            .collect::<Vec<_>>();
        rest.sort_unstable();
        rest.dedup();
        for (file, line, col) in std::iter::once(primary).chain(rest) {
            let path = diagnostic_filename(working_dir, file);
            let _ = write!(locations, "\n    {path}:{line}:{col}");
        }
    }
    let mut message = String::new();
    for (index, reason) in reasons.iter().enumerate() {
        if index != 0 {
            message.push('\n');
        }
        let _ = write!(message, "{prefix}{reason}{locations}");
    }
    message
}

pub(crate) fn diagnostic_filename(working_dir: &Path, file: &Path) -> String {
    working_dir
        .ancestors()
        .enumerate()
        .find_map(|(depth, base)| {
            file.strip_prefix(base).ok().map(|relative| {
                let prefix = if depth == 0 {
                    "./".into()
                } else {
                    "../".repeat(depth)
                };
                format!("{prefix}{}", rawarg::decode(relative.as_os_str()))
            })
        })
        .unwrap_or_else(|| rawarg::decode(file.as_os_str()).into_owned())
}
