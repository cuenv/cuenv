//! Recursive-descent / Pratt CUE parser operating over any [`TokenStream`] via static dispatch.

use rscue_core::{DiagnosticSink, FileId, IdxRange, Span, Spanned};
use smallvec::SmallVec;

use crate::ast::{
    AstArena, Attr, AttrId, AttrItemId, BinaryOp, ByteSpan, BytesLit, Comment, Comprehension, Decl,
    DeclId, EllipsisDecl, EmbeddingDecl, EmbeddingKind, Expr, ExprId, FallbackClause, FallbackKind,
    Field, FieldConstraint, FieldLabel, FieldLabelKind, File, FloatLit, ForClause, Ident, IfClause,
    ImportDecl, ImportDeclId, ImportSpec, ImportSpecId, IntLit, InterpLit, InterpPart, LetClause,
    LetDecl, ListEllipsis, ListLit, PackageClause, PostfixAlias, PostfixOp, Selector, Stmt, StmtId,
    StmtItemId, StringLit, StructLit, TryClause, UnaryOp,
};
use crate::lexer::{CueLexer, CueTokenStream, LexerConfig, TokenStream};
use crate::literal::{self, LiteralError, SegmentKind};
use crate::token::{Token, TokenKind};

/// Parser configuration controlling optional language compatibility flags and safety limits.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
pub struct ParserConfig {
    /// Whether `// ...` comments are recorded into [`File::comments`].
    pub parse_comments: bool,
    /// Allow legacy `X=expr` prefix aliases (CUE v0.8..v0.17).
    pub allow_prefix_alias: bool,
    /// Allow CUE v0.18+ `label~X` / `label~(K, V)` postfix aliases.
    pub allow_postfix_alias: bool,
    /// Allow CUE v0.18+ `expr...` explicit-open postfix operator.
    pub allow_postfix_ellipsis: bool,
    /// Allow `...expr` inside structs per the CUE language spec.
    pub allow_struct_ellipsis_expr: bool,
    /// Allow CUE v0.16+ `try` / `else` / `otherwise` / `fallback` comprehension clauses.
    pub allow_try_clauses: bool,
    /// Maximum recursive nesting depth before bailing cleanly with a diagnostic.
    pub max_nest_depth: usize,
    /// Maximum number of errors before stopping further diagnostics.
    pub max_errors: usize,
}

impl Default for ParserConfig {
    #[inline]
    fn default() -> Self {
        Self {
            parse_comments: true,
            allow_prefix_alias: true,
            allow_postfix_alias: true,
            allow_postfix_ellipsis: true,
            allow_struct_ellipsis_expr: true,
            allow_try_clauses: true,
            max_nest_depth: 4096,
            max_errors: 128,
        }
    }
}

/// Arguments for [`parse_file`].
pub struct ParserParseFileArgs<'a0, 'a1, 'a2, D: DiagnosticSink> {
    /// The `file_id` argument.
    pub file_id: FileId,
    /// The `source` argument.
    pub source: &'a0 str,
    /// The `arena` argument.
    pub arena: &'a1 mut AstArena,
    /// The `diags` argument.
    pub diags: &'a2 mut D,
}

/// Arguments for [`parse_expr`].
pub struct ParserParseExprArgs<'a0, 'a1, 'a2, D: DiagnosticSink> {
    /// The `file_id` argument.
    pub file_id: FileId,
    /// The `source` argument.
    pub source: &'a0 str,
    /// The `arena` argument.
    pub arena: &'a1 mut AstArena,
    /// The `diags` argument.
    pub diags: &'a2 mut D,
}

/// Trait abstracting a CUE parser producing arena-allocated [`File`] and [`ExprId`] nodes.
pub trait Parser {
    /// Parses a full CUE source file into `arena`, reporting syntax diagnostics to `diags`.
    fn parse_file<D: DiagnosticSink>(&mut self, args: ParserParseFileArgs<'_, '_, '_, D>) -> File;

    /// Parses a standalone CUE expression into `arena`, reporting syntax diagnostics to `diags`.
    fn parse_expr<D: DiagnosticSink>(&mut self, args: ParserParseExprArgs<'_, '_, '_, D>)
    -> ExprId;
}

/// Default CUE parser implementation with full spec + CUE v0.18 support and error recovery.
#[derive(Copy, Clone, Debug, Default)]
pub struct CueParser {
    config: ParserConfig,
}

impl CueParser {
    /// Creates a [`CueParser`] with default configuration.
    #[inline]
    #[must_use]
    pub fn new() -> Self {
        Self {
            config: ParserConfig::default(),
        }
    }

    /// Creates a [`CueParser`] with explicit [`ParserConfig`].
    #[inline]
    #[must_use]
    pub fn with_config(config: ParserConfig) -> Self {
        Self { config }
    }

    /// Returns the active [`ParserConfig`].
    #[inline]
    #[must_use]
    pub const fn config(&self) -> ParserConfig {
        self.config
    }
}

impl Parser for CueParser {
    fn parse_file<D: DiagnosticSink>(
        &mut self,
        ParserParseFileArgs {
            file_id,
            source,
            arena,
            diags,
        }: ParserParseFileArgs<'_, '_, '_, D>,
    ) -> File {
        let lexer = CueLexer::with_config(
            file_id,
            source,
            LexerConfig {
                scan_comments: self.config.parse_comments,
                insert_commas: true,
            },
        );
        let mut stream = CueTokenStream::new(lexer, diags);
        parse_file_from_stream(ParseFileFromStreamArgs {
            stream: &mut stream,
            config: self.config,
            arena,
            diags,
        })
    }

    fn parse_expr<D: DiagnosticSink>(
        &mut self,
        ParserParseExprArgs {
            file_id,
            source,
            arena,
            diags,
        }: ParserParseExprArgs<'_, '_, '_, D>,
    ) -> ExprId {
        let lexer = CueLexer::with_config(
            file_id,
            source,
            LexerConfig {
                scan_comments: false,
                insert_commas: true,
            },
        );
        let mut stream = CueTokenStream::new(lexer, diags);
        parse_expr_from_stream(ParseExprFromStreamArgs {
            stream: &mut stream,
            config: self.config,
            arena,
            diags,
        })
    }
}

/// Arguments for [`parse_file_from_stream`].
pub struct ParseFileFromStreamArgs<'a0, 'a1, 'a2, S, D: DiagnosticSink> {
    /// The `stream` argument.
    pub stream: &'a0 mut S,
    /// The `config` argument.
    pub config: ParserConfig,
    /// The `arena` argument.
    pub arena: &'a1 mut AstArena,
    /// The `diags` argument.
    pub diags: &'a2 mut D,
}

/// Parses a complete CUE file from any [`TokenStream`] using static dispatch.
#[expect(
    clippy::must_use_candidate,
    reason = "the result is also reported through the `&mut` arguments, so callers may ignore it"
)]
pub fn parse_file_from_stream<'src, S: TokenStream<'src>, D: DiagnosticSink>(
    ParseFileFromStreamArgs {
        stream,
        config,
        arena,
        diags,
    }: ParseFileFromStreamArgs<'_, '_, '_, S, D>,
) -> File {
    let mut state = ParserState::new(ParserStateNewArgs {
        stream,
        config,
        arena,
        diags,
    });
    let file = state.parse_file();
    state.finish_comments(file)
}

/// Arguments for [`parse_expr_from_stream`].
pub struct ParseExprFromStreamArgs<'a0, 'a1, 'a2, S, D: DiagnosticSink> {
    /// The `stream` argument.
    pub stream: &'a0 mut S,
    /// The `config` argument.
    pub config: ParserConfig,
    /// The `arena` argument.
    pub arena: &'a1 mut AstArena,
    /// The `diags` argument.
    pub diags: &'a2 mut D,
}

/// Parses a standalone CUE expression from any [`TokenStream`] using static dispatch.
#[expect(
    clippy::must_use_candidate,
    reason = "the result is also reported through the `&mut` arguments, so callers may ignore it"
)]
pub fn parse_expr_from_stream<'src, S: TokenStream<'src>, D: DiagnosticSink>(
    ParseExprFromStreamArgs {
        stream,
        config,
        arena,
        diags,
    }: ParseExprFromStreamArgs<'_, '_, '_, S, D>,
) -> ExprId {
    let mut state = ParserState::new(ParserStateNewArgs {
        stream,
        config,
        arena,
        diags,
    });
    let expr = state.parse_rhs();
    if state.cur().kind != TokenKind::Eof && !state.cur().is_elided_comma() {
        let span = state.cur().span;
        let found = state.cur().kind;
        state.error(span, format!("unexpected token '{found}' after expression"));
    }
    expr
}

struct ParserState<'a, 'src, S: TokenStream<'src>, D: DiagnosticSink> {
    stream: &'a mut S,
    config: ParserConfig,
    arena: &'a mut AstArena,
    diags: &'a mut D,
    nest_depth: usize,
    error_count: usize,
    last_sync_offset: u32,
    sync_same_count: u8,
    _marker: std::marker::PhantomData<&'src str>,
}

enum LabelOutcome {
    /// A comprehension (`for` / `if` / `try`) or `let` declaration was parsed directly.
    Decl(Decl),
    /// An expression was parsed; `is_label` indicates whether it can act as a field label.
    Candidate { expr: ExprId, is_label: bool },
}

struct ParserStateNewArgs<'a, S, D: DiagnosticSink> {
    stream: &'a mut S,
    config: ParserConfig,
    arena: &'a mut AstArena,
    diags: &'a mut D,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClosedHash {
    Yes,
    No,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Grouped {
    Yes,
    No,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IsBytes {
    Yes,
    No,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rhs {
    Yes,
    No,
}

impl<'a, 'src, S: TokenStream<'src>, D: DiagnosticSink> ParserState<'a, 'src, S, D> {
    fn new(
        ParserStateNewArgs {
            stream,
            config,
            arena,
            diags,
        }: ParserStateNewArgs<'a, S, D>,
    ) -> Self {
        Self {
            stream,
            config,
            arena,
            diags,
            nest_depth: 0,
            error_count: 0,
            last_sync_offset: u32::MAX,
            sync_same_count: 0,
            _marker: std::marker::PhantomData,
        }
    }

    #[inline]
    fn cur(&self) -> Token<'src> {
        self.stream.current()
    }

    #[inline]
    fn peek(&mut self) -> Token<'src> {
        self.stream.peek(self.diags)
    }

    #[inline]
    fn bump(&mut self) -> Token<'src> {
        self.stream.bump(self.diags)
    }

    #[inline]
    fn file_id(&self) -> FileId {
        self.stream.file_id()
    }

    #[inline]
    fn dummy_eof_span(&self) -> Span {
        let len = u32::try_from(self.stream.source().len()).unwrap_or(u32::MAX);
        Span::new(self.file_id(), len, len)
    }

    fn error(&mut self, span: Span, msg: impl Into<String>) {
        if self.error_count < self.config.max_errors {
            self.error_count += 1;
            self.diags.error(span, msg);
        }
    }

    fn error_expected(&mut self, expected: &str) {
        let tok = self.cur();
        if tok.is_elided_comma() {
            self.error(tok.span, format!("expected {expected}, found newline"));
        } else if tok.kind.is_literal() {
            self.error(
                tok.span,
                format!("expected {expected}, found '{}' {:?}", tok.kind, tok.slice),
            );
        } else {
            self.error(
                tok.span,
                format!("expected {expected}, found '{}'", tok.kind),
            );
        }
    }

    fn expect(&mut self, kind: TokenKind) -> Option<Token<'src>> {
        let tok = self.cur();
        if tok.kind == kind {
            Some(self.bump())
        } else {
            self.error_expected(&format!("'{kind}'"));
            if tok.kind != TokenKind::Eof {
                self.bump();
            }
            None
        }
    }

    fn expect_closing(&mut self, kind: TokenKind, context: &str) -> Token<'src> {
        let tok = self.cur();
        if tok.kind != kind && tok.is_elided_comma() {
            self.error(tok.span, format!("missing ',' before newline in {context}"));
            self.bump();
        }
        let now = self.cur();
        if now.kind == kind {
            self.bump()
        } else {
            self.error_expected(&format!("'{kind}'"));
            now
        }
    }

    fn expect_comma_or(&mut self, follow1: TokenKind, follow2: TokenKind) {
        let tok = self.cur();
        if tok.kind == TokenKind::Comma {
            self.bump();
        } else if tok.kind == follow1 || tok.kind == follow2 || tok.kind == TokenKind::Eof {
            // optional before closer / EOF
        } else {
            self.error_expected("','");
            self.sync_to_comma_or(&[follow1, follow2]);
        }
    }

    fn consume_decl_comma(&mut self, stop: TokenKind, context: &str) {
        let tok = self.cur();
        if tok.kind == TokenKind::Comma {
            self.bump();
        } else if tok.kind == stop || tok.kind == TokenKind::Eof {
            // optional
        } else {
            if tok.is_elided_comma() {
                self.error(tok.span, "missing ',' before newline");
            } else {
                self.error(tok.span, format!("missing ',' in {context}"));
            }
            self.sync_to_comma_or(&[stop]);
            if self.cur().kind == TokenKind::Comma {
                self.bump();
            }
        }
    }

    fn sync_to_comma_or(&mut self, stops: &[TokenKind]) {
        loop {
            let tok = self.cur();
            if tok.kind == TokenKind::Eof || stops.contains(&tok.kind) {
                return;
            }
            if tok.kind == TokenKind::Comma {
                if tok.span.start == self.last_sync_offset {
                    self.sync_same_count += 1;
                    if self.sync_same_count < 4 {
                        return;
                    }
                    // Force progress to avoid infinite recovery loops.
                    self.bump();
                    return;
                }
                self.last_sync_offset = tok.span.start;
                self.sync_same_count = 0;
                return;
            }
            self.bump();
        }
    }

    #[inline]
    fn enter_nest(&mut self) -> bool {
        if self.nest_depth >= self.config.max_nest_depth {
            let span = self.cur().span;
            self.error(
                span,
                format!(
                    "expression exceeds maximum nesting depth of {}",
                    self.config.max_nest_depth
                ),
            );
            return false;
        }
        self.nest_depth += 1;
        true
    }

    #[inline]
    fn exit_nest(&mut self) {
        self.nest_depth = self.nest_depth.saturating_sub(1);
    }

    fn finish_comments(&mut self, mut file: File) -> File {
        let raw_comments = self.stream.take_comments();
        if raw_comments.is_empty() {
            return file;
        }
        let mut buf = Vec::with_capacity(raw_comments.len());
        for tok in raw_comments {
            let text = self.arena.intern(tok.slice);
            buf.push(Comment {
                text,
                span: tok.span,
            });
        }
        file.comments = self.arena.alloc_comments(buf);
        file
    }

    // ------------------------------------------------------------------------
    // File, Package, Imports, Attributes
    // ------------------------------------------------------------------------

    fn parse_file(&mut self) -> File {
        let file_id = self.file_id();
        let src_len = u32::try_from(self.stream.source().len()).unwrap_or(u32::MAX);
        let full_span = Span::new(file_id, 0, src_len);

        let mut file_attrs: SmallVec<[AttrId; 4]> = SmallVec::new();
        while self.cur().kind == TokenKind::Attr {
            let attr_id = self.parse_attribute();
            file_attrs.push(attr_id);
            self.consume_decl_comma(TokenKind::Eof, "file preamble");
        }

        let package = if self.cur().kind == TokenKind::KwPackage {
            Some(self.parse_package_clause())
        } else {
            None
        };

        // Attributes after `package` are file attributes only if followed by `import`.
        let mut post_pkg_attrs: SmallVec<[AttrId; 4]> = SmallVec::new();
        while self.cur().kind == TokenKind::Attr {
            let attr_id = self.parse_attribute();
            post_pkg_attrs.push(attr_id);
            self.consume_decl_comma(TokenKind::Eof, "file preamble");
        }

        let mut decl_buf: SmallVec<[DeclId; 16]> = SmallVec::new();
        if self.cur().kind == TokenKind::KwImport {
            file_attrs.extend(post_pkg_attrs);
        } else {
            for attr_id in post_pkg_attrs {
                let d = self.arena.alloc_decl(Decl::Attr(attr_id));
                decl_buf.push(d);
            }
        }

        let mut import_decls: SmallVec<[ImportDeclId; 8]> = SmallVec::new();
        while self.cur().kind == TokenKind::KwImport {
            let imp_id = self.parse_import_decl();
            import_decls.push(imp_id);
        }

        self.parse_field_list_into(TokenKind::Eof, &mut decl_buf);

        if self.cur().kind != TokenKind::Eof {
            self.error_expected("'EOF'");
        }

        let attrs_range = self.arena.alloc_attr_list(file_attrs);
        let imports_range = self.arena.alloc_import_decls(import_decls);
        let decls_range = self.arena.alloc_decl_list(decl_buf);

        File {
            file_id,
            attrs: attrs_range,
            package,
            imports: imports_range,
            decls: decls_range,
            comments: IdxRange::empty(),
            span: full_span,
        }
    }

    fn parse_package_clause(&mut self) -> PackageClause {
        let pkg_tok = self.bump(); // `package`
        let ident = self.parse_ident();
        let name_str = self.arena.str(ident.name);
        if name_str == "_" || name_str.starts_with('#') || name_str.starts_with("_#") {
            self.error(ident.span, format!("invalid package name {name_str}"));
        }
        let span = pkg_tok.span.merge(ident.span);
        self.expect_comma_or(TokenKind::Eof, TokenKind::Eof);
        PackageClause { name: ident, span }
    }

    fn parse_import_decl(&mut self) -> ImportDeclId {
        let import_tok = self.bump(); // `import`
        let mut specs: SmallVec<[ImportSpecId; 8]> = SmallVec::new();
        let mut lparen = None;
        let mut rparen = None;
        let end_span;

        if self.cur().kind == TokenKind::LParen {
            let lp = self.bump();
            lparen = Some(lp.span);
            while self.cur().kind != TokenKind::RParen && self.cur().kind != TokenKind::Eof {
                specs.push(self.parse_import_spec(Grouped::Yes));
            }
            let rp = self.expect_closing(TokenKind::RParen, "import declaration");
            rparen = Some(rp.span);
            end_span = rp.span;
            self.expect_comma_or(TokenKind::Eof, TokenKind::Eof);
        } else {
            let spec_id = self.parse_import_spec(Grouped::No);
            end_span = self.arena.import_spec(spec_id).span;
            specs.push(spec_id);
        }

        let specs_range = self.arena.alloc_import_specs(specs);
        self.arena.alloc_import_decl(ImportDecl {
            lparen,
            specs: specs_range,
            rparen,
            span: import_tok.span.merge(end_span),
        })
    }

    fn parse_import_spec(&mut self, grouped: Grouped) -> ImportSpecId {
        let grouped = matches!(grouped, Grouped::Yes);
        let mut start_span = self.cur().span;
        let alias = if self.cur().kind.is_ident_like() {
            let ident = self.parse_ident_decl();
            let s = self.arena.str(ident.name);
            if s.starts_with('#') || s.starts_with("_#") {
                self.error(ident.span, "cannot import package as definition identifier");
            }
            start_span = ident.span;
            Some(ident)
        } else {
            None
        };

        let path_tok = self.cur();
        let (path, pkg_qualifier, raw_path, path_span) = match path_tok.kind {
            TokenKind::String => {
                self.bump();
                let raw_id = self.arena.intern(path_tok.slice);
                match literal::unquote_string(path_tok.slice) {
                    Ok(unquoted) => {
                        let (loc, qual) = split_and_validate_import(&unquoted);
                        if loc.is_none() {
                            self.error(
                                path_tok.span,
                                format!("invalid import path: {}", path_tok.slice),
                            );
                        }
                        let loc_str = loc.unwrap_or(&unquoted);
                        let path_id = self.arena.intern(loc_str);
                        let qual_id = qual.map(|q| self.arena.intern(q));
                        (path_id, qual_id, raw_id, path_tok.span)
                    }
                    Err(err) => {
                        self.error(path_tok.span, format!("invalid import path: {err}"));
                        let empty = self.arena.intern("");
                        (empty, None, raw_id, path_tok.span)
                    }
                }
            }
            TokenKind::Interpolation => {
                self.error(path_tok.span, "import path must not be interpolated");
                let _ = self.parse_interpolation();
                let empty = self.arena.intern("");
                (empty, None, empty, path_tok.span)
            }
            _ => {
                self.error_expected("import path");
                if grouped {
                    self.sync_to_comma_or(&[TokenKind::RParen]);
                } else {
                    self.sync_to_comma_or(&[TokenKind::Eof]);
                }
                let empty = self.arena.intern("");
                (empty, None, empty, path_tok.span)
            }
        };

        if grouped {
            self.expect_comma_or(TokenKind::RParen, TokenKind::Eof);
        } else {
            self.expect_comma_or(TokenKind::Eof, TokenKind::Eof);
        }

        let span = start_span.merge(path_span);
        self.arena.alloc_import_spec(ImportSpec {
            alias,
            path,
            pkg_qualifier,
            raw_path,
            path_span,
            span,
        })
    }

    fn parse_attributes(&mut self) -> IdxRange<AttrItemId> {
        if self.cur().kind != TokenKind::Attr {
            return IdxRange::empty();
        }
        let mut attrs: SmallVec<[AttrId; 4]> = SmallVec::new();
        while self.cur().kind == TokenKind::Attr {
            attrs.push(self.parse_attribute());
        }
        self.arena.alloc_attr_list(attrs)
    }

    fn parse_attribute(&mut self) -> AttrId {
        let tok = self.bump();
        let raw_id = self.arena.intern(tok.slice);
        let (name, body) = literal::split_attr(tok.slice).unwrap_or_else(|| {
            let stripped = tok.slice.strip_prefix('@').unwrap_or(tok.slice);
            (stripped, "")
        });
        let name_id = self.arena.intern(name);
        let body_id = self.arena.intern(body);
        self.arena.alloc_attr(Attr {
            name: name_id,
            body: body_id,
            raw: raw_id,
            span: tok.span,
        })
    }

    // ------------------------------------------------------------------------
    // Structs & Declarations
    // ------------------------------------------------------------------------

    fn parse_struct(&mut self, closed_hash: ClosedHash, hash_span: Option<Span>) -> ExprId {
        let closed_hash = matches!(closed_hash, ClosedHash::Yes);
        if !self.enter_nest() {
            let span = self.cur().span;
            return self.arena.alloc_expr(Expr::Bad(span));
        }
        let lbrace = self.bump(); // `{`
        let start_span = hash_span.map_or(lbrace.span, |hs| hs.merge(lbrace.span));

        let mut decls: SmallVec<[DeclId; 8]> = SmallVec::new();
        self.parse_field_list_into(TokenKind::RBrace, &mut decls);
        let rbrace = self.expect_closing(TokenKind::RBrace, "struct literal");
        let decls_range = self.arena.alloc_decl_list(decls);

        self.exit_nest();
        self.arena.alloc_expr(Expr::Struct(StructLit {
            decls: decls_range,
            closed_hash,
            span: start_span.merge(rbrace.span),
        }))
    }

    fn parse_field_list_into<A: smallvec::Array<Item = DeclId>>(
        &mut self,
        stop: TokenKind,
        out: &mut SmallVec<A>,
    ) {
        while self.cur().kind != stop && self.cur().kind != TokenKind::Eof {
            let before_offset = self.cur().span.start;
            let before_kind = self.cur().kind;
            if stop == TokenKind::Eof && before_kind == TokenKind::RBrace {
                break;
            }
            match before_kind {
                TokenKind::Attr => {
                    let attr_id = self.parse_attribute();
                    out.push(self.arena.alloc_decl(Decl::Attr(attr_id)));
                    self.consume_decl_comma(stop, "struct literal");
                }
                TokenKind::Ellipsis => {
                    let ell = self.bump();
                    let ty = if self.config.allow_struct_ellipsis_expr
                        && !matches!(self.cur().kind, TokenKind::Comma | TokenKind::Eof)
                        && self.cur().kind != stop
                    {
                        Some(self.parse_rhs())
                    } else {
                        None
                    };
                    let end_span = ty.map_or(ell.span, |e| self.arena.expr(e).span());
                    out.push(self.arena.alloc_decl(Decl::Ellipsis(EllipsisDecl {
                        ty,
                        span: ell.span.merge(end_span),
                    })));
                    self.consume_decl_comma(stop, "struct literal");
                }
                _ => {
                    let decl = self.parse_field_or_decl(stop);
                    out.push(self.arena.alloc_decl(decl));
                }
            }
            // Progress guard: if error recovery failed to advance on unexpected token, skip it.
            if self.cur().span.start == before_offset
                && self.cur().kind == before_kind
                && self.cur().kind != stop
                && self.cur().kind != TokenKind::Eof
            {
                self.bump();
            }
        }
    }

    fn parse_field_or_decl(&mut self, stop: TokenKind) -> Decl {
        if !self.enter_nest() {
            return Decl::Bad(self.cur().span);
        }
        let res = self.parse_field_or_decl_inner(stop);
        self.exit_nest();
        res
    }

    #[expect(
        clippy::unwrap_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn parse_field_or_decl_inner(&mut self, stop: TokenKind) -> Decl {
        let start_span = self.cur().span;

        let outcome = self.parse_label_candidate(Rhs::No, stop);
        let (first_expr, is_label) = match outcome {
            LabelOutcome::Decl(decl) => {
                self.consume_decl_comma(stop, "struct literal");
                return decl;
            }
            LabelOutcome::Candidate { expr, is_label } => (expr, is_label),
        };

        if !is_label {
            let expr_span = self.arena.expr(first_expr).span();
            if matches!(self.arena.expr(first_expr), Expr::Alias { .. }) {
                self.error(expr_span, "expected label or ':'");
                self.consume_decl_comma(stop, "struct literal");
                return Decl::Bad(start_span.merge(expr_span));
            }
            self.consume_decl_comma(stop, "struct literal");
            return Decl::Embedding(EmbeddingDecl {
                kind: EmbeddingKind::Expr(first_expr),
                span: expr_span,
            });
        }

        // `first_expr` is label-shaped. If not followed by label punctuation (`:`, `?`, `!`, `~`),
        // then it's an embedded expression (e.g. `{ foo }`, `{ "hi \(x)" }`, `{ [1, 2] }`).
        if !matches!(
            self.cur().kind,
            TokenKind::Colon | TokenKind::Question | TokenKind::Bang | TokenKind::Tilde
        ) {
            let expr_span = self.arena.expr(first_expr).span();
            match self.cur().kind {
                TokenKind::Comma | TokenKind::Eof => {
                    self.consume_decl_comma(stop, "struct literal");
                    return Decl::Embedding(EmbeddingDecl {
                        kind: EmbeddingKind::Expr(first_expr),
                        span: expr_span,
                    });
                }
                k if k == stop => {
                    return Decl::Embedding(EmbeddingDecl {
                        kind: EmbeddingKind::Expr(first_expr),
                        span: expr_span,
                    });
                }
                _ => {
                    self.error_expected("label or ':'");
                    self.sync_to_comma_or(&[stop]);
                    if self.cur().kind == TokenKind::Comma {
                        self.bump();
                    }
                    return Decl::Bad(start_span.merge(self.cur().span));
                }
            }
        }

        // Definitely a field declaration (`label [~alias] [?|!] : ...`).
        let mut labels: SmallVec<[FieldLabel; 4]> = SmallVec::new();
        let first_label = self.finish_field_label(first_expr);
        labels.push(first_label);
        self.expect(TokenKind::Colon);

        let value = loop {
            match self.parse_label_candidate(Rhs::Yes, stop) {
                LabelOutcome::Decl(_) => unreachable!("rhs never produces standalone decl"),
                LabelOutcome::Candidate { expr, is_label } => {
                    if is_label
                        && matches!(
                            self.cur().kind,
                            TokenKind::Colon
                                | TokenKind::Question
                                | TokenKind::Bang
                                | TokenKind::Tilde
                        )
                    {
                        let lbl = self.finish_field_label(expr);
                        labels.push(lbl);
                        self.expect(TokenKind::Colon);
                    } else {
                        break expr;
                    }
                }
            }
        };

        let attrs = self.parse_attributes();
        let end_span = if attrs.is_empty() {
            self.arena.expr(value).span()
        } else {
            let last_attr = *self.arena.attr_list(attrs).last().unwrap();
            self.arena.attr(last_attr).span
        };

        self.consume_decl_comma(stop, "struct literal");
        let labels_range = self.arena.alloc_field_labels(labels);
        let field_id = self.arena.alloc_field(Field {
            labels: labels_range,
            value,
            attrs,
            span: start_span.merge(end_span),
        });
        Decl::Field(field_id)
    }

    fn finish_field_label(&mut self, expr_id: ExprId) -> FieldLabel {
        let (prefix_alias, inner_id, start_span) = match self.arena.expr(expr_id).clone() {
            Expr::Alias {
                name, value, span, ..
            } => (Some(name), value, span),
            other => (None, expr_id, other.span()),
        };

        let kind = match self.arena.expr(inner_id).clone() {
            Expr::Ident(ident) => {
                self.check_decl_ident(ident);
                FieldLabelKind::Ident(ident)
            }
            Expr::Null(span) => {
                let name = self.arena.intern("null");
                FieldLabelKind::Ident(Ident { name, span })
            }
            Expr::Bool { value, span } => {
                let name = self.arena.intern(if value { "true" } else { "false" });
                FieldLabelKind::Ident(Ident { name, span })
            }
            Expr::String(s) => FieldLabelKind::String(s),
            Expr::Interpolation(interp) => FieldLabelKind::Interpolation(interp),
            Expr::Paren { inner, .. } => FieldLabelKind::Dynamic(inner),
            Expr::List(list) => {
                if list.closed_hash {
                    self.error(list.span, "a closed list literal cannot be a label");
                } else if list.ellipsis.is_some() || list.elems.len() != 1 {
                    self.error(list.span, "square bracket must have exactly one element");
                }
                let pat_expr = self
                    .arena
                    .expr_list(list.elems)
                    .first()
                    .copied()
                    .unwrap_or_else(|| self.arena.alloc_expr(Expr::Bad(list.span)));
                FieldLabelKind::Pattern(pat_expr)
            }
            other => {
                self.error(other.span(), "invalid field label");
                let bad = self.arena.alloc_expr(Expr::Bad(other.span()));
                FieldLabelKind::Dynamic(bad)
            }
        };

        let postfix_alias = self.parse_postfix_alias();

        let mut end_span = postfix_alias.map_or(start_span, |p| p.span);
        let constraint = match self.cur().kind {
            TokenKind::Question => {
                let q = self.bump();
                if matches!(kind, FieldLabelKind::Pattern(_)) {
                    self.error(q.span, "pattern constraint cannot be marked optional");
                }
                end_span = q.span;
                FieldConstraint::Optional
            }
            TokenKind::Bang => {
                let b = self.bump();
                if matches!(kind, FieldLabelKind::Pattern(_)) {
                    self.error(b.span, "pattern constraint cannot be marked required");
                }
                end_span = b.span;
                FieldConstraint::Required
            }
            _ => FieldConstraint::None,
        };

        FieldLabel {
            kind,
            prefix_alias,
            postfix_alias,
            constraint,
            span: start_span.merge(end_span),
        }
    }

    fn parse_postfix_alias(&mut self) -> Option<PostfixAlias> {
        if self.cur().kind != TokenKind::Tilde {
            return None;
        }
        let tilde = self.bump();
        if !self.config.allow_postfix_alias {
            self.error(
                tilde.span,
                "postfix alias syntax (~X) is disabled by parser configuration",
            );
        }

        if self.cur().kind == TokenKind::LParen {
            let _lp = self.bump();
            let first = self.parse_ident();
            if self.cur().kind == TokenKind::RParen {
                let rp = self.bump();
                return Some(PostfixAlias {
                    label_alias: None,
                    value_alias: first,
                    span: tilde.span.merge(rp.span),
                });
            }
            self.expect(TokenKind::Comma);
            let second = self.parse_ident();
            let rp = self.expect_closing(TokenKind::RParen, "postfix alias");
            Some(PostfixAlias {
                label_alias: Some(first),
                value_alias: second,
                span: tilde.span.merge(rp.span),
            })
        } else {
            let ident = self.parse_ident();
            Some(PostfixAlias {
                label_alias: None,
                value_alias: ident,
                span: tilde.span.merge(ident.span),
            })
        }
    }

    fn parse_label_candidate(&mut self, rhs: Rhs, _stop: TokenKind) -> LabelOutcome {
        let rhs = matches!(rhs, Rhs::Yes);
        let tok = self.cur();
        if !rhs {
            match tok.kind {
                TokenKind::KwLet => {
                    if self.peek().kind.is_ident_like() {
                        let let_tok = self.bump();
                        let name = self.parse_ident_decl();
                        self.expect(TokenKind::Eq);
                        let value = self.parse_rhs();
                        let val_span = self.arena.expr(value).span();
                        return LabelOutcome::Decl(Decl::Let(LetDecl {
                            name,
                            value,
                            span: let_tok.span.merge(val_span),
                        }));
                    }
                }
                TokenKind::KwFor | TokenKind::KwIf => {
                    match self.try_parse_comprehension_in_struct() {
                        Ok(comp) => {
                            return LabelOutcome::Decl(Decl::Embedding(EmbeddingDecl {
                                span: comp.span,
                                kind: EmbeddingKind::Comprehension(comp),
                            }));
                        }
                        Err(Some(ident)) => {
                            let expr = self.arena.alloc_expr(Expr::Ident(ident));
                            return LabelOutcome::Candidate {
                                expr,
                                is_label: true,
                            };
                        }
                        Err(None) => {}
                    }
                }
                TokenKind::Ident if self.config.allow_try_clauses && tok.slice == "try" => {
                    let pk = self.peek().kind;
                    if (pk == TokenKind::LBrace || pk.is_ident_like())
                        && let Ok(comp) = self.try_parse_comprehension_in_struct()
                    {
                        return LabelOutcome::Decl(Decl::Embedding(EmbeddingDecl {
                            span: comp.span,
                            kind: EmbeddingKind::Comprehension(comp),
                        }));
                    }
                }
                _ => {}
            }
        }

        let expr = self.parse_expr_with_optional_alias();
        let is_label = self.is_label_expr(expr);
        LabelOutcome::Candidate { expr, is_label }
    }

    #[expect(
        clippy::unwrap_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn try_parse_comprehension_in_struct(&mut self) -> Result<Comprehension, Option<Ident>> {
        let clauses = self.try_parse_comprehension_clauses()?;
        let body = if self.cur().kind == TokenKind::LBrace {
            self.parse_struct(ClosedHash::No, None)
        } else {
            self.error_expected("'{'");
            self.arena.alloc_expr(Expr::Bad(self.cur().span))
        };
        let fallback = self.try_parse_fallback_clause();
        let start_span = self
            .arena
            .stmt(*self.arena.stmt_list(clauses).first().unwrap())
            .span();
        let end_span = fallback.map_or_else(|| self.arena.expr(body).span(), |f| f.span);
        Ok(Comprehension {
            clauses,
            body,
            fallback,
            span: start_span.merge(end_span),
        })
    }

    /// Parses one or more comprehension clauses.
    ///
    /// Returns `Ok(clauses)` on success, or `Err(None)` if the first token was actually an
    /// identifier/field label (like `if: 1`, `for: 1`, `if!: 1`, `{ if }`).
    /// Note: for `if!: 1`, we avoid consuming `if` prematurely by recognizing `Bang` + `Colon`
    /// only after `if`—Wait: if we did consume `if`, we synthesize `Ident("if")`? Even better:
    /// see the `if_bang_label` handling inside `parse_field_or_decl` or return `Err(Some(ident))`!
    fn try_parse_comprehension_clauses(&mut self) -> Result<IdxRange<StmtItemId>, Option<Ident>> {
        let mut clauses: SmallVec<[StmtId; 4]> = SmallVec::new();
        let mut first = true;

        loop {
            let tok = self.cur();
            match tok.kind {
                TokenKind::KwFor => {
                    let pk = self.peek().kind;
                    if first
                        && matches!(
                            pk,
                            TokenKind::Colon
                                | TokenKind::Eq
                                | TokenKind::Question
                                | TokenKind::Bang
                                | TokenKind::Tilde
                                | TokenKind::Comma
                                | TokenKind::RBrace
                                | TokenKind::RBracket
                                | TokenKind::Eof
                        )
                    {
                        return Err(None);
                    }
                    let for_tok = self.bump();
                    let mut key = None;
                    let mut value = self.parse_ident_decl();
                    if self.cur().kind == TokenKind::Comma {
                        self.bump();
                        key = Some(value);
                        value = self.parse_ident_decl();
                    }
                    self.expect(TokenKind::KwIn);
                    let source = self.parse_rhs();
                    let end_span = self.arena.expr(source).span();
                    let stmt_id = self.arena.alloc_stmt(Stmt::For(ForClause {
                        key,
                        value,
                        source,
                        span: for_tok.span.merge(end_span),
                    }));
                    clauses.push(stmt_id);
                }
                TokenKind::KwIf => {
                    let pk = self.peek().kind;
                    if first {
                        if matches!(
                            pk,
                            TokenKind::Colon
                                | TokenKind::Eq
                                | TokenKind::Question
                                | TokenKind::Tilde
                                | TokenKind::Comma
                                | TokenKind::RBrace
                                | TokenKind::RBracket
                                | TokenKind::Eof
                        ) {
                            return Err(None);
                        }
                        if pk == TokenKind::Bang {
                            // Need 1 more token of lookahead to distinguish `if!: 1` from `if !cond { ... }`.
                            let if_tok = self.bump();
                            if self.peek().kind == TokenKind::Colon {
                                let name = self.arena.intern(if_tok.slice);
                                return Err(Some(Ident {
                                    name,
                                    span: if_tok.span,
                                }));
                            }
                            let cond = self.parse_rhs();
                            let end_span = self.arena.expr(cond).span();
                            let stmt_id = self.arena.alloc_stmt(Stmt::If(IfClause {
                                cond,
                                span: if_tok.span.merge(end_span),
                            }));
                            clauses.push(stmt_id);
                            if self.cur().kind == TokenKind::Comma {
                                self.bump();
                            }
                            first = false;
                            continue;
                        }
                    }
                    let if_tok = self.bump();
                    let cond = self.parse_rhs();
                    let end_span = self.arena.expr(cond).span();
                    let stmt_id = self.arena.alloc_stmt(Stmt::If(IfClause {
                        cond,
                        span: if_tok.span.merge(end_span),
                    }));
                    clauses.push(stmt_id);
                }
                TokenKind::KwLet if !first => {
                    let let_tok = self.bump();
                    let name = self.parse_ident_decl();
                    self.expect(TokenKind::Eq);
                    let value = self.parse_rhs();
                    let end_span = self.arena.expr(value).span();
                    let stmt_id = self.arena.alloc_stmt(Stmt::Let(LetClause {
                        name,
                        value,
                        span: let_tok.span.merge(end_span),
                    }));
                    clauses.push(stmt_id);
                }
                TokenKind::Ident if self.config.allow_try_clauses && tok.slice == "try" => {
                    let pk = self.peek().kind;
                    if first && pk != TokenKind::LBrace && !pk.is_ident_like() {
                        return Err(None);
                    }
                    let try_tok = self.bump();
                    let (binding, end_span) =
                        if self.cur().kind.is_ident_like() && self.peek().kind == TokenKind::Eq {
                            let name = self.parse_ident_decl();
                            self.expect(TokenKind::Eq);
                            let value = self.parse_rhs();
                            let es = self.arena.expr(value).span();
                            (Some((name, value)), es)
                        } else {
                            (None, try_tok.span)
                        };
                    let stmt_id = self.arena.alloc_stmt(Stmt::Try(TryClause {
                        binding,
                        span: try_tok.span.merge(end_span),
                    }));
                    clauses.push(stmt_id);
                }
                _ => break,
            }

            if self.cur().kind == TokenKind::Comma {
                self.bump();
            }
            first = false;
        }

        if clauses.is_empty() {
            return Err(None);
        }
        Ok(self.arena.alloc_stmt_list(clauses))
    }

    fn try_parse_fallback_clause(&mut self) -> Option<FallbackClause> {
        let tok = self.cur();
        if tok.kind != TokenKind::Ident {
            return None;
        }
        let kind = match tok.slice {
            "else" => FallbackKind::Else,
            "otherwise" => FallbackKind::Otherwise,
            "fallback" => FallbackKind::Fallback,
            _ => return None,
        };
        if !self.config.allow_try_clauses || self.peek().kind != TokenKind::LBrace {
            return None;
        }
        let kw_tok = self.bump();
        let body = self.parse_struct(ClosedHash::No, None);
        let body_span = self.arena.expr(body).span();
        Some(FallbackClause {
            kind,
            body,
            span: kw_tok.span.merge(body_span),
        })
    }

    fn parse_expr_with_optional_alias(&mut self) -> ExprId {
        let lhs = self.parse_expr();
        if self.cur().kind == TokenKind::Eq {
            let eq = self.bump();
            if !self.config.allow_prefix_alias {
                self.error(
                    eq.span,
                    "old-style prefix alias (=) is disabled; use postfix syntax (~X)",
                );
            }
            let val = self.parse_rhs();
            let val_span = self.arena.expr(val).span();
            if let Expr::Ident(ident) = self.arena.expr(lhs).clone() {
                self.check_decl_ident(ident);
                let span = ident.span.merge(val_span);
                return self.arena.alloc_expr(Expr::Alias {
                    name: ident,
                    value: val,
                    eq_span: eq.span,
                    span,
                });
            }
            self.error(eq.span, "expected identifier for alias");
            return val;
        }
        lhs
    }

    fn is_label_expr(&self, expr_id: ExprId) -> bool {
        let inner = match self.arena.expr(expr_id) {
            Expr::Alias { value, .. } => *value,
            _ => expr_id,
        };
        matches!(
            self.arena.expr(inner),
            Expr::Ident(_)
                | Expr::Null(_)
                | Expr::Bool { .. }
                | Expr::String(_)
                | Expr::Interpolation(_)
                | Expr::Paren { .. }
                | Expr::List(_)
        )
    }

    // ------------------------------------------------------------------------
    // Lists & List Comprehensions
    // ------------------------------------------------------------------------

    fn parse_list(&mut self, closed_hash: ClosedHash, hash_span: Option<Span>) -> ExprId {
        let closed_hash = matches!(closed_hash, ClosedHash::Yes);
        if !self.enter_nest() {
            let span = self.cur().span;
            return self.arena.alloc_expr(Expr::Bad(span));
        }
        let lbrack = self.bump(); // `[`
        let start_span = hash_span.map_or(lbrack.span, |hs| hs.merge(lbrack.span));

        let mut elems: SmallVec<[ExprId; 8]> = SmallVec::new();
        while !matches!(
            self.cur().kind,
            TokenKind::RBracket | TokenKind::Ellipsis | TokenKind::Eof
        ) {
            let before_offset = self.cur().span.start;
            let before_kind = self.cur().kind;
            let (elem, keep_going) = self.parse_list_element();
            elems.push(elem);
            if !keep_going {
                break;
            }
            if self.cur().span.start == before_offset
                && self.cur().kind == before_kind
                && !matches!(
                    self.cur().kind,
                    TokenKind::RBracket | TokenKind::Ellipsis | TokenKind::Eof
                )
            {
                self.bump();
            }
        }

        let ellipsis = if self.cur().kind == TokenKind::Ellipsis {
            let ell = self.bump();
            if closed_hash {
                self.error(ell.span, "closed list literal cannot end in an ellipsis");
            }
            let ty = if matches!(
                self.cur().kind,
                TokenKind::Comma | TokenKind::RBracket | TokenKind::Eof
            ) {
                None
            } else {
                Some(self.parse_rhs())
            };
            if self.cur().kind == TokenKind::Comma {
                self.bump();
            } else if self.cur().kind != TokenKind::RBracket && self.cur().kind != TokenKind::Eof {
                self.error_expected("']'");
            }
            let end_span = ty.map_or(ell.span, |e| self.arena.expr(e).span());
            Some(ListEllipsis {
                ty,
                span: ell.span.merge(end_span),
            })
        } else {
            None
        };

        let rbrack = self.expect_closing(TokenKind::RBracket, "list literal");
        let elems_range = self.arena.alloc_expr_list(elems);
        self.exit_nest();
        self.arena.alloc_expr(Expr::List(ListLit {
            elems: elems_range,
            ellipsis,
            closed_hash,
            span: start_span.merge(rbrack.span),
        }))
    }

    #[expect(
        clippy::unwrap_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn parse_list_element(&mut self) -> (ExprId, bool) {
        let tok = self.cur();
        let is_comp_start = matches!(tok.kind, TokenKind::KwFor | TokenKind::KwIf)
            || (self.config.allow_try_clauses
                && tok.kind == TokenKind::Ident
                && tok.slice == "try"
                && (self.peek().kind == TokenKind::LBrace || self.peek().kind.is_ident_like()));

        if is_comp_start {
            match self.try_parse_comprehension_clauses() {
                Ok(clauses) => {
                    let body = if self.cur().kind == TokenKind::LBrace {
                        self.parse_struct(ClosedHash::No, None)
                    } else {
                        self.error_expected("'{'");
                        self.arena.alloc_expr(Expr::Bad(self.cur().span))
                    };
                    let fallback = self.try_parse_fallback_clause();
                    let start_span = self
                        .arena
                        .stmt(*self.arena.stmt_list(clauses).first().unwrap())
                        .span();
                    let end_span =
                        fallback.map_or_else(|| self.arena.expr(body).span(), |f| f.span);
                    let comp_expr = self.arena.alloc_expr(Expr::Comprehension(Comprehension {
                        clauses,
                        body,
                        fallback,
                        span: start_span.merge(end_span),
                    }));
                    if self.cur().kind == TokenKind::Comma {
                        self.bump();
                        return (comp_expr, true);
                    }
                    if matches!(
                        self.cur().kind,
                        TokenKind::RBracket | TokenKind::Ellipsis | TokenKind::Eof
                    ) {
                        return (comp_expr, false);
                    }
                    if matches!(self.cur().kind, TokenKind::KwFor | TokenKind::KwIf) {
                        return (comp_expr, true);
                    }
                    self.error_expected("','");
                    self.sync_to_comma_or(&[TokenKind::RBracket, TokenKind::Ellipsis]);
                    if self.cur().kind == TokenKind::Comma {
                        self.bump();
                        return (comp_expr, true);
                    }
                    return (comp_expr, false);
                }
                Err(Some(ident)) => {
                    // `if` was followed by `!:`? Impossible in list, fall back to Ident.
                    let id_expr = self.arena.alloc_expr(Expr::Ident(ident));
                    let full = self.parse_binary_tail(1, id_expr);
                    return self.finish_list_elem_comma(full);
                }
                Err(None) => {
                    // e.g. `[if, for]` -> parsed normally below via `parse_expr_with_optional_alias`
                }
            }
        }

        let expr = self.parse_expr_with_optional_alias();
        self.finish_list_elem_comma(expr)
    }

    fn finish_list_elem_comma(&mut self, expr: ExprId) -> (ExprId, bool) {
        if self.cur().kind == TokenKind::Comma {
            self.bump();
            (expr, true)
        } else if matches!(
            self.cur().kind,
            TokenKind::RBracket | TokenKind::Ellipsis | TokenKind::Eof
        ) {
            (expr, false)
        } else if matches!(self.cur().kind, TokenKind::KwFor | TokenKind::KwIf) {
            self.error_expected("','");
            (expr, true)
        } else {
            self.error_expected("','");
            self.sync_to_comma_or(&[TokenKind::RBracket, TokenKind::Ellipsis]);
            if self.cur().kind == TokenKind::Comma {
                self.bump();
                (expr, true)
            } else {
                (expr, false)
            }
        }
    }

    // ------------------------------------------------------------------------
    // Expressions (Precedence Climbing + Postfix + Operands)
    // ------------------------------------------------------------------------

    fn parse_rhs(&mut self) -> ExprId {
        self.parse_expr()
    }

    fn parse_expr(&mut self) -> ExprId {
        self.parse_binary_expr(1)
    }

    fn parse_binary_expr(&mut self, min_prec: u8) -> ExprId {
        let lhs = self.parse_unary_expr();
        self.parse_binary_tail(min_prec, lhs)
    }

    fn parse_binary_tail(&mut self, min_prec: u8, mut lhs: ExprId) -> ExprId {
        loop {
            let op_tok = self.cur();
            let prec = op_tok.kind.binary_precedence();
            if prec < min_prec || prec == 0 {
                return lhs;
            }
            let op = token_to_binary_op(op_tok.kind);
            self.bump();
            let rhs = self.parse_binary_expr(prec + 1);
            let span = self
                .arena
                .expr(lhs)
                .span()
                .merge(self.arena.expr(rhs).span());
            lhs = self.arena.alloc_expr(Expr::Binary {
                op,
                lhs,
                rhs,
                op_span: op_tok.span,
                span,
            });
        }
    }

    fn parse_unary_expr(&mut self) -> ExprId {
        if !self.enter_nest() {
            let span = self.cur().span;
            return self.arena.alloc_expr(Expr::Bad(span));
        }
        let res = if self.cur().kind.is_unary_op() {
            let op_tok = self.bump();
            let op = token_to_unary_op(op_tok.kind);
            let inner = self.parse_unary_expr();
            let span = op_tok.span.merge(self.arena.expr(inner).span());
            self.arena.alloc_expr(Expr::Unary {
                op,
                expr: inner,
                op_span: op_tok.span,
                span,
            })
        } else {
            self.parse_primary_expr()
        };
        self.exit_nest();
        res
    }

    fn parse_primary_expr(&mut self) -> ExprId {
        let operand = self.parse_operand();
        self.parse_primary_tail(operand)
    }

    fn parse_primary_tail(&mut self, mut x: ExprId) -> ExprId {
        loop {
            match self.cur().kind {
                TokenKind::Dot => {
                    let dot = self.bump();
                    let next = self.cur();
                    let sel = if next.kind.is_ident_like() || next.kind.is_value_keyword() {
                        let tok = self.bump();
                        let name = self.arena.intern(tok.slice);
                        Selector::Ident(Ident {
                            name,
                            span: tok.span,
                        })
                    } else if next.kind == TokenKind::String && !next.is_multiline() {
                        let tok = self.bump();
                        let lit = self.make_string_lit(tok);
                        Selector::String(lit)
                    } else {
                        self.error_expected("selector");
                        let fallback_name = self.arena.intern("_");
                        if next.kind != TokenKind::Comma
                            && next.kind != TokenKind::RBrace
                            && next.kind != TokenKind::RBracket
                            && next.kind != TokenKind::RParen
                            && next.kind != TokenKind::Eof
                        {
                            self.bump();
                        }
                        Selector::Ident(Ident {
                            name: fallback_name,
                            span: dot.span,
                        })
                    };
                    let span = self.arena.expr(x).span().merge(sel.span());
                    x = self.arena.alloc_expr(Expr::Selector { base: x, sel, span });
                    x = self.wrap_optional_ref(x);
                }
                TokenKind::LBracket => {
                    x = self.parse_index_or_slice(x);
                }
                TokenKind::LParen => {
                    x = self.parse_call(x);
                }
                TokenKind::Ellipsis if self.config.allow_postfix_ellipsis => {
                    let ell = self.bump();
                    let span = self.arena.expr(x).span().merge(ell.span);
                    x = self.arena.alloc_expr(Expr::Postfix {
                        op: PostfixOp::Ellipsis,
                        expr: x,
                        op_span: ell.span,
                        span,
                    });
                }
                _ => break,
            }
        }
        x
    }

    fn wrap_optional_ref(&mut self, x: ExprId) -> ExprId {
        if self.cur().kind == TokenKind::Question && self.peek().kind != TokenKind::Colon {
            let q = self.bump();
            let span = self.arena.expr(x).span().merge(q.span);
            return self.arena.alloc_expr(Expr::Postfix {
                op: PostfixOp::Optional,
                expr: x,
                op_span: q.span,
                span,
            });
        }
        x
    }

    fn parse_index_or_slice(&mut self, base: ExprId) -> ExprId {
        let lbrack = self.bump(); // `[`
        let base_span = self.arena.expr(base).span();
        if self.cur().kind == TokenKind::RBracket {
            let rbrack = self.bump();
            self.error_expected("operand");
            let bad = self
                .arena
                .alloc_expr(Expr::Bad(lbrack.span.merge(rbrack.span)));
            return self.arena.alloc_expr(Expr::Index {
                base,
                index: bad,
                span: base_span.merge(rbrack.span),
            });
        }

        let first = if self.cur().kind == TokenKind::Colon {
            None
        } else {
            Some(self.parse_rhs())
        };

        if self.cur().kind == TokenKind::Colon {
            self.bump();
            let high = if matches!(
                self.cur().kind,
                TokenKind::Colon | TokenKind::RBracket | TokenKind::Eof
            ) {
                None
            } else {
                Some(self.parse_rhs())
            };
            let rbrack = self.expect_closing(TokenKind::RBracket, "slice expression");
            return self.arena.alloc_expr(Expr::Slice {
                base,
                low: first,
                high,
                span: base_span.merge(rbrack.span),
            });
        }

        if self.cur().kind == TokenKind::Comma {
            self.bump();
        }
        let rbrack = self.expect_closing(TokenKind::RBracket, "index expression");
        let index = first.unwrap_or_else(|| self.arena.alloc_expr(Expr::Bad(lbrack.span)));
        let node = self.arena.alloc_expr(Expr::Index {
            base,
            index,
            span: base_span.merge(rbrack.span),
        });
        self.wrap_optional_ref(node)
    }

    fn parse_call(&mut self, func: ExprId) -> ExprId {
        let _lparen = self.bump(); // `(`
        let func_span = self.arena.expr(func).span();
        let mut args: SmallVec<[ExprId; 4]> = SmallVec::new();
        let mut ellipsis = None;

        while self.cur().kind != TokenKind::RParen && self.cur().kind != TokenKind::Eof {
            if self.cur().kind == TokenKind::Ellipsis {
                let ell = self.bump();
                ellipsis = Some(ell.span);
                if self.cur().kind == TokenKind::Comma {
                    self.bump();
                }
                break;
            }
            args.push(self.parse_rhs());
            if self.cur().kind == TokenKind::Comma {
                self.bump();
            } else if self.cur().kind == TokenKind::RParen {
                break;
            } else {
                self.error_expected("','");
                self.sync_to_comma_or(&[TokenKind::RParen]);
                if self.cur().kind == TokenKind::Comma {
                    self.bump();
                }
            }
        }

        let rparen = self.expect_closing(TokenKind::RParen, "argument list");
        let args_range = self.arena.alloc_expr_list(args);
        self.arena.alloc_expr(Expr::Call {
            func,
            args: args_range,
            ellipsis,
            span: func_span.merge(rparen.span),
        })
    }

    fn parse_operand(&mut self) -> ExprId {
        let tok = self.cur();
        match tok.kind {
            TokenKind::Ident if tok.slice == "#" => {
                let pk = self.peek();
                let adjacent = pk.span.start == tok.span.end;
                if adjacent && pk.kind == TokenKind::LBrace {
                    let hash_tok = self.bump();
                    return self.parse_struct(ClosedHash::Yes, Some(hash_tok.span));
                }
                if adjacent && pk.kind == TokenKind::LBracket {
                    let hash_tok = self.bump();
                    return self.parse_list(ClosedHash::Yes, Some(hash_tok.span));
                }
                let ident = self.parse_ident();
                let node = self.arena.alloc_expr(Expr::Ident(ident));
                self.wrap_optional_ref(node)
            }
            TokenKind::Ident
            | TokenKind::KwPackage
            | TokenKind::KwImport
            | TokenKind::KwFor
            | TokenKind::KwIn
            | TokenKind::KwIf
            | TokenKind::KwLet => {
                let ident = self.parse_ident();
                let node = self.arena.alloc_expr(Expr::Ident(ident));
                self.wrap_optional_ref(node)
            }
            TokenKind::Bottom => {
                let b = self.bump();
                self.arena.alloc_expr(Expr::Bottom(b.span))
            }
            TokenKind::KwNull => {
                let n = self.bump();
                self.arena.alloc_expr(Expr::Null(n.span))
            }
            TokenKind::KwTrue => {
                let t = self.bump();
                self.arena.alloc_expr(Expr::Bool {
                    value: true,
                    span: t.span,
                })
            }
            TokenKind::KwFalse => {
                let f = self.bump();
                self.arena.alloc_expr(Expr::Bool {
                    value: false,
                    span: f.span,
                })
            }
            TokenKind::Int => {
                let t = self.bump();
                let raw = self.arena.intern(t.slice);
                self.arena
                    .alloc_expr(Expr::Int(IntLit { raw, span: t.span }))
            }
            TokenKind::Float => {
                let t = self.bump();
                let raw = self.arena.intern(t.slice);
                self.arena
                    .alloc_expr(Expr::Float(FloatLit { raw, span: t.span }))
            }
            TokenKind::String => {
                let t = self.bump();
                let lit = self.make_string_lit(t);
                self.arena.alloc_expr(Expr::String(lit))
            }
            TokenKind::Bytes => {
                let t = self.bump();
                let lit = self.make_bytes_lit(t);
                self.arena.alloc_expr(Expr::Bytes(lit))
            }
            TokenKind::Interpolation => self.parse_interpolation(),
            TokenKind::LBrace => self.parse_struct(ClosedHash::No, None),
            TokenKind::LBracket => self.parse_list(ClosedHash::No, None),
            TokenKind::LParen => {
                if !self.enter_nest() {
                    return self.arena.alloc_expr(Expr::Bad(tok.span));
                }
                let lp = self.bump();
                let inner = self.parse_rhs();
                let rp = self.expect_closing(TokenKind::RParen, "parenthesized expression");
                self.exit_nest();
                self.arena.alloc_expr(Expr::Paren {
                    inner,
                    span: lp.span.merge(rp.span),
                })
            }
            _ => {
                self.error_expected("operand");
                self.sync_to_comma_or(&[TokenKind::RBrace, TokenKind::RBracket, TokenKind::RParen]);
                let end = self.cur().span;
                self.arena.alloc_expr(Expr::Bad(tok.span.merge(end)))
            }
        }
    }

    fn parse_interpolation(&mut self) -> ExprId {
        if !self.enter_nest() {
            let span = self.cur().span;
            return self.arena.alloc_expr(Expr::Bad(span));
        }

        let first_tok = self.bump(); // `Interpolation`
        let is_bytes = first_tok.is_bytes();
        let start_span = first_tok.span;
        let mut end_span;

        let mut exprs: SmallVec<[ExprId; 4]> = SmallVec::new();
        let mut mid_tokens: SmallVec<[Token<'src>; 4]> = SmallVec::new();
        let mut last_tok: Option<Token<'src>> = None;

        loop {
            let expr = self.parse_rhs();
            exprs.push(expr);

            // Consume any newline-elided comma before `)` inside the interpolation expression.
            if self.cur().is_elided_comma() {
                self.bump();
            }

            if self.cur().kind != TokenKind::RParen {
                self.error_expected("')' for string interpolation");
                end_span = self.cur().span;
                break;
            }

            let next_seg = self.stream.resume_interpolation(self.diags);
            end_span = next_seg.span;
            if next_seg.kind == TokenKind::Interpolation {
                mid_tokens.push(next_seg);
                self.bump(); // advance into the next interpolation expression
            } else {
                last_tok = Some(next_seg);
                self.bump(); // advance past the closing String/Bytes token
                break;
            }
        }

        let mut parts: SmallVec<[InterpPart; 8]> = SmallVec::new();
        if let Some(last) = last_tok {
            match literal::parse_quotes(first_tok.slice, last.slice) {
                Ok((info, n_start, _)) => {
                    let first_decoded = literal::unquote_segment_bytes(
                        &first_tok.slice[n_start..],
                        &info,
                        SegmentKind::InterpFirst,
                    );
                    parts.push(self.build_interp_literal_part(
                        first_tok,
                        first_decoded,
                        if is_bytes { IsBytes::Yes } else { IsBytes::No },
                    ));

                    for (idx, &expr_id) in exprs.iter().enumerate() {
                        let expr_span = self.arena.expr(expr_id).span();
                        parts.push(InterpPart::Expr {
                            expr: expr_id,
                            span: expr_span,
                        });
                        if idx < mid_tokens.len() {
                            let mt = mid_tokens[idx];
                            let dec = literal::unquote_segment_bytes(
                                mt.slice,
                                &info,
                                SegmentKind::InterpMiddle,
                            );
                            parts.push(self.build_interp_literal_part(
                                mt,
                                dec,
                                if is_bytes { IsBytes::Yes } else { IsBytes::No },
                            ));
                        }
                    }

                    let last_decoded =
                        literal::unquote_segment_bytes(last.slice, &info, SegmentKind::InterpLast);
                    parts.push(self.build_interp_literal_part(
                        last,
                        last_decoded,
                        if is_bytes { IsBytes::Yes } else { IsBytes::No },
                    ));
                }
                Err(err) => {
                    self.error(
                        start_span.merge(end_span),
                        format!("invalid interpolation: {err}"),
                    );
                    parts.push(self.build_fallback_interp_part(
                        first_tok,
                        if is_bytes { IsBytes::Yes } else { IsBytes::No },
                    ));
                    for (idx, &expr_id) in exprs.iter().enumerate() {
                        let expr_span = self.arena.expr(expr_id).span();
                        parts.push(InterpPart::Expr {
                            expr: expr_id,
                            span: expr_span,
                        });
                        if idx < mid_tokens.len() {
                            parts.push(self.build_fallback_interp_part(
                                mid_tokens[idx],
                                if is_bytes { IsBytes::Yes } else { IsBytes::No },
                            ));
                        }
                    }
                    parts.push(self.build_fallback_interp_part(
                        last,
                        if is_bytes { IsBytes::Yes } else { IsBytes::No },
                    ));
                }
            }
        } else {
            // Unclosed interpolation recovery
            parts.push(self.build_fallback_interp_part(
                first_tok,
                if is_bytes { IsBytes::Yes } else { IsBytes::No },
            ));
            for &expr_id in &exprs {
                let expr_span = self.arena.expr(expr_id).span();
                parts.push(InterpPart::Expr {
                    expr: expr_id,
                    span: expr_span,
                });
            }
        }

        let parts_range = self.arena.alloc_interp_parts(parts);
        self.exit_nest();
        self.arena.alloc_expr(Expr::Interpolation(InterpLit {
            is_bytes,
            parts: parts_range,
            span: start_span.merge(end_span),
        }))
    }

    fn build_interp_literal_part(
        &mut self,
        tok: Token<'src>,
        decoded: Result<Vec<u8>, LiteralError>,
        is_bytes: IsBytes,
    ) -> InterpPart {
        let is_bytes = matches!(is_bytes, IsBytes::Yes);
        let raw = self.arena.intern(tok.slice);
        match decoded {
            Ok(bytes) => {
                if is_bytes {
                    let bspan = self.arena.alloc_bytes(&bytes);
                    InterpPart::Bytes {
                        raw,
                        value: bspan,
                        span: tok.span,
                    }
                } else if let Ok(s) = String::from_utf8(bytes) {
                    let value = self.arena.intern(&s);
                    InterpPart::Str {
                        raw,
                        value,
                        span: tok.span,
                    }
                } else {
                    self.error(tok.span, "invalid UTF-8 encoding in string literal");
                    let value = self.arena.intern("");
                    InterpPart::Str {
                        raw,
                        value,
                        span: tok.span,
                    }
                }
            }
            Err(err) => {
                self.error(tok.span, format!("{err}"));
                self.build_fallback_interp_part(
                    tok,
                    if is_bytes { IsBytes::Yes } else { IsBytes::No },
                )
            }
        }
    }

    fn build_fallback_interp_part(&mut self, tok: Token<'src>, is_bytes: IsBytes) -> InterpPart {
        let is_bytes = matches!(is_bytes, IsBytes::Yes);
        let raw = self.arena.intern(tok.slice);
        if is_bytes {
            InterpPart::Bytes {
                raw,
                value: ByteSpan::EMPTY,
                span: tok.span,
            }
        } else {
            let empty = self.arena.intern("");
            InterpPart::Str {
                raw,
                value: empty,
                span: tok.span,
            }
        }
    }

    fn make_string_lit(&mut self, tok: Token<'src>) -> StringLit {
        let raw = self.arena.intern(tok.slice);
        let value = if tok.is_simple_string() && tok.slice.len() >= 2 {
            let inner = &tok.slice[1..tok.slice.len() - 1];
            self.arena.intern(inner)
        } else {
            match literal::unquote_string(tok.slice) {
                Ok(s) => self.arena.intern(&s),
                Err(err) => {
                    self.error(tok.span, format!("{err}"));
                    self.arena.intern("")
                }
            }
        };
        StringLit {
            raw,
            value,
            span: tok.span,
        }
    }

    fn make_bytes_lit(&mut self, tok: Token<'src>) -> BytesLit {
        let raw = self.arena.intern(tok.slice);
        let value = if tok.is_simple_string() && tok.slice.len() >= 2 {
            let inner = &tok.slice[1..tok.slice.len() - 1];
            self.arena.alloc_bytes(inner.as_bytes())
        } else {
            match literal::unquote_bytes(tok.slice) {
                Ok(bytes) => self.arena.alloc_bytes(&bytes),
                Err(err) => {
                    self.error(tok.span, format!("{err}"));
                    ByteSpan::EMPTY
                }
            }
        };
        BytesLit {
            raw,
            value,
            span: tok.span,
        }
    }

    fn parse_ident(&mut self) -> Ident {
        let tok = self.cur();
        if tok.kind.is_ident_like() {
            self.bump();
            let name = self.arena.intern(tok.slice);
            Ident {
                name,
                span: tok.span,
            }
        } else {
            self.error_expected("identifier");
            let span = if tok.kind == TokenKind::Eof {
                self.dummy_eof_span()
            } else {
                tok.span
            };
            if tok.kind != TokenKind::Eof
                && !matches!(
                    tok.kind,
                    TokenKind::Comma
                        | TokenKind::Colon
                        | TokenKind::Eq
                        | TokenKind::RBrace
                        | TokenKind::RBracket
                        | TokenKind::RParen
                )
            {
                self.bump();
            }
            let name = self.arena.intern("_");
            Ident { name, span }
        }
    }

    fn parse_ident_decl(&mut self) -> Ident {
        let ident = self.parse_ident();
        self.check_decl_ident(ident);
        ident
    }

    fn check_decl_ident(&mut self, ident: Ident) {
        if self.arena.str(ident.name).starts_with("__") {
            self.error(ident.span, "identifiers starting with '__' are reserved");
        }
    }
}

#[inline]
fn token_to_unary_op(kind: TokenKind) -> UnaryOp {
    match kind {
        TokenKind::Plus => UnaryOp::Plus,
        TokenKind::Minus => UnaryOp::Neg,
        TokenKind::Bang => UnaryOp::Not,
        TokenKind::Star => UnaryOp::Default,
        TokenKind::Lt => UnaryOp::Lt,
        TokenKind::Le => UnaryOp::Le,
        TokenKind::Gt => UnaryOp::Gt,
        TokenKind::Ge => UnaryOp::Ge,
        TokenKind::Ne => UnaryOp::Ne,
        TokenKind::Match => UnaryOp::Match,
        TokenKind::NotMatch => UnaryOp::NotMatch,
        _ => unreachable!("non-unary token {kind:?}"),
    }
}

#[inline]
fn token_to_binary_op(kind: TokenKind) -> BinaryOp {
    match kind {
        TokenKind::Pipe => BinaryOp::Or,
        TokenKind::Amp => BinaryOp::And,
        TokenKind::PipePipe => BinaryOp::LogOr,
        TokenKind::AmpAmp => BinaryOp::LogAnd,
        TokenKind::EqEq => BinaryOp::Eq,
        TokenKind::Ne => BinaryOp::Ne,
        TokenKind::Lt => BinaryOp::Lt,
        TokenKind::Le => BinaryOp::Le,
        TokenKind::Gt => BinaryOp::Gt,
        TokenKind::Ge => BinaryOp::Ge,
        TokenKind::Match => BinaryOp::Match,
        TokenKind::NotMatch => BinaryOp::NotMatch,
        TokenKind::Plus => BinaryOp::Add,
        TokenKind::Minus => BinaryOp::Sub,
        TokenKind::Star => BinaryOp::Mul,
        TokenKind::Slash => BinaryOp::Div,
        _ => unreachable!("non-binary token {kind:?}"),
    }
}

fn split_and_validate_import(unquoted: &str) -> (Option<&str>, Option<&str>) {
    const ILLEGAL: &str = "!\"#$%&'()*,:;<=>?[\\]^{|}`\u{FFFD}";
    let (loc, qual) = match unquoted.rsplit_once(':') {
        Some((l, q)) => {
            if q.is_empty() {
                return (None, None);
            }
            (l, Some(q))
        }
        None => (unquoted, None),
    };
    if loc.is_empty() {
        return (None, None);
    }
    for ch in loc.chars() {
        if ch.is_control() || ch.is_whitespace() || ILLEGAL.contains(ch) {
            return (None, None);
        }
    }
    (Some(loc), qual)
}
