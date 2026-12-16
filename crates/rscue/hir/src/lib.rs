//! High-level Intermediate Representation (HIR) lowering and lexical scope
//! resolution for the `rscue` CUE evaluator.
//!
//! `rscue-hir` follows a trait-first, arena-allocated design with static dispatch
//! on hot paths:
//! - [`ScopeResolver`] / [`CueScopeResolver`] for lexical, file, package, and universe resolution
//! - [`Compiler`] / [`CueCompiler`] for AST-to-HIR lowering, shorthand desugaring,
//!   field conjunct merging, and eager literal/number decoding
//! - [`HirVisitor`] for static-dispatch HIR traversal

pub use rscue_core;
pub use rscue_parser;

pub mod compile;
pub mod error;
pub mod hir;
pub mod scope;
pub mod visit;

pub use compile::{Compiler, CompilerConfig, CueCompiler, ParsedFile};
pub use error::{
    E_DUPLICATE_BINDING, E_FIELD_ALIAS_CONFLICT, E_INVALID_ALIAS, E_INVALID_BINDING,
    E_INVALID_IMPORT, E_INVALID_LITERAL, E_INVALID_NUMBER, E_MISPLACED_DEFAULT, E_PACKAGE_MISMATCH,
    E_PATTERN_SELF_REF, E_UNBOUND_IDENT, E_UNKNOWN_RESERVED_IDENT, HirError,
};
pub use hir::{
    ByteSpan, HirAlias, HirAliasId, HirAliasItemId, HirAliasTarget, HirArena, HirAttr, HirAttrId,
    HirAttrItemId, HirBinaryOp, HirBinding, HirClause, HirClauseId, HirClauseItemId,
    HirComprehension, HirComprehensionId, HirComprehensionItemId, HirDecl, HirDeclId,
    HirDeclItemId, HirDisjunctionArm, HirDisjunctionArmId, HirDynamicField, HirDynamicFieldId,
    HirDynamicFieldItemId, HirEllipsis, HirEllipsisId, HirEllipsisItemId, HirExpr, HirExprId,
    HirExprItemId, HirFallback, HirField, HirFieldConjunct, HirFieldConjunctId, HirFieldId,
    HirFieldItemId, HirImportId, HirInterpPart, HirInterpPartId, HirLet, HirLetId, HirLetItemId,
    HirListEllipsis, HirModule, HirModuleId, HirModuleItemId, HirPackage, HirPackageId, HirPattern,
    HirPatternId, HirPatternItemId, HirStruct, HirStructId, HirUnaryOp, ImportRef, ResolvedRef,
    UniverseSymbol,
};
pub use scope::{CueScopeResolver, DeclareOutcome, ScopeKind, ScopeResolver};
pub use visit::{
    HirVisitor, walk_clause, walk_comprehension, walk_decl, walk_dynamic_field, walk_expr,
    walk_field, walk_field_conjunct, walk_module, walk_package, walk_pattern, walk_struct,
};

use crate::compile::{
    CompilerCompileExprArgs, CompilerCompileFileArgs, CompilerCompilePackageArgs,
};
use rscue_core::{DiagnosticSink, PkgId};
use rscue_parser::ast::{AstArena, ExprId, File};

/// Arguments for [`compile_file`].
pub struct CompileFileArgs<'a0, 'a1, 'a2, D: DiagnosticSink> {
    /// The `file` argument.
    pub file: &'a0 File,
    /// The `ast` argument.
    pub ast: &'a1 AstArena,
    /// The `pkg_id` argument.
    pub pkg_id: PkgId,
    /// The `diags` argument.
    pub diags: &'a2 mut D,
}

/// Convenience helper compiling a single parsed CUE file into a freshly allocated [`HirArena`].
#[expect(
    clippy::must_use_candidate,
    reason = "the result is also reported through the `&mut` arguments, so callers may ignore it"
)]
pub fn compile_file<D: DiagnosticSink>(
    CompileFileArgs {
        file,
        ast,
        pkg_id,
        diags,
    }: CompileFileArgs<'_, '_, '_, D>,
) -> (HirPackageId, HirArena) {
    let mut hir = HirArena::with_capacity_hint(ast.expr_count() * 16);
    let mut compiler = CueCompiler::new();
    let pkg = compiler.compile_file(CompilerCompileFileArgs {
        file,
        ast,
        pkg_id,
        hir: &mut hir,
        diags,
    });
    (pkg, hir)
}

/// Convenience helper compiling a multi-file CUE package sharing `pkg_id` into a [`HirArena`].
pub fn compile_package<D: DiagnosticSink>(
    files: &[ParsedFile<'_>],
    pkg_id: PkgId,
    diags: &mut D,
) -> (HirPackageId, HirArena) {
    let est_exprs: usize = files.iter().map(|pf| pf.ast.expr_count()).sum();
    let mut hir = HirArena::with_capacity_hint(est_exprs * 16);
    let mut compiler = CueCompiler::new();
    let pkg = compiler.compile_package(CompilerCompilePackageArgs {
        files,
        pkg_id,
        hir: &mut hir,
        diags,
    });
    (pkg, hir)
}

/// Arguments for [`compile_expr`].
pub struct CompileExprArgs<'a0, 'a1, D: DiagnosticSink> {
    /// The `expr` argument.
    pub expr: ExprId,
    /// The `ast` argument.
    pub ast: &'a0 AstArena,
    /// The `pkg_id` argument.
    pub pkg_id: PkgId,
    /// The `diags` argument.
    pub diags: &'a1 mut D,
}

/// Convenience helper compiling a standalone CUE expression into a [`HirArena`].
#[expect(
    clippy::must_use_candidate,
    reason = "the result is also reported through the `&mut` arguments, so callers may ignore it"
)]
pub fn compile_expr<D: DiagnosticSink>(
    CompileExprArgs {
        expr,
        ast,
        pkg_id,
        diags,
    }: CompileExprArgs<'_, '_, D>,
) -> (HirExprId, HirArena) {
    let mut hir = HirArena::with_capacity_hint(ast.expr_count() * 16);
    let mut compiler = CueCompiler::new();
    let id = compiler.compile_expr(CompilerCompileExprArgs {
        expr,
        ast,
        pkg_id,
        hir: &mut hir,
        diags,
    });
    (id, hir)
}
