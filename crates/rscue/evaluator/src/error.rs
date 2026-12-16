//! Error and bottom (`_|_`) diagnostic types for `rscue-evaluator`.

use rscue_core::{BottomData, BottomKind, Diagnostic, Span};
use rscue_loader::LoaderError;
use thiserror::Error;

/// Top-level error returned by [`crate::CueEvaluator`] and [`crate::EvalSession`].
#[derive(Debug, Error)]
pub enum EvalError {
    #[error("loader error: {0}")]
    /// The loader variant.
    Loader(#[from] LoaderError),

    #[error("parse error: {0}")]
    /// The parse variant.
    Parse(String),

    #[error("HIR compilation error: {0}")]
    /// The compile variant.
    Compile(String),

    #[error("evaluation error: {0}")]
    /// The eval variant.
    Eval(String),

    #[error("expression path '{path}' error: {message}")]
    /// The expr path variant.
    ExprPath {
        /// The path.
        path: String,
        /// The message.
        message: String,
    },

    #[error("missing package '{0}'")]
    /// The missing package variant.
    MissingPackage(String),

    #[error("invalid tag '{raw}': {reason}")]
    /// The invalid tag variant.
    InvalidTag {
        /// The raw.
        raw: String,
        /// The reason.
        reason: String,
    },

    #[error("embed error: {0}")]
    /// The embed variant.
    Embed(String),

    #[error("evaluation cancelled")]
    /// The evaluation was cancelled through [`rscue_core::CancelToken`].
    Cancelled,
}

impl EvalError {
    /// Converts this error into a [`rscue_core::Diagnostic`].
    #[must_use]
    pub fn to_diagnostic(&self) -> Diagnostic {
        match self {
            Self::Loader(e) => e.to_diagnostic(),
            _ => Diagnostic::error(Span::dummy(), self.to_string()),
        }
    }
}

/// Internal bottom (`_|_`) representation tracking optional-miss semantics for
/// `expr?` (`PostfixOptional`) and `try` comprehension clauses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BottomPayload {
    /// The kind.
    pub kind: BottomKind,
    /// The message.
    pub message: String,
    /// The span.
    pub span: Span,
    /// The code.
    pub code: Option<&'static str>,
    /// `true` when produced by accessing an unset optional field or `expr?`,
    /// allowing `try` / `try x = expr` to catch and trigger `else`/`otherwise`/`fallback`.
    pub optional_miss: bool,
    /// Originated in error(message), distinct from an explicit bottom literal.
    pub is_custom: bool,
}

/// The `IsMiss` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IsMiss {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

impl BottomPayload {
    /// Creates a new [`BottomPayload`].
    #[inline]
    pub fn new(kind: BottomKind, message: impl Into<String>, span: Span) -> Self {
        Self {
            kind,
            message: message.into(),
            span,
            code: None,
            optional_miss: false,
            is_custom: false,
        }
    }

    pub(crate) fn custom(message: String, span: Span) -> Self {
        Self {
            is_custom: true,
            ..Self::new(BottomKind::UserError, message, span)
        }
    }

    /// Creates an incomplete/optional-miss [`BottomPayload`].
    #[inline]
    pub fn optional_miss(message: impl Into<String>, span: Span) -> Self {
        Self {
            kind: BottomKind::Incomplete,
            message: message.into(),
            span,
            code: None,
            optional_miss: true,
            is_custom: false,
        }
    }

    /// Attaches a diagnostic error code.
    #[inline]
    #[must_use]
    pub fn with_code(mut self, code: &'static str) -> Self {
        self.code = Some(code);
        self
    }

    /// Marks whether this bottom is catchable as a missing optional by `try`.
    #[inline]
    #[must_use]
    pub fn with_optional_miss(mut self, is_miss: IsMiss) -> Self {
        let is_miss = matches!(is_miss, IsMiss::Yes);
        self.optional_miss = is_miss;
        self
    }

    /// Returns `true` if this is a hard non-incomplete bottom (`Conflict`, `Cycle`,
    /// `StructuralCycle`, `NotAllowedField`, `UserError`, `EvalError`).
    #[inline]
    #[must_use]
    pub fn is_hard_error(&self) -> bool {
        !self.kind.is_incomplete()
    }

    /// Converts into [`rscue_core::BottomData`].
    #[must_use]
    pub fn to_bottom_data(&self) -> BottomData {
        let mut data = BottomData::new(self.kind, self.message.clone()).with_span(self.span);
        if let Some(code) = self.code {
            data = data.with_code(code);
        }
        data
    }

    /// Converts into a [`Diagnostic`].
    #[must_use]
    pub fn to_diagnostic(&self) -> Diagnostic {
        let mut d = Diagnostic::error(self.span, self.message.clone());
        if let Some(code) = self.code {
            d = d.with_code(code);
        }
        d
    }
}
