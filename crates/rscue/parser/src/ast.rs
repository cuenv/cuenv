//! Arena-allocated Abstract Syntax Tree (AST) for the CUE language.

use std::ops::Index;

use rscue_core::{
    Arena, FileId, FxInterner, IdxRange, Interner, SliceArena, Span, Spanned, StrId, VecArena,
    define_idx,
};

define_idx! {
    /// Typed index into [`AstArena`] for an [`Expr`] node.
    pub struct ExprId;
}
define_idx! {
    /// Typed index into [`AstArena`] for a comprehension [`Stmt`] (clause) node.
    pub struct StmtId;
}
define_idx! {
    /// Typed index into [`AstArena`] for a [`Decl`] node.
    pub struct DeclId;
}
define_idx! {
    /// Typed index into [`AstArena`] for a [`Field`] node.
    pub struct FieldId;
}
define_idx! {
    /// Typed index into [`AstArena`] for an [`Attr`] node.
    pub struct AttrId;
}
define_idx! {
    /// Typed index into [`AstArena`] for an [`ImportSpec`] node.
    pub struct ImportSpecId;
}
define_idx! {
    /// Typed index into [`AstArena`] for an [`ImportDecl`] node.
    pub struct ImportDeclId;
}
define_idx! {
    /// Typed index into [`AstArena`] for a [`Comment`] node.
    pub struct CommentId;
}
define_idx! {
    /// Typed index into [`AstArena`] for a [`FieldLabel`] element.
    pub struct FieldLabelId;
}
define_idx! {
    /// Typed index into [`AstArena`] for an [`InterpPart`] element.
    pub struct InterpPartId;
}

define_idx! {
    /// Indirect item index for contiguous [`ExprId`] slices in [`AstArena`].
    pub struct ExprItemId;
}
define_idx! {
    /// Indirect item index for contiguous [`StmtId`] slices in [`AstArena`].
    pub struct StmtItemId;
}
define_idx! {
    /// Indirect item index for contiguous [`DeclId`] slices in [`AstArena`].
    pub struct DeclItemId;
}
define_idx! {
    /// Indirect item index for contiguous [`AttrId`] slices in [`AstArena`].
    pub struct AttrItemId;
}
define_idx! {
    /// Indirect item index for contiguous [`ImportSpecId`] slices in [`AstArena`].
    pub struct ImportSpecItemId;
}
define_idx! {
    /// Indirect item index for contiguous [`ImportDeclId`] slices in [`AstArena`].
    pub struct ImportDeclItemId;
}

/// Alias highlighting that comprehension [`StmtId`] handles represent comprehension clauses.
pub type ClauseId = StmtId;
/// Alias highlighting that comprehension [`Stmt`] nodes represent comprehension clauses.
pub type Clause = Stmt;

/// Half-open byte slice `[start, start + len)` stored in [`AstArena`]'s decoded byte slab.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct ByteSpan {
    /// The start.
    pub start: u32,
    /// The len.
    pub len: u32,
}

impl ByteSpan {
    /// The empty constant.
    pub const EMPTY: Self = Self { start: 0, len: 0 };

    #[inline]
    #[must_use]
    /// Returns the fn.
    pub const fn is_empty(self) -> bool {
        self.len == 0
    }
}

/// Complete parsed CUE source file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File {
    /// The file id.
    pub file_id: FileId,
    /// Preamble file-level attributes (before `package`, and before `import` when followed by `import`).
    pub attrs: IdxRange<AttrItemId>,
    /// Optional `package <name>` clause.
    pub package: Option<PackageClause>,
    /// File `import` declarations.
    pub imports: IdxRange<ImportDeclItemId>,
    /// Top-level declarations (fields, embeddings, `let`, `...`, struct attributes).
    pub decls: IdxRange<DeclItemId>,
    /// Comments recorded during parsing (when comment scanning is enabled).
    pub comments: IdxRange<CommentId>,
    /// Full span of the file.
    pub span: Span,
}

impl Spanned for File {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// `package <name>` clause.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct PackageClause {
    /// The name.
    pub name: Ident,
    /// The span.
    pub span: Span,
}

impl Spanned for PackageClause {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// `import "path"` or `import ( ... )`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportDecl {
    /// The lparen.
    pub lparen: Option<Span>,
    /// The specs.
    pub specs: IdxRange<ImportSpecItemId>,
    /// The rparen.
    pub rparen: Option<Span>,
    /// The span.
    pub span: Span,
}

impl Spanned for ImportDecl {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Single import specification (`[alias] "location[:pkg]"`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct ImportSpec {
    /// The alias.
    pub alias: Option<Ident>,
    /// Unquoted import location without `:pkg` qualifier (e.g. `"registry.terraform.io/cloudflare/cloudflare"`).
    pub path: StrId,
    /// Optional `:pkg` qualifier inside the import string (e.g. `"cloudflare_provider"`).
    pub pkg_qualifier: Option<StrId>,
    /// Raw source token string (including quotes).
    pub raw_path: StrId,
    /// The path span.
    pub path_span: Span,
    /// The span.
    pub span: Span,
}

impl Spanned for ImportSpec {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Comment node (`// ...`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct Comment {
    /// The text.
    pub text: StrId,
    /// The span.
    pub span: Span,
}

impl Spanned for Comment {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Attribute (`@name(body)`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct Attr {
    /// The name.
    pub name: StrId,
    /// The body.
    pub body: StrId,
    /// The raw.
    pub raw: StrId,
    /// The span.
    pub span: Span,
}

impl Spanned for Attr {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Declaration inside a CUE file or struct literal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decl {
    /// The field variant.
    Field(FieldId),
    /// The ellipsis variant.
    Ellipsis(EllipsisDecl),
    /// The let variant.
    Let(LetDecl),
    /// The embedding variant.
    Embedding(EmbeddingDecl),
    /// The attr variant.
    Attr(AttrId),
    /// The bad variant.
    Bad(Span),
}

impl Spanned for Decl {
    #[inline]
    fn span(&self) -> Span {
        match self {
            Self::Field(id) => {
                // Callers with arena can query Field::span; Decl::Field holds id only.
                let _ = id;
                Span::dummy()
            }
            Self::Ellipsis(d) => d.span,
            Self::Let(d) => d.span,
            Self::Embedding(d) => d.span,
            Self::Attr(_) => Span::dummy(),
            Self::Bad(s) => *s,
        }
    }
}

impl Decl {
    /// Resolves the exact source [`Span`] of this declaration using `arena`.
    #[inline]
    #[must_use]
    pub fn resolve_span(&self, arena: &AstArena) -> Span {
        match self {
            Self::Field(id) => arena.field(*id).span,
            Self::Ellipsis(d) => d.span,
            Self::Let(d) => d.span,
            Self::Embedding(d) => d.span,
            Self::Attr(id) => arena.attr(*id).span,
            Self::Bad(s) => *s,
        }
    }
}

/// `...` or `...expr` inside a struct literal.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct EllipsisDecl {
    /// The ty.
    pub ty: Option<ExprId>,
    /// The span.
    pub span: Span,
}

impl Spanned for EllipsisDecl {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// `let name = expr` declaration in a struct or file.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct LetDecl {
    /// The name.
    pub name: Ident,
    /// The value.
    pub value: ExprId,
    /// The span.
    pub span: Span,
}

impl Spanned for LetDecl {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Embedded expression or comprehension inside a struct or file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmbeddingDecl {
    /// The kind.
    pub kind: EmbeddingKind,
    /// The span.
    pub span: Span,
}

impl Spanned for EmbeddingDecl {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Payload of an [`EmbeddingDecl`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EmbeddingKind {
    /// The expr variant.
    Expr(ExprId),
    /// The comprehension variant.
    Comprehension(Comprehension),
}

/// Optional/required constraint marker on a field label.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum FieldConstraint {
    #[default]
    /// The none variant.
    None,
    /// `?` optional field marker.
    Optional,
    /// `!` required field marker.
    Required,
}

/// CUE v0.18+ postfix alias on a label (`~X`, `~(X)`, or `~(K, V)`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct PostfixAlias {
    /// First identifier `K` in `~(K, V)` when dual form is used.
    pub label_alias: Option<Ident>,
    /// Value/field alias identifier `X` in `~X` / `~(X)` or `V` in `~(K, V)`.
    pub value_alias: Ident,
    /// The span.
    pub span: Span,
}

impl Spanned for PostfixAlias {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Classification of a single label component in a [`Field`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum FieldLabelKind {
    /// Identifier label (`foo`, `#Def`, `_hidden`, `_#hiddenDef`, or keyword-as-label).
    Ident(Ident),
    /// String literal label (`"foo"`, `#"bar"#`).
    String(StringLit),
    /// Interpolated string label (`"\(k)_suffix"`).
    Interpolation(InterpLit),
    /// Dynamic parenthesized label (`(expr)`).
    Dynamic(ExprId),
    /// Bracketed pattern constraint (`[expr]`, including `[X=pat]` via [`Expr::Alias`]).
    Pattern(ExprId),
}

/// Single label in a field's label chain (e.g. `pullRequest?` or `X=[pat]~(K, V)`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct FieldLabel {
    /// The kind.
    pub kind: FieldLabelKind,
    /// Legacy prefix alias (`X=label`), when present.
    pub prefix_alias: Option<Ident>,
    /// CUE v0.18 postfix alias (`label~X` or `label~(K, V)`), when present.
    pub postfix_alias: Option<PostfixAlias>,
    /// The constraint.
    pub constraint: FieldConstraint,
    /// The span.
    pub span: Span,
}

impl Spanned for FieldLabel {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Field declaration, supporting multi-label shorthand (`a: b?: c!: val @attr(...)`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    /// One or more colon-separated labels (`len >= 1`).
    pub labels: IdxRange<FieldLabelId>,
    /// Innermost field value expression (may be [`Expr::Alias`] for `foo: X=expr`).
    pub value: ExprId,
    /// Trailing field attributes (`@go(...) @json(...)`).
    pub attrs: IdxRange<AttrItemId>,
    /// The span.
    pub span: Span,
}

impl Spanned for Field {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Comprehension expression/embedding (`for ... / if ... / let ... { ... } [else/otherwise { ... }]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comprehension {
    /// The clauses.
    pub clauses: IdxRange<StmtItemId>,
    /// The body.
    pub body: ExprId,
    /// The fallback.
    pub fallback: Option<FallbackClause>,
    /// The span.
    pub span: Span,
}

impl Spanned for Comprehension {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Comprehension clause statement stored in [`AstArena`]'s `stmts` arena.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stmt {
    /// The for variant.
    For(ForClause),
    /// The if variant.
    If(IfClause),
    /// The let variant.
    Let(LetClause),
    /// The try variant.
    Try(TryClause),
}

impl Spanned for Stmt {
    #[inline]
    fn span(&self) -> Span {
        match self {
            Self::For(c) => c.span,
            Self::If(c) => c.span,
            Self::Let(c) => c.span,
            Self::Try(c) => c.span,
        }
    }
}

/// `for [key,] value in source` comprehension clause.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct ForClause {
    /// The key.
    pub key: Option<Ident>,
    /// The value.
    pub value: Ident,
    /// The source.
    pub source: ExprId,
    /// The span.
    pub span: Span,
}

impl Spanned for ForClause {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// `if cond` comprehension guard clause.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct IfClause {
    /// The cond.
    pub cond: ExprId,
    /// The span.
    pub span: Span,
}

impl Spanned for IfClause {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// `let name = expr` comprehension binding clause.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct LetClause {
    /// The name.
    pub name: Ident,
    /// The value.
    pub value: ExprId,
    /// The span.
    pub span: Span,
}

impl Spanned for LetClause {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// `try` or `try name = expr` comprehension clause.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct TryClause {
    /// The binding.
    pub binding: Option<(Ident, ExprId)>,
    /// The span.
    pub span: Span,
}

impl Spanned for TryClause {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Fallback clause keyword kind.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum FallbackKind {
    /// The else variant.
    Else,
    /// The otherwise variant.
    Otherwise,
    /// The fallback variant.
    Fallback,
}

/// Comprehension fallback clause (`else { ... }`, `otherwise { ... }`, `fallback { ... }`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct FallbackClause {
    /// The kind.
    pub kind: FallbackKind,
    /// The body.
    pub body: ExprId,
    /// The span.
    pub span: Span,
}

impl Spanned for FallbackClause {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Identifier (`foo`, `#Def`, `_hidden`, `_#hiddenDef`, `_`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct Ident {
    /// The name.
    pub name: StrId,
    /// The span.
    pub span: Span,
}

impl Spanned for Ident {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Integer literal (`42`, `0xBad_Face`, `1.5G`, `1.3Ki`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct IntLit {
    /// The raw.
    pub raw: StrId,
    /// The span.
    pub span: Span,
}

impl Spanned for IntLit {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Decimal floating-point literal (`.5`, `1.`, `1e6`, `2.718`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct FloatLit {
    /// The raw.
    pub raw: StrId,
    /// The span.
    pub span: Span,
}

impl Spanned for FloatLit {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Double-quoted UTF-8 string literal (`"..."`, `"""..."""`, `#"..."#`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct StringLit {
    /// The raw.
    pub raw: StrId,
    /// The value.
    pub value: StrId,
    /// The span.
    pub span: Span,
}

impl Spanned for StringLit {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Single-quoted bytes literal (`'...'`, `'''...'''`, `#'...'#`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct BytesLit {
    /// The raw.
    pub raw: StrId,
    /// The value.
    pub value: ByteSpan,
    /// The span.
    pub span: Span,
}

impl Spanned for BytesLit {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Interpolated string or bytes literal (`"hello \(name)!"`, `#"a \#(x) b"#`, `"""..."""`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct InterpLit {
    /// The is bytes.
    pub is_bytes: bool,
    /// The parts.
    pub parts: IdxRange<InterpPartId>,
    /// The span.
    pub span: Span,
}

impl Spanned for InterpLit {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Single segment inside an [`InterpLit`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum InterpPart {
    /// Decoded static string segment.
    Str {
        /// The raw.
        raw: StrId,
        /// The value.
        value: StrId,
        /// The span.
        span: Span,
    },
    /// Decoded static bytes segment.
    Bytes {
        /// The raw.
        raw: StrId,
        /// The value.
        value: ByteSpan,
        /// The span.
        span: Span,
    },
    /// Interpolated CUE expression `\(expr)`.
    Expr {
        /// The expr.
        expr: ExprId,
        /// The span.
        span: Span,
    },
}

impl Spanned for InterpPart {
    #[inline]
    fn span(&self) -> Span {
        match self {
            Self::Str { span, .. } | Self::Bytes { span, .. } | Self::Expr { span, .. } => *span,
        }
    }
}

/// Trailing ellipsis in a list literal (`...` or `...type`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct ListEllipsis {
    /// The ty.
    pub ty: Option<ExprId>,
    /// The span.
    pub span: Span,
}

impl Spanned for ListEllipsis {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// List literal (`[a, b]`, `[a, b, ...]`, `[a, b, ...int]`, `[for x in m { x }]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListLit {
    /// The elems.
    pub elems: IdxRange<ExprItemId>,
    /// The ellipsis.
    pub ellipsis: Option<ListEllipsis>,
    /// The closed hash.
    pub closed_hash: bool,
    /// The span.
    pub span: Span,
}

impl Spanned for ListLit {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Struct literal (`{ a: 1, ... }`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StructLit {
    /// The decls.
    pub decls: IdxRange<DeclItemId>,
    /// The closed hash.
    pub closed_hash: bool,
    /// The span.
    pub span: Span,
}

impl Spanned for StructLit {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Field selector following `.` in a selector expression.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Selector {
    /// The ident variant.
    Ident(Ident),
    /// The string variant.
    String(StringLit),
}

impl Spanned for Selector {
    #[inline]
    fn span(&self) -> Span {
        match self {
            Self::Ident(i) => i.span,
            Self::String(s) => s.span,
        }
    }
}

/// Unary prefix operator.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum UnaryOp {
    /// The plus variant.
    Plus,
    /// The neg variant.
    Neg,
    /// The not variant.
    Not,
    /// The default variant.
    Default,
    /// The lt variant.
    Lt,
    /// The le variant.
    Le,
    /// The gt variant.
    Gt,
    /// The ge variant.
    Ge,
    /// The ne variant.
    Ne,
    /// The match variant.
    Match,
    /// The not match variant.
    NotMatch,
}

/// Binary infix operator.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum BinaryOp {
    /// The or variant.
    Or,
    /// The and variant.
    And,
    /// The log or variant.
    LogOr,
    /// The log and variant.
    LogAnd,
    /// The eq variant.
    Eq,
    /// The ne variant.
    Ne,
    /// The lt variant.
    Lt,
    /// The le variant.
    Le,
    /// The gt variant.
    Gt,
    /// The ge variant.
    Ge,
    /// The match variant.
    Match,
    /// The not match variant.
    NotMatch,
    /// The add variant.
    Add,
    /// The sub variant.
    Sub,
    /// The mul variant.
    Mul,
    /// The div variant.
    Div,
}

impl BinaryOp {
    /// Returns the CUE operator precedence (`1..=7`).
    #[inline]
    #[must_use]
    pub const fn precedence(self) -> u8 {
        match self {
            Self::Or => 1,
            Self::And => 2,
            Self::LogOr => 3,
            Self::LogAnd => 4,
            Self::Eq
            | Self::Ne
            | Self::Lt
            | Self::Le
            | Self::Gt
            | Self::Ge
            | Self::Match
            | Self::NotMatch => 5,
            Self::Add | Self::Sub => 6,
            Self::Mul | Self::Div => 7,
        }
    }
}

/// Postfix operator.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum PostfixOp {
    /// Explicit open operator (`expr...`, e.g. `schema.#Base...`).
    Ellipsis,
    /// Optional reference marker (`expr?`, e.g. `a?`, `x.y?`, `l[0]?`).
    Optional,
}

/// CUE expression node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Expr {
    /// The ident variant.
    Ident(Ident),
    /// The bottom variant.
    Bottom(Span),
    /// The null variant.
    Null(Span),
    /// The bool variant.
    Bool {
        /// The value.
        value: bool,
        /// The span.
        span: Span,
    },
    /// The int variant.
    Int(IntLit),
    /// The float variant.
    Float(FloatLit),
    /// The string variant.
    String(StringLit),
    /// The bytes variant.
    Bytes(BytesLit),
    /// The interpolation variant.
    Interpolation(InterpLit),
    /// The list variant.
    List(ListLit),
    /// The struct variant.
    Struct(StructLit),
    /// The comprehension variant.
    Comprehension(Comprehension),
    /// The paren variant.
    Paren {
        /// The inner.
        inner: ExprId,
        /// The span.
        span: Span,
    },
    /// The selector variant.
    Selector {
        /// The base.
        base: ExprId,
        /// The sel.
        sel: Selector,
        /// The span.
        span: Span,
    },
    /// The index variant.
    Index {
        /// The base.
        base: ExprId,
        /// The index.
        index: ExprId,
        /// The span.
        span: Span,
    },
    /// The slice variant.
    Slice {
        /// The base.
        base: ExprId,
        /// The low.
        low: Option<ExprId>,
        /// The high.
        high: Option<ExprId>,
        /// The span.
        span: Span,
    },
    /// The call variant.
    Call {
        /// The func.
        func: ExprId,
        /// The args.
        args: IdxRange<ExprItemId>,
        /// The ellipsis.
        ellipsis: Option<Span>,
        /// The span.
        span: Span,
    },
    /// The unary variant.
    Unary {
        /// The op.
        op: UnaryOp,
        /// The expr.
        expr: ExprId,
        /// The op span.
        op_span: Span,
        /// The span.
        span: Span,
    },
    /// The binary variant.
    Binary {
        /// The op.
        op: BinaryOp,
        /// The lhs.
        lhs: ExprId,
        /// The rhs.
        rhs: ExprId,
        /// The op span.
        op_span: Span,
        /// The span.
        span: Span,
    },
    /// The postfix variant.
    Postfix {
        /// The op.
        op: PostfixOp,
        /// The expr.
        expr: ExprId,
        /// The op span.
        op_span: Span,
        /// The span.
        span: Span,
    },
    /// Value or pattern alias (`X=expr`).
    Alias {
        /// The name.
        name: Ident,
        /// The value.
        value: ExprId,
        /// The eq span.
        eq_span: Span,
        /// The span.
        span: Span,
    },
    /// The bad variant.
    Bad(Span),
}

impl Spanned for Expr {
    #[inline]
    #[expect(
        clippy::match_same_arms,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    fn span(&self) -> Span {
        match self {
            Self::Ident(n) => n.span,
            Self::Bottom(s) | Self::Null(s) | Self::Bad(s) => *s,
            Self::Bool { span, .. } => *span,
            Self::Int(n) => n.span,
            Self::Float(n) => n.span,
            Self::String(n) => n.span,
            Self::Bytes(n) => n.span,
            Self::Interpolation(n) => n.span,
            Self::List(n) => n.span,
            Self::Struct(n) => n.span,
            Self::Comprehension(n) => n.span,
            Self::Paren { span, .. }
            | Self::Selector { span, .. }
            | Self::Index { span, .. }
            | Self::Slice { span, .. }
            | Self::Call { span, .. }
            | Self::Unary { span, .. }
            | Self::Binary { span, .. }
            | Self::Postfix { span, .. }
            | Self::Alias { span, .. } => *span,
        }
    }
}

/// Contiguous typed arena storing all AST nodes, slices, interned strings, and byte literals.
#[derive(Clone, Debug, Default)]
pub struct AstArena {
    exprs: VecArena<ExprId, Expr>,
    stmts: VecArena<StmtId, Stmt>,
    decls: VecArena<DeclId, Decl>,
    fields: VecArena<FieldId, Field>,
    attrs: VecArena<AttrId, Attr>,
    import_specs: VecArena<ImportSpecId, ImportSpec>,
    import_decls: VecArena<ImportDeclId, ImportDecl>,
    comments: VecArena<CommentId, Comment>,
    field_labels: VecArena<FieldLabelId, FieldLabel>,
    interp_parts: VecArena<InterpPartId, InterpPart>,

    expr_items: VecArena<ExprItemId, ExprId>,
    stmt_items: VecArena<StmtItemId, StmtId>,
    decl_items: VecArena<DeclItemId, DeclId>,
    attr_items: VecArena<AttrItemId, AttrId>,
    import_spec_items: VecArena<ImportSpecItemId, ImportSpecId>,
    import_decl_items: VecArena<ImportDeclItemId, ImportDeclId>,

    interner: FxInterner,
    bytes_slab: Vec<u8>,
}

impl AstArena {
    /// Creates an empty [`AstArena`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an [`AstArena`] pre-sized for a source file of approximately `src_bytes` bytes.
    #[must_use]
    pub fn with_source_hint(src_bytes: usize) -> Self {
        let est_nodes = (src_bytes / 16).max(16);
        Self {
            exprs: VecArena::with_capacity(est_nodes),
            stmts: VecArena::with_capacity(est_nodes / 8),
            decls: VecArena::with_capacity(est_nodes / 2),
            fields: VecArena::with_capacity(est_nodes / 2),
            attrs: VecArena::with_capacity(16),
            import_specs: VecArena::with_capacity(16),
            import_decls: VecArena::with_capacity(4),
            comments: VecArena::with_capacity(est_nodes / 4),
            field_labels: VecArena::with_capacity(est_nodes / 2),
            interp_parts: VecArena::with_capacity(16),
            expr_items: VecArena::with_capacity(est_nodes / 2),
            stmt_items: VecArena::with_capacity(est_nodes / 8),
            decl_items: VecArena::with_capacity(est_nodes / 2),
            attr_items: VecArena::with_capacity(16),
            import_spec_items: VecArena::with_capacity(16),
            import_decl_items: VecArena::with_capacity(4),
            interner: FxInterner::with_capacity(est_nodes.max(32)),
            bytes_slab: Vec::new(),
        }
    }

    // String & byte storage

    #[inline]
    /// Interns.
    pub fn intern(&mut self, s: &str) -> StrId {
        self.interner.intern_str(s)
    }

    #[inline]
    #[must_use]
    /// Returns the str.
    pub fn str(&self, id: StrId) -> &str {
        self.interner.resolve_str(id)
    }

    #[inline]
    #[must_use]
    /// Returns the interner.
    pub fn interner(&self) -> &FxInterner {
        &self.interner
    }

    #[inline]
    /// Returns the interner mut.
    pub fn interner_mut(&mut self) -> &mut FxInterner {
        &mut self.interner
    }

    /// Allocates bytes.
    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    pub fn alloc_bytes(&mut self, data: &[u8]) -> ByteSpan {
        if data.is_empty() {
            return ByteSpan::EMPTY;
        }
        let start = u32::try_from(self.bytes_slab.len()).expect("AstArena bytes slab > 4 GiB");
        let len = u32::try_from(data.len()).expect("AstArena byte literal > 4 GiB");
        self.bytes_slab.extend_from_slice(data);
        ByteSpan { start, len }
    }

    #[inline]
    #[must_use]
    /// Returns the bytes.
    pub fn bytes(&self, span: ByteSpan) -> &[u8] {
        if span.is_empty() {
            return &[];
        }
        let s = span.start as usize;
        &self.bytes_slab[s..s + span.len as usize]
    }

    // Single-node allocators & accessors

    #[inline]
    /// Allocates expr.
    pub fn alloc_expr(&mut self, expr: Expr) -> ExprId {
        self.exprs.alloc(expr)
    }

    #[inline]
    #[must_use]
    /// Returns the expr.
    pub fn expr(&self, id: ExprId) -> &Expr {
        self.exprs.get(id)
    }

    #[inline]
    #[must_use]
    /// Returns the expr count.
    pub fn expr_count(&self) -> usize {
        self.exprs.len()
    }

    #[inline]
    /// Allocates stmt.
    pub fn alloc_stmt(&mut self, stmt: Stmt) -> StmtId {
        self.stmts.alloc(stmt)
    }

    #[inline]
    #[must_use]
    /// Returns the stmt.
    pub fn stmt(&self, id: StmtId) -> &Stmt {
        self.stmts.get(id)
    }

    #[inline]
    #[must_use]
    /// Returns the stmt count.
    pub fn stmt_count(&self) -> usize {
        self.stmts.len()
    }

    #[inline]
    /// Allocates decl.
    pub fn alloc_decl(&mut self, decl: Decl) -> DeclId {
        self.decls.alloc(decl)
    }

    #[inline]
    #[must_use]
    /// Returns the decl.
    pub fn decl(&self, id: DeclId) -> &Decl {
        self.decls.get(id)
    }

    #[inline]
    #[must_use]
    /// Returns the decl count.
    pub fn decl_count(&self) -> usize {
        self.decls.len()
    }

    #[inline]
    /// Allocates field.
    pub fn alloc_field(&mut self, field: Field) -> FieldId {
        self.fields.alloc(field)
    }

    #[inline]
    #[must_use]
    /// Returns the field.
    pub fn field(&self, id: FieldId) -> &Field {
        self.fields.get(id)
    }

    #[inline]
    #[must_use]
    /// Returns the field count.
    pub fn field_count(&self) -> usize {
        self.fields.len()
    }

    #[inline]
    /// Allocates attr.
    pub fn alloc_attr(&mut self, attr: Attr) -> AttrId {
        self.attrs.alloc(attr)
    }

    #[inline]
    #[must_use]
    /// Returns the attr.
    pub fn attr(&self, id: AttrId) -> &Attr {
        self.attrs.get(id)
    }

    #[inline]
    /// Allocates import spec.
    pub fn alloc_import_spec(&mut self, spec: ImportSpec) -> ImportSpecId {
        self.import_specs.alloc(spec)
    }

    #[inline]
    #[must_use]
    /// Returns the import spec.
    pub fn import_spec(&self, id: ImportSpecId) -> &ImportSpec {
        self.import_specs.get(id)
    }

    #[inline]
    /// Allocates import decl.
    pub fn alloc_import_decl(&mut self, decl: ImportDecl) -> ImportDeclId {
        self.import_decls.alloc(decl)
    }

    #[inline]
    #[must_use]
    /// Returns the import decl.
    pub fn import_decl(&self, id: ImportDeclId) -> &ImportDecl {
        self.import_decls.get(id)
    }

    #[inline]
    /// Allocates comment.
    pub fn alloc_comment(&mut self, comment: Comment) -> CommentId {
        self.comments.alloc(comment)
    }

    #[inline]
    #[must_use]
    /// Returns the comment.
    pub fn comment(&self, id: CommentId) -> &Comment {
        self.comments.get(id)
    }

    // Slice allocators & accessors

    #[inline]
    /// Allocates expr list.
    pub fn alloc_expr_list<I: IntoIterator<Item = ExprId>>(
        &mut self,
        iter: I,
    ) -> IdxRange<ExprItemId> {
        self.expr_items.alloc_slice(iter)
    }

    #[inline]
    #[must_use]
    /// Returns the expr list.
    pub fn expr_list(&self, range: IdxRange<ExprItemId>) -> &[ExprId] {
        self.expr_items.get_slice(range)
    }

    #[inline]
    /// Allocates stmt list.
    pub fn alloc_stmt_list<I: IntoIterator<Item = StmtId>>(
        &mut self,
        iter: I,
    ) -> IdxRange<StmtItemId> {
        self.stmt_items.alloc_slice(iter)
    }

    #[inline]
    #[must_use]
    /// Returns the stmt list.
    pub fn stmt_list(&self, range: IdxRange<StmtItemId>) -> &[StmtId] {
        self.stmt_items.get_slice(range)
    }

    #[inline]
    /// Allocates decl list.
    pub fn alloc_decl_list<I: IntoIterator<Item = DeclId>>(
        &mut self,
        iter: I,
    ) -> IdxRange<DeclItemId> {
        self.decl_items.alloc_slice(iter)
    }

    #[inline]
    #[must_use]
    /// Returns the decl list.
    pub fn decl_list(&self, range: IdxRange<DeclItemId>) -> &[DeclId] {
        self.decl_items.get_slice(range)
    }

    #[inline]
    /// Allocates attr list.
    pub fn alloc_attr_list<I: IntoIterator<Item = AttrId>>(
        &mut self,
        iter: I,
    ) -> IdxRange<AttrItemId> {
        self.attr_items.alloc_slice(iter)
    }

    #[inline]
    #[must_use]
    /// Returns the attr list.
    pub fn attr_list(&self, range: IdxRange<AttrItemId>) -> &[AttrId] {
        self.attr_items.get_slice(range)
    }

    #[inline]
    /// Allocates import specs.
    pub fn alloc_import_specs<I: IntoIterator<Item = ImportSpecId>>(
        &mut self,
        iter: I,
    ) -> IdxRange<ImportSpecItemId> {
        self.import_spec_items.alloc_slice(iter)
    }

    #[inline]
    #[must_use]
    /// Returns the import specs.
    pub fn import_specs(&self, range: IdxRange<ImportSpecItemId>) -> &[ImportSpecId] {
        self.import_spec_items.get_slice(range)
    }

    #[inline]
    /// Allocates import decls.
    pub fn alloc_import_decls<I: IntoIterator<Item = ImportDeclId>>(
        &mut self,
        iter: I,
    ) -> IdxRange<ImportDeclItemId> {
        self.import_decl_items.alloc_slice(iter)
    }

    #[inline]
    #[must_use]
    /// Returns the import decls.
    pub fn import_decls(&self, range: IdxRange<ImportDeclItemId>) -> &[ImportDeclId] {
        self.import_decl_items.get_slice(range)
    }

    #[inline]
    /// Allocates field labels.
    pub fn alloc_field_labels<I: IntoIterator<Item = FieldLabel>>(
        &mut self,
        iter: I,
    ) -> IdxRange<FieldLabelId> {
        self.field_labels.alloc_slice(iter)
    }

    #[inline]
    #[must_use]
    /// Returns the field labels.
    pub fn field_labels(&self, range: IdxRange<FieldLabelId>) -> &[FieldLabel] {
        self.field_labels.get_slice(range)
    }

    #[inline]
    /// Allocates interp parts.
    pub fn alloc_interp_parts<I: IntoIterator<Item = InterpPart>>(
        &mut self,
        iter: I,
    ) -> IdxRange<InterpPartId> {
        self.interp_parts.alloc_slice(iter)
    }

    #[inline]
    #[must_use]
    /// Returns the interp parts.
    pub fn interp_parts(&self, range: IdxRange<InterpPartId>) -> &[InterpPart] {
        self.interp_parts.get_slice(range)
    }

    #[inline]
    /// Allocates comments.
    pub fn alloc_comments<I: IntoIterator<Item = Comment>>(
        &mut self,
        iter: I,
    ) -> IdxRange<CommentId> {
        self.comments.alloc_slice(iter)
    }

    #[inline]
    #[must_use]
    /// Returns the comments.
    pub fn comments(&self, range: IdxRange<CommentId>) -> &[Comment] {
        self.comments.get_slice(range)
    }
}

macro_rules! impl_arena_for_ast {
    ($id:ty, $node:ty, $field:ident) => {
        impl Arena<$id, $node> for AstArena {
            #[inline]
            fn alloc(&mut self, value: $node) -> $id {
                self.$field.alloc(value)
            }
            #[inline]
            fn get(&self, id: $id) -> &$node {
                self.$field.get(id)
            }
            #[inline]
            fn get_mut(&mut self, id: $id) -> &mut $node {
                self.$field.get_mut(id)
            }
            #[inline]
            fn try_get(&self, id: $id) -> Option<&$node> {
                self.$field.try_get(id)
            }
            #[inline]
            fn try_get_mut(&mut self, id: $id) -> Option<&mut $node> {
                self.$field.try_get_mut(id)
            }
            #[inline]
            fn len(&self) -> usize {
                self.$field.len()
            }
            #[inline]
            fn clear(&mut self) {
                self.$field.clear();
            }
        }

        impl Index<$id> for AstArena {
            type Output = $node;

            #[inline]
            fn index(&self, id: $id) -> &Self::Output {
                self.$field.get(id)
            }
        }
    };
}

impl_arena_for_ast!(ExprId, Expr, exprs);
impl_arena_for_ast!(StmtId, Stmt, stmts);
impl_arena_for_ast!(DeclId, Decl, decls);
impl_arena_for_ast!(FieldId, Field, fields);
impl_arena_for_ast!(AttrId, Attr, attrs);
impl_arena_for_ast!(ImportSpecId, ImportSpec, import_specs);
impl_arena_for_ast!(ImportDeclId, ImportDecl, import_decls);
impl_arena_for_ast!(CommentId, Comment, comments);
