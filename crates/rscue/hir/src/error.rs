//! Diagnostic codes and error types for CUE HIR compilation and scope resolution.

use rscue_core::{Diagnostic, DiagnosticSink, Span};
use thiserror::Error;

/// Diagnostic code for an unbound identifier reference.
pub const E_UNBOUND_IDENT: &str = "HIR001";
/// Diagnostic code for a reserved `__*` identifier that is not a valid universe symbol.
pub const E_UNKNOWN_RESERVED_IDENT: &str = "HIR002";
/// Diagnostic code for a duplicate non-field declaration (`let`, `alias`, `import`, `for` binder) in the same block.
pub const E_DUPLICATE_BINDING: &str = "HIR003";
/// Diagnostic code for declaring both a field and a `let`/`alias`/`import` with the same name in the same block.
pub const E_FIELD_ALIAS_CONFLICT: &str = "HIR004";
/// Diagnostic code for using `_` as a field label, `let`, or invalid binding target.
pub const E_INVALID_BINDING: &str = "HIR005";
/// Diagnostic code for an invalid numeric literal that failed `parse_cue_number`.
pub const E_INVALID_NUMBER: &str = "HIR006";
/// Diagnostic code for an invalid string or bytes literal.
pub const E_INVALID_LITERAL: &str = "HIR007";
/// Diagnostic code for an invalid import path or missing package qualifier.
pub const E_INVALID_IMPORT: &str = "HIR008";
/// Diagnostic code for mismatched `package` declarations across files in one package.
pub const E_PACKAGE_MISMATCH: &str = "HIR009";
/// Diagnostic code for a pattern `[expr]` referencing a binding in the same enclosing struct.
pub const E_PATTERN_SELF_REF: &str = "HIR010";
/// Diagnostic code for a preference mark `*` outside a disjunction (`|`).
pub const E_MISPLACED_DEFAULT: &str = "HIR011";
/// Diagnostic code for an alias (`X=expr`) appearing in an invalid expression position.
pub const E_INVALID_ALIAS: &str = "HIR012";

/// Fatal structural error during HIR compilation setup.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum HirError {
    #[error("empty package input: no files provided")]
    /// The empty package variant.
    EmptyPackage,
    #[error("conflicting package names: expected '{expected}', found '{found}'")]
    /// The package mismatch variant.
    PackageMismatch {
        /// The expected.
        expected: String,
        /// The found.
        found: String,
    },
    #[error("HIR compilation failed with {error_count} error(s)")]
    /// The compilation failed variant.
    CompilationFailed {
        /// The error count.
        error_count: usize,
    },
}

/// Arguments for [`emit_error`].
pub(crate) struct EmitErrorArgs<'a0, D: DiagnosticSink, Impl0: Into<String>> {
    /// The `diags` argument.
    pub(crate) diags: &'a0 mut D,
    /// The `code` argument.
    pub(crate) code: &'static str,
    /// The `span` argument.
    pub(crate) span: Span,
    /// The `message` argument.
    pub(crate) message: Impl0,
}

/// Emits an error diagnostic with an attached HIR diagnostic code.
#[inline]
pub(crate) fn emit_error<D: DiagnosticSink>(
    EmitErrorArgs {
        diags,
        code,
        span,
        message,
    }: EmitErrorArgs<'_, D, impl Into<String>>,
) {
    diags.emit(Diagnostic::error(span, message).with_code(code));
}

/// Arguments for [`emit_error_with_prev`].
pub(crate) struct EmitErrorWithPrevArgs<
    'a0,
    D: DiagnosticSink,
    Impl0: Into<String>,
    Impl1: Into<String>,
> {
    /// The `diags` argument.
    pub(crate) diags: &'a0 mut D,
    /// The `code` argument.
    pub(crate) code: &'static str,
    /// The `span` argument.
    pub(crate) span: Span,
    /// The `message` argument.
    pub(crate) message: Impl0,
    /// The `prev_span` argument.
    pub(crate) prev_span: Span,
    /// The `prev_message` argument.
    pub(crate) prev_message: Impl1,
}

/// Emits an error diagnostic with a code and a secondary span pointing to a prior declaration.
#[inline]
pub(crate) fn emit_error_with_prev<D: DiagnosticSink>(
    EmitErrorWithPrevArgs {
        diags,
        code,
        span,
        message,
        prev_span,
        prev_message,
    }: EmitErrorWithPrevArgs<'_, D, impl Into<String>, impl Into<String>>,
) {
    let mut diag = Diagnostic::error(span, message).with_code(code);
    if !prev_span.is_dummy() {
        diag = diag.with_secondary(prev_span, prev_message);
    }
    diags.emit(diag);
}
