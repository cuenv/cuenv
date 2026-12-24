//! Structured errors and zero-allocation path tracking for CUE export.

use std::fmt;

use rscue_core::{BottomKind, Span, ValueKind};
use thiserror::Error;

use crate::options::ExportFormat;

/// Structured error returned when exporting an evaluated CUE value fails.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum ExportError {
    /// Encountered a CUE bottom (`_|_`) value during concrete export.
    #[error("{prefix}bottom error ({kind:?}): {message}", prefix = fmt_path_prefix(.path))]
    Bottom {
        /// The path.
        path: String,
        /// The kind.
        kind: BottomKind,
        /// The message.
        message: String,
        /// The span.
        span: Span,
    },

    /// Encountered an incomplete / non-concrete value when concrete data was required.
    #[error("{prefix}incomplete value: {detail}", prefix = fmt_path_prefix(.path))]
    Incomplete {
        /// The path.
        path: String,
        /// The kind.
        kind: ValueKind,
        /// The detail.
        detail: String,
    },

    /// Encountered an unfulfilled required field (`foo!`) during concrete data export.
    #[error("{prefix}field is required but not present", prefix = fmt_path_prefix(.path))]
    RequiredField {
        /// The path.
        path: String,
    },

    /// Encountered a disjunction with no unique default when concrete data was required.
    #[error("{prefix}incomplete value: disjunction has no unique default", prefix = fmt_path_prefix(.path))]
    AmbiguousDisjunction {
        /// The path.
        path: String,
    },

    /// Encountered a non-string value when exporting as `--out text`.
    #[error("{prefix}cannot export {actual:?} as text (expected concrete string)", prefix = fmt_path_prefix(.path))]
    InvalidTextType {
        /// The path.
        path: String,
        /// The actual.
        actual: ValueKind,
    },

    /// Value kind cannot be represented in the target output format.
    #[error("{prefix}unsupported value kind {kind:?} for {format} export", prefix = fmt_path_prefix(.path))]
    UnsupportedValue {
        /// The format.
        format: ExportFormat,
        /// The path.
        path: String,
        /// The kind.
        kind: ValueKind,
    },

    /// Unknown or invalid output format name.
    #[error("unknown export format: {0}")]
    InvalidFormat(String),

    /// Underlying I/O or formatting writer failure.
    #[error("export write failed: {0}")]
    Io(String),
}

impl ExportError {
    /// Returns `true` if this error represents an incomplete/non-concrete value
    /// (including required fields, ambiguous disjunctions, or incomplete bottoms)
    /// rather than a hard conflict or I/O failure.
    #[inline]
    #[must_use]
    pub fn is_incomplete(&self) -> bool {
        match self {
            Self::Incomplete { .. }
            | Self::RequiredField { .. }
            | Self::AmbiguousDisjunction { .. } => true,
            Self::Bottom { kind, .. } => kind.is_incomplete(),
            Self::InvalidTextType { .. }
            | Self::UnsupportedValue { .. }
            | Self::InvalidFormat(_)
            | Self::Io(_) => false,
        }
    }

    /// Returns the CUE field/element path where the error occurred, if any.
    #[inline]
    #[must_use]
    pub fn path(&self) -> Option<&str> {
        match self {
            Self::Bottom { path, .. }
            | Self::Incomplete { path, .. }
            | Self::RequiredField { path }
            | Self::AmbiguousDisjunction { path }
            | Self::InvalidTextType { path, .. }
            | Self::UnsupportedValue { path, .. } => Some(path.as_str()),
            Self::InvalidFormat(_) | Self::Io(_) => None,
        }
    }

    /// Returns the [`BottomKind`] if this error originated from a bottom value.
    #[inline]
    #[must_use]
    pub fn bottom_kind(&self) -> Option<BottomKind> {
        match self {
            Self::Bottom { kind, .. } => Some(*kind),
            _ => None,
        }
    }

    /// Returns the source [`Span`] if this error originated from a spanned bottom value.
    #[inline]
    #[must_use]
    pub fn span(&self) -> Option<Span> {
        match self {
            Self::Bottom { span, .. } if !span.is_dummy() => Some(*span),
            _ => None,
        }
    }
}

fn fmt_path_prefix(path: &str) -> String {
    if path.is_empty() {
        String::new()
    } else {
        format!("{path}: ")
    }
}

/// Stack-allocated path segment used to build error paths without heap allocations on the hot path.
#[derive(Copy, Clone)]
pub(crate) enum PathSegment<'a> {
    Field(&'a str),
    Index(usize),
}

/// Linked stack frame tracking the current traversal path with zero heap allocations unless an error occurs.
#[derive(Copy, Clone)]
pub(crate) struct PathNode<'a> {
    parent: Option<&'a Self>,
    segment: PathSegment<'a>,
}

impl<'a> PathNode<'a> {
    #[inline]
    pub(crate) const fn field(parent: Option<&'a Self>, name: &'a str) -> Self {
        Self {
            parent,
            segment: PathSegment::Field(name),
        }
    }

    /// The field label this node names, when it is a field.
    #[inline]
    pub(crate) const fn field_label(&self) -> Option<&'a str> {
        match self.segment {
            PathSegment::Field(name) => Some(name),
            PathSegment::Index(_) => None,
        }
    }

    #[inline]
    pub(crate) const fn index(parent: Option<&'a Self>, idx: usize) -> Self {
        Self {
            parent,
            segment: PathSegment::Index(idx),
        }
    }
}

/// Materializes a [`PathNode`] chain into a human-readable CUE path string (only called on error paths).
#[expect(
    clippy::branches_sharing_code,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
pub(crate) fn format_path(node: Option<&PathNode<'_>>) -> String {
    let Some(mut cur) = node else {
        return String::new();
    };
    let mut segments = Vec::new();
    loop {
        segments.push(cur.segment);
        match cur.parent {
            Some(p) => cur = p,
            None => break,
        }
    }
    segments.reverse();

    let mut out = String::new();
    for seg in segments {
        match seg {
            PathSegment::Field(name) => {
                if is_plain_path_ident(name) {
                    if !out.is_empty() {
                        out.push('.');
                    }
                    out.push_str(name);
                } else {
                    if !out.is_empty() {
                        out.push('.');
                    }
                    out.push('"');
                    for ch in name.chars() {
                        match ch {
                            '"' => out.push_str("\\\""),
                            '\\' => out.push_str("\\\\"),
                            '\n' => out.push_str("\\n"),
                            '\r' => out.push_str("\\r"),
                            '\t' => out.push_str("\\t"),
                            c if c.is_control() => {
                                let _ = fmt::Write::write_fmt(
                                    &mut out,
                                    format_args!("\\u{:04x}", c as u32),
                                );
                            }
                            c => out.push(c),
                        }
                    }
                    out.push('"');
                }
            }
            PathSegment::Index(idx) => {
                let _ = fmt::Write::write_fmt(&mut out, format_args!("[{idx}]"));
            }
        }
    }
    out
}

fn is_plain_path_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let valid_start = first.is_alphabetic() || first == '$' || first == '_' || first == '#';
    valid_start && chars.all(|c| c.is_alphanumeric() || c == '_' || c == '$')
}
