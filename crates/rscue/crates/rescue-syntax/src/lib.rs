//! CUE lexer, parser, AST, and visitor traits for the `rescue` evaluator.

pub use rescue_core;

pub mod ast;
pub mod lexer;
pub mod literal;
pub mod parser;
pub mod token;
pub mod visit;

pub use ast::{
    AstArena, Attr, AttrId, AttrItemId, ByteSpan, BytesLit, Clause, ClauseId, Comment, CommentId,
    Comprehension, Decl, DeclId, DeclItemId, EllipsisDecl, EmbeddingDecl, EmbeddingKind, Expr,
    ExprId, ExprItemId, FallbackClause, FallbackKind, Field, FieldConstraint, FieldId, FieldLabel,
    FieldLabelId, FieldLabelKind, File, FloatLit, ForClause, Ident, IfClause, ImportDecl,
    ImportDeclId, ImportDeclItemId, ImportSpec, ImportSpecId, ImportSpecItemId, IntLit, InterpLit,
    InterpPart, InterpPartId, LetClause, LetDecl, ListEllipsis, ListLit, PackageClause,
    PostfixAlias, PostfixOp, Selector, Stmt, StmtId, StmtItemId, StringLit, StructLit, TryClause,
    UnaryOp, BinaryOp,
};
pub use lexer::{CueLexer, CueTokenStream, Lexer, LexerConfig, TokenStream, tokenize_all};
pub use literal::{
    LiteralError, QuoteInfo, SegmentKind, parse_quotes, split_attr, unquote_any_bytes,
    unquote_bytes, unquote_segment_bytes, unquote_string,
};
pub use parser::{
    CueParser, Parser, ParserConfig, parse_expr_from_stream, parse_file_from_stream,
};
pub use token::{Token, TokenFlags, TokenKind, lookup_keyword};
pub use visit::AstVisitor;

/// Convenience helper parsing a complete CUE file into a freshly allocated [`AstArena`].
pub fn parse_file<D: rescue_core::DiagnosticSink>(
    file_id: rescue_core::FileId,
    source: &str,
    diags: &mut D,
) -> (File, AstArena) {
    let mut arena = AstArena::with_source_hint(source.len());
    let mut parser = CueParser::new();
    let file = parser.parse_file(file_id, source, &mut arena, diags);
    (file, arena)
}

/// Convenience helper parsing a standalone CUE expression into a freshly allocated [`AstArena`].
pub fn parse_expr<D: rescue_core::DiagnosticSink>(
    file_id: rescue_core::FileId,
    source: &str,
    diags: &mut D,
) -> (ExprId, AstArena) {
    let mut arena = AstArena::with_source_hint(source.len());
    let mut parser = CueParser::new();
    let expr = parser.parse_expr(file_id, source, &mut arena, diags);
    (expr, arena)
}
