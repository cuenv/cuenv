//! Diagnostic types and sink traits for reporting errors, warnings, and notes.

use std::borrow::Cow;
use std::fmt;

use crate::span::{Span, Spanned};

/// Diagnostic severity level.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    /// The error variant.
    Error,
    /// The warning variant.
    Warning,
    /// The note variant.
    Note,
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Error => f.write_str("error"),
            Self::Warning => f.write_str("warning"),
            Self::Note => f.write_str("note"),
        }
    }
}

/// Additional labeled source location attached to a [`Diagnostic`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SecondarySpan {
    /// The span.
    pub span: Span,
    /// The message.
    pub message: Option<String>,
}

impl SecondarySpan {
    /// Creates a secondary span with an explanatory label.
    pub fn new(span: Span, message: impl Into<String>) -> Self {
        Self {
            span,
            message: Some(message.into()),
        }
    }

    /// Creates a secondary span without an explanatory label.
    #[must_use]
    pub fn bare(span: Span) -> Self {
        Self {
            span,
            message: None,
        }
    }
}

/// Structured compiler/evaluator diagnostic with primary and secondary spans.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    /// The severity.
    pub severity: Severity,
    /// The code.
    pub code: Option<Cow<'static, str>>,
    /// The span.
    pub span: Span,
    /// The message.
    pub message: String,
    /// The secondary.
    pub secondary: Vec<SecondarySpan>,
    /// The notes.
    pub notes: Vec<String>,
}

impl Diagnostic {
    /// Constructs a new [`Diagnostic`] with the given severity, primary span, and message.
    pub fn new(severity: Severity, span: Span, message: impl Into<String>) -> Self {
        Self {
            severity,
            code: None,
            span,
            message: message.into(),
            secondary: Vec::new(),
            notes: Vec::new(),
        }
    }

    /// Shorthand for an error diagnostic.
    pub fn error(span: Span, message: impl Into<String>) -> Self {
        Self::new(Severity::Error, span, message)
    }

    /// Shorthand for a warning diagnostic.
    pub fn warning(span: Span, message: impl Into<String>) -> Self {
        Self::new(Severity::Warning, span, message)
    }

    /// Shorthand for a note diagnostic.
    pub fn note(span: Span, message: impl Into<String>) -> Self {
        Self::new(Severity::Note, span, message)
    }

    /// Attaches a diagnostic code (e.g. `"E0001"`).
    #[must_use]
    pub fn with_code(mut self, code: impl Into<Cow<'static, str>>) -> Self {
        self.code = Some(code.into());
        self
    }

    /// Attaches a labeled secondary span.
    #[must_use]
    pub fn with_secondary(mut self, span: Span, message: impl Into<String>) -> Self {
        self.secondary.push(SecondarySpan::new(span, message));
        self
    }

    /// Attaches an unlabeled secondary span.
    #[must_use]
    pub fn with_secondary_span(mut self, span: Span) -> Self {
        self.secondary.push(SecondarySpan::bare(span));
        self
    }

    /// Attaches a trailing note.
    #[must_use]
    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }

    /// Returns the primary span if it is not a dummy span.
    #[inline]
    #[must_use]
    pub fn primary_span(&self) -> Option<Span> {
        (!self.span.is_dummy()).then_some(self.span)
    }
}

impl Spanned for Diagnostic {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Sink accepting diagnostics emitted during lexing, parsing, loading, or evaluation.
///
/// Object-safe for `&mut dyn DiagnosticSink` at cold boundaries while supporting
/// static dispatch `<D: DiagnosticSink>` on hot paths.
pub trait DiagnosticSink {
    /// Emits a structured diagnostic into the sink.
    fn emit(&mut self, diag: Diagnostic);
    /// Returns `true` if at least one error diagnostic has been emitted.
    fn has_errors(&self) -> bool;
    /// Returns the number of error diagnostics recorded.
    fn error_count(&self) -> usize;
    /// Returns the number of warning diagnostics recorded.
    fn warning_count(&self) -> usize;

    /// Convenience helper to emit an error diagnostic.
    #[inline]
    fn error(&mut self, span: Span, message: impl Into<String>)
    where
        Self: Sized,
    {
        self.emit(Diagnostic::error(span, message));
    }

    /// Convenience helper to emit a warning diagnostic.
    #[inline]
    fn warning(&mut self, span: Span, message: impl Into<String>)
    where
        Self: Sized,
    {
        self.emit(Diagnostic::warning(span, message));
    }

    /// Convenience helper to emit a note diagnostic.
    #[inline]
    fn note(&mut self, span: Span, message: impl Into<String>)
    where
        Self: Sized,
    {
        self.emit(Diagnostic::note(span, message));
    }
}

impl<S: DiagnosticSink + ?Sized> DiagnosticSink for &mut S {
    #[inline]
    fn emit(&mut self, diag: Diagnostic) {
        (**self).emit(diag);
    }

    #[inline]
    fn has_errors(&self) -> bool {
        (**self).has_errors()
    }

    #[inline]
    fn error_count(&self) -> usize {
        (**self).error_count()
    }

    #[inline]
    fn warning_count(&self) -> usize {
        (**self).warning_count()
    }
}

/// Default [`DiagnosticSink`] storing all diagnostics in a `Vec`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VecDiagnosticSink {
    diagnostics: Vec<Diagnostic>,
    error_count: usize,
    warning_count: usize,
}

impl VecDiagnosticSink {
    /// Creates an empty [`VecDiagnosticSink`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns all recorded diagnostics in emission order.
    #[inline]
    #[must_use]
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }

    /// Consumes the sink and returns the collected diagnostics.
    #[inline]
    #[must_use]
    pub fn into_diagnostics(self) -> Vec<Diagnostic> {
        self.diagnostics
    }

    /// Drains all collected diagnostics and resets error/warning counts.
    pub fn take(&mut self) -> Vec<Diagnostic> {
        self.error_count = 0;
        self.warning_count = 0;
        std::mem::take(&mut self.diagnostics)
    }

    /// Clears all recorded diagnostics and counts.
    pub fn clear(&mut self) {
        self.diagnostics.clear();
        self.error_count = 0;
        self.warning_count = 0;
    }

    /// Appends multiple diagnostics from an iterator.
    pub fn extend(&mut self, iter: impl IntoIterator<Item = Diagnostic>) {
        for diag in iter {
            self.emit(diag);
        }
    }
}

impl DiagnosticSink for VecDiagnosticSink {
    #[inline]
    fn emit(&mut self, diag: Diagnostic) {
        match diag.severity {
            Severity::Error => self.error_count += 1,
            Severity::Warning => self.warning_count += 1,
            Severity::Note => {}
        }
        self.diagnostics.push(diag);
    }

    #[inline]
    fn has_errors(&self) -> bool {
        self.error_count > 0
    }

    #[inline]
    fn error_count(&self) -> usize {
        self.error_count
    }

    #[inline]
    fn warning_count(&self) -> usize {
        self.warning_count
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::span::FileId;

    #[test]
    fn diagnostic_sink_tracks_counts_and_spans() {
        let mut sink = VecDiagnosticSink::new();
        assert!(!sink.has_errors());

        let f = FileId::new(0);
        let d1 = Diagnostic::error(Span::new(f, 0, 5), "conflicting values")
            .with_code("E001")
            .with_secondary(Span::new(f, 10, 15), "first defined here")
            .with_note("expected string, found int");
        sink.emit(d1);
        sink.warning(Span::new(f, 20, 22), "unused alias");
        sink.note(Span::dummy(), "context note");

        assert!(sink.has_errors());
        assert_eq!(sink.error_count(), 1);
        assert_eq!(sink.warning_count(), 1);
        assert_eq!(sink.diagnostics().len(), 3);
        assert_eq!(sink.diagnostics()[0].code.as_deref(), Some("E001"));
        assert_eq!(
            sink.diagnostics()[0].primary_span(),
            Some(Span::new(f, 0, 5))
        );
        assert_eq!(sink.diagnostics()[2].primary_span(), None);

        // Object-safe sink dispatch
        let dyn_sink: &mut dyn DiagnosticSink = &mut sink;
        dyn_sink.emit(Diagnostic::error(Span::dummy(), "second error"));
        assert_eq!(sink.error_count(), 2);

        let drained = sink.take();
        assert_eq!(drained.len(), 4);
        assert!(!sink.has_errors());
        assert_eq!(sink.diagnostics(), []);
    }
}
