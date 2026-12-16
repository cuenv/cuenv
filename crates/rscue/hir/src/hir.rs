//! Arena-allocated High-level Intermediate Representation (HIR) for CUE.
//!
//! All HIR nodes live in typed [`VecArena`]s addressed by compact `u32` handles
//! (`HirExprId`, `HirStructId`, `HirFieldId`, etc.) with contiguous [`IdxRange`]
//! slices, package-scoped [`LabelId`]s, pre-resolved [`ResolvedRef`]s, and
//! eagerly decoded literals/numbers.

use std::ops::{Index, IndexMut};
use std::sync::Arc;

use rscue_core::{
    Arena, Attr as CoreAttr, AttrTarget, BoundOp, CueFloat, CueInt, FileId, FxInterner, IdxRange,
    Interner, LabelId, PkgId, SliceArena, Span, Spanned, StrId, VecArena, define_idx,
};
use rscue_parser::{FallbackKind, FieldConstraint};

// ============================================================================
// Typed Arena Indices
// ============================================================================

define_idx! {
    /// Typed index into [`HirArena`] for a [`HirExpr`] node.
    pub struct HirExprId;
}
define_idx! {
    /// Typed index into [`HirArena`] for a [`HirStruct`] node.
    pub struct HirStructId;
}
define_idx! {
    /// Typed index into [`HirArena`] for a [`HirField`] node.
    pub struct HirFieldId;
}
define_idx! {
    /// Typed index into [`HirArena`] for a [`HirFieldConjunct`] node.
    pub struct HirFieldConjunctId;
}
define_idx! {
    /// Typed index into [`HirArena`] for a [`HirDynamicField`] node.
    pub struct HirDynamicFieldId;
}
define_idx! {
    /// Typed index into [`HirArena`] for a [`HirDecl`] node.
    pub struct HirDeclId;
}
define_idx! {
    /// Typed index into [`HirArena`] for a comprehension [`HirClause`] node.
    pub struct HirClauseId;
}
define_idx! {
    /// Typed index into [`HirArena`] for a [`HirComprehension`] node.
    pub struct HirComprehensionId;
}
define_idx! {
    /// Typed index into [`HirArena`] for a [`HirPattern`] node.
    pub struct HirPatternId;
}
define_idx! {
    /// Typed index into [`HirArena`] for a [`HirEllipsis`] node.
    pub struct HirEllipsisId;
}
define_idx! {
    /// Typed index into [`HirArena`] for a [`HirLet`] binding node.
    pub struct HirLetId;
}
define_idx! {
    /// Typed index into [`HirArena`] for a [`HirAlias`] binding node.
    pub struct HirAliasId;
}
define_idx! {
    /// Typed index into [`HirArena`] for a [`HirAttr`] node.
    pub struct HirAttrId;
}
define_idx! {
    /// Typed index into [`HirArena`] for an [`ImportRef`] entry.
    pub struct HirImportId;
}
define_idx! {
    /// Typed index into [`HirArena`] for a [`HirModule`] (compiled source file).
    pub struct HirModuleId;
}
define_idx! {
    /// Typed index into [`HirArena`] for a [`HirPackage`] (multi-file compiled package).
    pub struct HirPackageId;
}
define_idx! {
    /// Typed index into [`HirArena`] for a [`HirInterpPart`] segment.
    pub struct HirInterpPartId;
}
define_idx! {
    /// Typed index into [`HirArena`] for a [`HirDisjunctionArm`] entry.
    pub struct HirDisjunctionArmId;
}

// Indirect contiguous item slice indices (preventing allocation interleaving during nesting).

define_idx! {
    /// Indirect item index for contiguous [`HirExprId`] slices in [`HirArena`].
    pub struct HirExprItemId;
}
define_idx! {
    /// Indirect item index for contiguous [`HirDeclId`] slices in [`HirArena`].
    pub struct HirDeclItemId;
}
define_idx! {
    /// Indirect item index for contiguous [`HirFieldId`] slices in [`HirArena`].
    pub struct HirFieldItemId;
}
define_idx! {
    /// Indirect item index for contiguous [`HirDynamicFieldId`] slices in [`HirArena`].
    pub struct HirDynamicFieldItemId;
}
define_idx! {
    /// Indirect item index for contiguous [`HirClauseId`] slices in [`HirArena`].
    pub struct HirClauseItemId;
}
define_idx! {
    /// Indirect item index for contiguous [`HirComprehensionId`] slices in [`HirArena`].
    pub struct HirComprehensionItemId;
}
define_idx! {
    /// Indirect item index for contiguous [`HirPatternId`] slices in [`HirArena`].
    pub struct HirPatternItemId;
}
define_idx! {
    /// Indirect item index for contiguous [`HirEllipsisId`] slices in [`HirArena`].
    pub struct HirEllipsisItemId;
}
define_idx! {
    /// Indirect item index for contiguous [`HirLetId`] slices in [`HirArena`].
    pub struct HirLetItemId;
}
define_idx! {
    /// Indirect item index for contiguous [`HirAliasId`] slices in [`HirArena`].
    pub struct HirAliasItemId;
}
define_idx! {
    /// Indirect item index for contiguous [`HirAttrId`] slices in [`HirArena`].
    pub struct HirAttrItemId;
}
define_idx! {
    /// Indirect item index for contiguous [`HirModuleId`] slices in [`HirArena`].
    pub struct HirModuleItemId;
}

// ============================================================================
// Byte Slab Span
// ============================================================================

/// Half-open byte slice `[start, start + len)` stored in [`HirArena`]'s decoded byte slab.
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

// ============================================================================
// Universe & Pre-Resolved References
// ============================================================================

/// Predeclared CUE universe symbols (including `__*` reserved equivalents).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum UniverseSymbol {
    /// The innermost struct, list or package, named by self or __self.
    SelfValue,
    /// `_`
    Top,
    /// `null`
    Null,
    /// `true`
    True,
    /// `false`
    False,
    /// `bool` / `__bool`
    Bool,
    /// `int` / `__int`
    Int,
    /// `float` / `__float`
    Float,
    /// `number` / `__number`
    Number,
    /// `string` / `__string`
    String,
    /// `bytes` / `__bytes`
    Bytes,
    /// `rune` / `__rune`
    Rune,
    /// `uint` / `__uint`
    Uint,
    /// `uint8` / `__uint8`
    Uint8,
    /// `uint16` / `__uint16`
    Uint16,
    /// `uint32` / `__uint32`
    Uint32,
    /// `uint64` / `__uint64`
    Uint64,
    /// `uint128` / `__uint128`
    Uint128,
    /// `int8` / `__int8`
    Int8,
    /// `int16` / `__int16`
    Int16,
    /// `int32` / `__int32`
    Int32,
    /// `int64` / `__int64`
    Int64,
    /// `int128` / `__int128`
    Int128,
    /// `float32` / `__float32`
    Float32,
    /// `float64` / `__float64`
    Float64,
    /// `len` / `__len`
    Len,
    /// `close` / `__close`
    Close,
    /// `matchN` / `__matchN`
    MatchN,
    /// `and` / `__and`
    And,
    /// `or` / `__or`
    Or,
    /// `div` / `__div`
    Div,
    /// `mod` / `__mod`
    Mod,
    /// `quo` / `__quo`
    Quo,
    /// `rem` / `__rem`
    Rem,
    /// `error` / `__error`
    Error,
}

impl UniverseSymbol {
    /// Looks up a CUE predeclared universe identifier (including `__*` reserved equivalents).
    #[inline]
    #[must_use]
    pub fn lookup(name: &str) -> Option<Self> {
        match name {
            "self" | "__self" => Some(Self::SelfValue),
            "_" => Some(Self::Top),
            "null" => Some(Self::Null),
            "true" => Some(Self::True),
            "false" => Some(Self::False),
            "bool" | "__bool" => Some(Self::Bool),
            "int" | "__int" => Some(Self::Int),
            "float" | "__float" => Some(Self::Float),
            "number" | "__number" => Some(Self::Number),
            "string" | "__string" => Some(Self::String),
            "bytes" | "__bytes" => Some(Self::Bytes),
            "rune" | "__rune" => Some(Self::Rune),
            "uint" | "__uint" => Some(Self::Uint),
            "uint8" | "__uint8" => Some(Self::Uint8),
            "uint16" | "__uint16" => Some(Self::Uint16),
            "uint32" | "__uint32" => Some(Self::Uint32),
            "uint64" | "__uint64" => Some(Self::Uint64),
            "uint128" | "__uint128" => Some(Self::Uint128),
            "int8" | "__int8" => Some(Self::Int8),
            "int16" | "__int16" => Some(Self::Int16),
            "int32" | "__int32" => Some(Self::Int32),
            "int64" | "__int64" => Some(Self::Int64),
            "int128" | "__int128" => Some(Self::Int128),
            "float32" | "__float32" => Some(Self::Float32),
            "float64" | "__float64" => Some(Self::Float64),
            "len" | "__len" => Some(Self::Len),
            "matchN" | "__matchN" => Some(Self::MatchN),
            "close" | "__close" => Some(Self::Close),
            "and" | "__and" => Some(Self::And),
            "or" | "__or" => Some(Self::Or),
            "div" | "__div" => Some(Self::Div),
            "mod" | "__mod" => Some(Self::Mod),
            "quo" | "__quo" => Some(Self::Quo),
            "rem" | "__rem" => Some(Self::Rem),
            "error" | "__error" => Some(Self::Error),
            _ => None,
        }
    }

    /// Returns the canonical non-underscored CUE name for this universe symbol.
    #[inline]
    #[must_use]
    pub const fn canonical_name(self) -> &'static str {
        match self {
            Self::SelfValue => "self",
            Self::Top => "_",
            Self::Null => "null",
            Self::True => "true",
            Self::False => "false",
            Self::Bool => "bool",
            Self::Int => "int",
            Self::Float => "float",
            Self::Number => "number",
            Self::String => "string",
            Self::Bytes => "bytes",
            Self::Rune => "rune",
            Self::Uint => "uint",
            Self::Uint8 => "uint8",
            Self::Uint16 => "uint16",
            Self::Uint32 => "uint32",
            Self::Uint64 => "uint64",
            Self::Uint128 => "uint128",
            Self::Int8 => "int8",
            Self::Int16 => "int16",
            Self::Int32 => "int32",
            Self::Int64 => "int64",
            Self::Int128 => "int128",
            Self::Float32 => "float32",
            Self::Float64 => "float64",
            Self::Len => "len",
            Self::MatchN => "matchN",
            Self::Close => "close",
            Self::And => "and",
            Self::Or => "or",
            Self::Div => "div",
            Self::Mod => "mod",
            Self::Quo => "quo",
            Self::Rem => "rem",
            Self::Error => "error",
        }
    }
}

/// Pre-resolved identifier target produced by [`crate::ScopeResolver`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum ResolvedRef {
    /// Lexical or package-scoped field reference (`depth == 0` is innermost block).
    Field {
        /// The depth.
        depth: u16,
        /// The label.
        label: LabelId,
    },
    /// Local `let` or comprehension (`for`/`let`/`try`) binding at `depth` and `slot`.
    Let {
        /// The depth.
        depth: u16,
        /// The slot.
        slot: u32,
    },
    /// Field, label, dynamic, pattern, or postfix (`~X` / `~(K, V)`) alias at `depth` and `slot`.
    Alias {
        /// The depth.
        depth: u16,
        /// The slot.
        slot: u32,
    },
    /// File-scoped imported package reference (`HirImportId(import_id)`).
    Import {
        /// The import id.
        import_id: u32,
    },
    /// Predeclared universe symbol.
    Universe(UniverseSymbol),
}

// ============================================================================
// Imports & Attributes
// ============================================================================

/// File-scoped import entry registered during HIR compilation.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct ImportRef {
    /// The file id.
    pub file_id: FileId,
    /// The alias or pkg name.
    pub alias_or_pkg_name: StrId,
    /// The import path.
    pub import_path: StrId,
    /// The pkg qualifier.
    pub pkg_qualifier: Option<StrId>,
    /// The raw path.
    pub raw_path: StrId,
    /// The span.
    pub span: Span,
}

/// Compiled CUE attribute (`@name(body)`), preserving `raw` text for deduplication.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct HirAttr {
    /// The name.
    pub name: StrId,
    /// The body.
    pub body: StrId,
    /// The raw.
    pub raw: StrId,
    /// The target.
    pub target: AttrTarget,
    /// The span.
    pub span: Span,
}

impl HirAttr {
    /// Returns the raw attribute string used as the CUE spec deduplication key.
    #[inline]
    #[must_use]
    pub fn dedup_key<'a>(&self, arena: &'a HirArena) -> &'a str {
        arena.str(self.raw)
    }

    /// Materializes a [`rscue_core::Attr`] for [`rscue_core::ValueView`] / export.
    #[must_use]
    pub fn to_core_attr(&self, arena: &HirArena) -> CoreAttr {
        CoreAttr::new(
            arena.str(self.name),
            arena.str(self.body),
            arena.str(self.raw),
        )
        .with_target(self.target)
        .with_span(self.span)
    }
}

impl Spanned for HirAttr {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

// ============================================================================
// Bindings, Expressions, Disjunctions, Interpolations
// ============================================================================

/// A variable/alias binding with its interned label, frame slot, and source span.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct HirBinding {
    /// The label.
    pub label: LabelId,
    /// Slot index inside the introducing scope frame (`u32::MAX` for blank `_`).
    pub slot: u32,
    /// The span.
    pub span: Span,
}

impl HirBinding {
    /// Returns `true` if this binding is the blank identifier `_` (does not bind in scope).
    #[inline]
    #[must_use]
    pub const fn is_blank(self) -> bool {
        self.slot == u32::MAX
    }
}

impl Spanned for HirBinding {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Unary arithmetic/boolean operators (`+`, `-`, `!`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum HirUnaryOp {
    /// The plus variant.
    Plus,
    /// The neg variant.
    Neg,
    /// The not variant.
    Not,
}

/// Binary operators (excluding `|`, which lowers to [`HirExpr::Disjunction`]).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum HirBinaryOp {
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

/// Segment inside a pre-decoded [`HirExpr::Interpolate`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum HirInterpPart {
    /// The str variant.
    Str {
        /// The value.
        value: StrId,
        /// The span.
        span: Span,
    },
    /// The bytes variant.
    Bytes {
        /// The value.
        value: ByteSpan,
        /// The span.
        span: Span,
    },
    /// The expr variant.
    Expr {
        /// The expr.
        expr: HirExprId,
        /// The span.
        span: Span,
    },
}

impl Spanned for HirInterpPart {
    #[inline]
    fn span(&self) -> Span {
        match *self {
            Self::Str { span, .. } | Self::Bytes { span, .. } | Self::Expr { span, .. } => span,
        }
    }
}

/// Single arm of a flattened disjunction (`a | *b | c`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct HirDisjunctionArm {
    /// The is default.
    pub is_default: bool,
    /// The expr.
    pub expr: HirExprId,
    /// The span.
    pub span: Span,
}

impl Spanned for HirDisjunctionArm {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Trailing ellipsis in a list literal (`...` or `...T`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct HirListEllipsis {
    /// The ty.
    pub ty: Option<HirExprId>,
    /// The span.
    pub span: Span,
}

impl Spanned for HirListEllipsis {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Lowered CUE expression node stored in [`HirArena`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HirExpr {
    /// Pre-resolved identifier reference (`Field`, `Let`, `Alias`, `Import`, or `Universe`).
    Ref {
        /// The reference.
        reference: ResolvedRef,
        /// The span.
        span: Span,
    },
    /// Unresolved identifier produced only when `CompilerConfig::permissive_unresolved` is enabled.
    Unresolved {
        /// The name.
        name: StrId,
        /// The span.
        span: Span,
    },
    /// Explicit bottom literal `_|_`.
    Bottom(Span),
    /// `null` literal.
    Null(Span),
    /// Boolean literal `true` or `false`.
    Bool {
        /// The value.
        value: bool,
        /// The span.
        span: Span,
    },
    /// Eagerly parsed CUE integer constant (`CueInt`).
    Int {
        /// The value.
        value: CueInt,
        /// The span.
        span: Span,
    },
    /// Eagerly parsed arbitrary-precision decimal float constant (`CueFloat`).
    Float {
        /// The value.
        value: CueFloat,
        /// The span.
        span: Span,
    },
    /// Eagerly unquoted/dedented UTF-8 string constant.
    String {
        /// The value.
        value: StrId,
        /// The span.
        span: Span,
    },
    /// Eagerly unquoted/dedented byte sequence stored in [`HirArena`].
    Bytes {
        /// The value.
        value: ByteSpan,
        /// The span.
        span: Span,
    },
    /// Pre-decoded string or bytes interpolation.
    Interpolate {
        /// The is bytes.
        is_bytes: bool,
        /// The parts.
        parts: IdxRange<HirInterpPartId>,
        /// The span.
        span: Span,
    },
    /// List literal (`[a, b]`, `[a, ...T]`, `#[a, b]`, including list comprehensions).
    List {
        /// The elems.
        elems: IdxRange<HirExprItemId>,
        /// The ellipsis.
        ellipsis: Option<HirListEllipsis>,
        /// The closed hash.
        closed_hash: bool,
        /// The span.
        span: Span,
    },
    /// Struct literal or desugared shorthand nested struct.
    Struct {
        /// The struct id.
        struct_id: HirStructId,
        /// The span.
        span: Span,
    },
    /// Comprehension expression (`for`/`if`/`let`/`try` ... `{ ... }`).
    Comprehension {
        /// The comp id.
        comp_id: HirComprehensionId,
        /// The span.
        span: Span,
    },
    /// Static selector (`base.field`, `base.#Def`, `base._hidden`, `base."quoted"`).
    Selector {
        /// The base.
        base: HirExprId,
        /// The label.
        label: LabelId,
        /// The span.
        span: Span,
    },
    /// Index expression (`base[index]`).
    Index {
        /// The base.
        base: HirExprId,
        /// The index.
        index: HirExprId,
        /// The span.
        span: Span,
    },
    /// Slice expression (`base[low:high]`).
    Slice {
        /// The base.
        base: HirExprId,
        /// The low.
        low: Option<HirExprId>,
        /// The high.
        high: Option<HirExprId>,
        /// The span.
        span: Span,
    },
    /// Function/builtin call (`func(args...)`).
    Call {
        /// The func.
        func: HirExprId,
        /// The args.
        args: IdxRange<HirExprItemId>,
        /// The ellipsis.
        ellipsis: Option<Span>,
        /// The span.
        span: Span,
    },
    /// Unary `+`, `-`, or `!`.
    Unary {
        /// The op.
        op: HirUnaryOp,
        /// The expr.
        expr: HirExprId,
        /// The span.
        span: Span,
    },
    /// Unary bound constraint (`!=`, `<`, `<=`, `>`, `>=`, `=~`, `!~`).
    Bound {
        /// The op.
        op: BoundOp,
        /// The expr.
        expr: HirExprId,
        /// The span.
        span: Span,
    },
    /// Binary expression (`&`, `&&`, `||`, comparisons, `+`, `-`, `*`, `/`).
    Binary {
        /// The op.
        op: HirBinaryOp,
        /// The lhs.
        lhs: HirExprId,
        /// The rhs.
        rhs: HirExprId,
        /// The span.
        span: Span,
    },
    /// Flattened disjunction (`a | *b | c`).
    Disjunction {
        /// The arms.
        arms: IdxRange<HirDisjunctionArmId>,
        /// The has defaults.
        has_defaults: bool,
        /// The span.
        span: Span,
    },
    /// Postfix explicit open ellipsis (`expr...`).
    PostfixOpen {
        /// The expr.
        expr: HirExprId,
        /// The span.
        span: Span,
    },
    /// Postfix optional reference (`expr?`, e.g. `a?`, `x.y?`, `l[0]?`).
    PostfixOptional {
        /// The expr.
        expr: HirExprId,
        /// The span.
        span: Span,
    },
    /// Value alias wrapper (`foo: X=expr`), binding `alias` in an inner frame around `expr`.
    ValueAlias {
        /// The alias.
        alias: HirBinding,
        /// The expr.
        expr: HirExprId,
        /// The span.
        span: Span,
    },
    /// Placeholder produced from syntax or semantic error recovery.
    Error(Span),
}

impl Spanned for HirExpr {
    #[inline]
    fn span(&self) -> Span {
        match *self {
            Self::Ref { span, .. }
            | Self::Unresolved { span, .. }
            | Self::Bottom(span)
            | Self::Null(span)
            | Self::Bool { span, .. }
            | Self::Int { span, .. }
            | Self::Float { span, .. }
            | Self::String { span, .. }
            | Self::Bytes { span, .. }
            | Self::Interpolate { span, .. }
            | Self::List { span, .. }
            | Self::Struct { span, .. }
            | Self::Comprehension { span, .. }
            | Self::Selector { span, .. }
            | Self::Index { span, .. }
            | Self::Slice { span, .. }
            | Self::Call { span, .. }
            | Self::Unary { span, .. }
            | Self::Bound { span, .. }
            | Self::Binary { span, .. }
            | Self::Disjunction { span, .. }
            | Self::PostfixOpen { span, .. }
            | Self::PostfixOptional { span, .. }
            | Self::ValueAlias { span, .. }
            | Self::Error(span) => span,
        }
    }
}

// ============================================================================
// Structs, Fields, Patterns, Aliases, Lets, Comprehensions
// ============================================================================

/// A single field declaration/conjunct attached to a [`HirField`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct HirFieldConjunct {
    /// The value.
    pub value: HirExprId,
    /// The constraint.
    pub constraint: FieldConstraint,
    /// The attrs.
    pub attrs: IdxRange<HirAttrItemId>,
    /// The module.
    pub module: Option<HirModuleId>,
    /// The span.
    pub span: Span,
}

impl Spanned for HirFieldConjunct {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Merged concrete field entry for a single [`LabelId`] inside a [`HirStruct`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HirField {
    /// The label.
    pub label: LabelId,
    /// `true` if at least one conjunct used an identifier label (binding in lexical scope).
    pub binds_in_scope: bool,
    /// Combined field constraint (`Required` > `None` > `Optional`).
    pub constraint: FieldConstraint,
    /// All conjuncts declared for this label (in source / file order).
    pub conjuncts: IdxRange<HirFieldConjunctId>,
    /// Deduplicated attributes across all conjuncts (preserving declaration order).
    pub attrs: IdxRange<HirAttrItemId>,
    /// The span.
    pub span: Span,
}

impl Spanned for HirField {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Dynamic `(expr): val` or interpolated `"\(k)": val` field inside a [`HirStruct`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HirDynamicField {
    /// The key.
    pub key: HirExprId,
    /// The value.
    pub value: HirExprId,
    /// The constraint.
    pub constraint: FieldConstraint,
    /// Optional key alias in the enclosing struct/package frame (`~(K, V)`).
    pub key_alias: Option<HirBinding>,
    /// Optional value alias in the enclosing struct/package frame (`~V`, `~(K, V)`, `X=(dyn)`).
    pub value_alias: Option<HirBinding>,
    /// The attrs.
    pub attrs: IdxRange<HirAttrItemId>,
    /// The module.
    pub module: Option<HirModuleId>,
    /// The span.
    pub span: Span,
}

impl Spanned for HirDynamicField {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Pattern constraint `[pat]: val` inside a [`HirStruct`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HirPattern {
    /// The pattern.
    pub pattern: HirExprId,
    /// The value.
    pub value: HirExprId,
    /// Matched key alias bound inside `value`'s pattern scope (`[X=pat]` or `~(K, V)`).
    pub key_alias: Option<HirBinding>,
    /// Matched value alias bound inside `value`'s pattern scope (`~V` or `~(K, V)`).
    pub value_alias: Option<HirBinding>,
    /// The attrs.
    pub attrs: IdxRange<HirAttrItemId>,
    /// The module.
    pub module: Option<HirModuleId>,
    /// The span.
    pub span: Span,
}

impl Spanned for HirPattern {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Ellipsis declaration (`...` or `...T`) inside a [`HirStruct`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct HirEllipsis {
    /// The ty.
    pub ty: Option<HirExprId>,
    /// The span.
    pub span: Span,
}

impl Spanned for HirEllipsis {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// `let x = expr` declaration inside a [`HirStruct`] or file top level.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct HirLet {
    /// The binding.
    pub binding: HirBinding,
    /// The value.
    pub value: HirExprId,
    /// The module.
    pub module: Option<HirModuleId>,
    /// The span.
    pub span: Span,
}

impl Spanned for HirLet {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Target referenced by a struct/file-level [`HirAlias`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum HirAliasTarget {
    /// Alias refers to the unified value of concrete field `label` in the enclosing struct.
    FieldValue {
        /// The label.
        label: LabelId,
    },
    /// Alias refers to the label string of concrete field `label` (`foo~(K, V)`).
    FieldLabel {
        /// The label.
        label: LabelId,
    },
    /// Alias refers to the value of dynamic/interpolated field `dyn_field`.
    DynamicValue {
        /// The dyn field.
        dyn_field: HirDynamicFieldId,
    },
    /// Alias refers to the computed label string of dynamic/interpolated field `dyn_field`.
    DynamicLabel {
        /// The dyn field.
        dyn_field: HirDynamicFieldId,
    },
}

/// Struct/file-level alias declaration (`X=label`, `label~X`, `label~(K, V)`, `(dyn)~X`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct HirAlias {
    /// The binding.
    pub binding: HirBinding,
    /// The target.
    pub target: HirAliasTarget,
    /// The module.
    pub module: Option<HirModuleId>,
    /// The span.
    pub span: Span,
}

impl Spanned for HirAlias {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Single clause inside a [`HirComprehension`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HirClause {
    /// The for variant.
    For {
        /// The key.
        key: Option<HirBinding>,
        /// The value.
        value: HirBinding,
        /// The source.
        source: HirExprId,
        /// The span.
        span: Span,
    },
    /// The if variant.
    If {
        /// The cond.
        cond: HirExprId,
        /// The span.
        span: Span,
    },
    /// The let variant.
    Let {
        /// The binding.
        binding: HirBinding,
        /// The value.
        value: HirExprId,
        /// The span.
        span: Span,
    },
    /// The try variant.
    Try {
        /// The binding.
        binding: Option<HirBinding>,
        /// The value.
        value: Option<HirExprId>,
        /// The span.
        span: Span,
    },
}

impl Spanned for HirClause {
    #[inline]
    fn span(&self) -> Span {
        match *self {
            Self::For { span, .. }
            | Self::If { span, .. }
            | Self::Let { span, .. }
            | Self::Try { span, .. } => span,
        }
    }
}

/// Fallback branch on a [`HirComprehension`] (`else`, `otherwise`, `fallback`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct HirFallback {
    /// The kind.
    pub kind: FallbackKind,
    /// The body.
    pub body: HirExprId,
    /// The span.
    pub span: Span,
}

impl Spanned for HirFallback {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Lowered struct or list comprehension.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HirComprehension {
    /// The clauses.
    pub clauses: IdxRange<HirClauseItemId>,
    /// The body.
    pub body: HirExprId,
    /// The fallback.
    pub fallback: Option<HirFallback>,
    /// The span.
    pub span: Span,
}

impl Spanned for HirComprehension {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// Source-ordered declaration inside a [`HirStruct`] or [`HirModule`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HirDecl {
    /// One concrete field declaration (pointing to both the merged [`HirField`] and this conjunct).
    Field {
        /// The field.
        field: HirFieldId,
        /// The conjunct.
        conjunct: HirFieldConjunctId,
    },
    /// The dynamic field variant.
    DynamicField(HirDynamicFieldId),
    /// The pattern variant.
    Pattern(HirPatternId),
    /// The ellipsis variant.
    Ellipsis(HirEllipsisId),
    /// The let variant.
    Let(HirLetId),
    /// The embedding variant.
    Embedding(HirExprId),
    /// The comprehension variant.
    Comprehension(HirComprehensionId),
    /// The attr variant.
    Attr(HirAttrId),
    /// The bad variant.
    Bad(Span),
}

/// Lowered CUE struct literal or package root struct.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HirStruct {
    /// Merged concrete fields indexed by unique [`LabelId`] in declaration order.
    pub fields: IdxRange<HirFieldItemId>,
    /// Dynamic (`(expr)`) and interpolated (`"\(k)"`) fields.
    pub dynamic_fields: IdxRange<HirDynamicFieldItemId>,
    /// Pattern constraints (`[pat]: val`).
    pub patterns: IdxRange<HirPatternItemId>,
    /// Ellipsis declarations (`...` and `...T`).
    pub ellipses: IdxRange<HirEllipsisItemId>,
    /// Local `let` bindings in this struct / package root.
    pub lets: IdxRange<HirLetItemId>,
    /// Struct/file-level aliases (`~X`, `~(K, V)`, `X=label`, `(dyn)~X`).
    pub aliases: IdxRange<HirAliasItemId>,
    /// Embedded expressions (`EmbeddingKind::Expr`).
    pub embeddings: IdxRange<HirExprItemId>,
    /// Embedded comprehensions (`EmbeddingKind::Comprehension`).
    pub comprehensions: IdxRange<HirComprehensionItemId>,
    /// Deduplicated struct-level attributes (`@attr(...)`).
    pub attrs: IdxRange<HirAttrItemId>,
    /// All declarations in original source order.
    pub decls: IdxRange<HirDeclItemId>,
    /// `true` if opened via `#{ ... }` closed-hash syntax.
    pub closed_hash: bool,
    /// `true` if the struct contains any `...` or `...T` ellipsis declaration.
    pub has_ellipsis: bool,
    /// The span.
    pub span: Span,
}

impl Spanned for HirStruct {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

// ============================================================================
// Modules (Files) & Packages
// ============================================================================

/// A single compiled CUE source file within a [`HirPackage`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HirModule {
    /// The file id.
    pub file_id: FileId,
    /// The pkg id.
    pub pkg_id: PkgId,
    /// The package name.
    pub package_name: Option<StrId>,
    /// File-level preamble attributes (`@extern(embed)`, `@if(...)`, etc.).
    pub attrs: IdxRange<HirAttrItemId>,
    /// File-scoped `import` declarations.
    pub imports: IdxRange<HirImportId>,
    /// Top-level declarations originating from this file.
    pub decls: IdxRange<HirDeclItemId>,
    /// The span.
    pub span: Span,
}

impl Spanned for HirModule {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

/// A compiled CUE package consisting of one or more [`HirModule`]s sharing a [`PkgId`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HirPackage {
    /// The pkg id.
    pub pkg_id: PkgId,
    /// The package name.
    pub package_name: Option<StrId>,
    /// Source files compiled into this package.
    pub modules: IdxRange<HirModuleItemId>,
    /// Deduplicated package/file-level attributes across all modules in the package.
    pub attrs: IdxRange<HirAttrItemId>,
    /// Unified package-level struct merging top-level fields across all files.
    pub root_struct: HirStructId,
    /// The span.
    pub span: Span,
}

impl Spanned for HirPackage {
    #[inline]
    fn span(&self) -> Span {
        self.span
    }
}

// ============================================================================
// HirArena
// ============================================================================

/// Shared immutable-during-evaluation HIR storage arrays.
#[derive(Clone, Debug, Default)]
struct HirArenaData {
    exprs: VecArena<HirExprId, HirExpr>,
    structs: VecArena<HirStructId, HirStruct>,
    fields: VecArena<HirFieldId, HirField>,
    field_conjuncts: VecArena<HirFieldConjunctId, HirFieldConjunct>,
    dynamic_fields: VecArena<HirDynamicFieldId, HirDynamicField>,
    decls: VecArena<HirDeclId, HirDecl>,
    clauses: VecArena<HirClauseId, HirClause>,
    comprehensions: VecArena<HirComprehensionId, HirComprehension>,
    patterns: VecArena<HirPatternId, HirPattern>,
    ellipses: VecArena<HirEllipsisId, HirEllipsis>,
    lets: VecArena<HirLetId, HirLet>,
    aliases: VecArena<HirAliasId, HirAlias>,
    attrs: VecArena<HirAttrId, HirAttr>,
    imports: VecArena<HirImportId, ImportRef>,
    modules: VecArena<HirModuleId, HirModule>,
    packages: VecArena<HirPackageId, HirPackage>,

    interp_parts: VecArena<HirInterpPartId, HirInterpPart>,
    disjunction_arms: VecArena<HirDisjunctionArmId, HirDisjunctionArm>,

    expr_items: VecArena<HirExprItemId, HirExprId>,
    decl_items: VecArena<HirDeclItemId, HirDeclId>,
    field_items: VecArena<HirFieldItemId, HirFieldId>,
    dynamic_field_items: VecArena<HirDynamicFieldItemId, HirDynamicFieldId>,
    clause_items: VecArena<HirClauseItemId, HirClauseId>,
    comprehension_items: VecArena<HirComprehensionItemId, HirComprehensionId>,
    pattern_items: VecArena<HirPatternItemId, HirPatternId>,
    ellipsis_items: VecArena<HirEllipsisItemId, HirEllipsisId>,
    let_items: VecArena<HirLetItemId, HirLetId>,
    alias_items: VecArena<HirAliasItemId, HirAliasId>,
    attr_items: VecArena<HirAttrItemId, HirAttrId>,
    module_items: VecArena<HirModuleItemId, HirModuleId>,

    bytes_slab: Vec<u8>,
}

/// Contiguous typed arena storing all HIR nodes, slices, interned strings/labels,
/// and eagerly decoded byte literals.
#[derive(Clone, Debug, Default)]
pub struct HirArena {
    uses_self: bool,
    uses_error: bool,
    data: Arc<HirArenaData>,
    interner: FxInterner,
}

impl HirArena {
    /// Creates an empty [`HirArena`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a [`HirArena`] pre-sized for approximately `src_bytes` of CUE source.
    #[must_use]
    pub fn with_capacity_hint(src_bytes: usize) -> Self {
        let est = (src_bytes / 16).max(16);
        Self {
            uses_self: false,
            uses_error: false,
            data: Arc::new(HirArenaData {
                exprs: VecArena::with_capacity(est),
                structs: VecArena::with_capacity(est / 4),
                fields: VecArena::with_capacity(est / 2),
                field_conjuncts: VecArena::with_capacity(est / 2),
                dynamic_fields: VecArena::with_capacity(16),
                decls: VecArena::with_capacity(est / 2),
                clauses: VecArena::with_capacity(est / 8),
                comprehensions: VecArena::with_capacity(est / 8),
                patterns: VecArena::with_capacity(16),
                ellipses: VecArena::with_capacity(16),
                lets: VecArena::with_capacity(16),
                aliases: VecArena::with_capacity(16),
                attrs: VecArena::with_capacity(16),
                imports: VecArena::with_capacity(16),
                modules: VecArena::with_capacity(4),
                packages: VecArena::with_capacity(2),
                interp_parts: VecArena::with_capacity(16),
                disjunction_arms: VecArena::with_capacity(16),
                expr_items: VecArena::with_capacity(est / 2),
                decl_items: VecArena::with_capacity(est / 2),
                field_items: VecArena::with_capacity(est / 2),
                dynamic_field_items: VecArena::with_capacity(16),
                clause_items: VecArena::with_capacity(est / 8),
                comprehension_items: VecArena::with_capacity(16),
                pattern_items: VecArena::with_capacity(16),
                ellipsis_items: VecArena::with_capacity(16),
                let_items: VecArena::with_capacity(16),
                alias_items: VecArena::with_capacity(16),
                attr_items: VecArena::with_capacity(16),
                module_items: VecArena::with_capacity(4),
                bytes_slab: Vec::new(),
            }),
            interner: FxInterner::with_capacity(est.max(32)),
        }
    }

    // String, label & byte slab helpers

    #[inline]
    /// Interns str.
    pub fn intern_str(&mut self, s: &str) -> StrId {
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
    /// Returns the label.
    pub fn label(&self, id: LabelId) -> &str {
        self.interner.resolve(id)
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
        let slab = &mut Arc::make_mut(&mut self.data).bytes_slab;
        let start = u32::try_from(slab.len()).expect("HirArena bytes slab > 4 GiB");
        let len = u32::try_from(data.len()).expect("HirArena byte literal > 4 GiB");
        slab.extend_from_slice(data);
        ByteSpan { start, len }
    }

    #[inline]
    #[must_use]
    /// Returns the bytes.
    pub fn bytes(&self, span: ByteSpan) -> &[u8] {
        if span.is_empty() {
            return &[];
        }
        let start = span.start as usize;
        &self.data.bytes_slab[start..start + span.len as usize]
    }

    // Single-node allocators & accessors

    #[inline]
    /// Allocates expr.
    pub fn alloc_expr(&mut self, expr: HirExpr) -> HirExprId {
        if let HirExpr::Ref {
            reference: ResolvedRef::Universe(symbol),
            ..
        } = &expr
        {
            self.uses_self |= *symbol == UniverseSymbol::SelfValue;
            self.uses_error |= *symbol == UniverseSymbol::Error;
        }
        Arc::make_mut(&mut self.data).exprs.alloc(expr)
    }

    /// Whether evaluation can require an enclosing list for a self reference.
    #[inline]
    #[must_use]
    pub fn uses_self(&self) -> bool {
        self.uses_self
    }

    /// Whether a failed disjunction can contain a custom error.
    #[inline]
    #[must_use]
    pub fn uses_error(&self) -> bool {
        self.uses_error
    }

    #[inline]
    #[must_use]
    /// Returns the expr.
    pub fn expr(&self, id: HirExprId) -> &HirExpr {
        self.data.exprs.get(id)
    }
    #[inline]
    #[must_use]
    /// Returns the expr count.
    pub fn expr_count(&self) -> usize {
        self.data.exprs.len()
    }

    #[inline]
    /// Allocates struct.
    pub fn alloc_struct(&mut self, st: HirStruct) -> HirStructId {
        Arc::make_mut(&mut self.data).structs.alloc(st)
    }
    #[inline]
    #[must_use]
    /// Returns the hir struct.
    pub fn hir_struct(&self, id: HirStructId) -> &HirStruct {
        self.data.structs.get(id)
    }
    #[inline]
    #[must_use]
    /// Returns the struct count.
    pub fn struct_count(&self) -> usize {
        self.data.structs.len()
    }

    #[inline]
    /// Allocates field.
    pub fn alloc_field(&mut self, field: HirField) -> HirFieldId {
        Arc::make_mut(&mut self.data).fields.alloc(field)
    }
    #[inline]
    #[must_use]
    /// Returns the field.
    pub fn field(&self, id: HirFieldId) -> &HirField {
        self.data.fields.get(id)
    }
    #[inline]
    #[must_use]
    /// Returns the field count.
    pub fn field_count(&self) -> usize {
        self.data.fields.len()
    }

    #[inline]
    /// Allocates field conjuncts.
    pub fn alloc_field_conjuncts<I: IntoIterator<Item = HirFieldConjunct>>(
        &mut self,
        iter: I,
    ) -> IdxRange<HirFieldConjunctId> {
        Arc::make_mut(&mut self.data)
            .field_conjuncts
            .alloc_slice(iter)
    }
    #[inline]
    #[must_use]
    /// Returns the field conjunct.
    pub fn field_conjunct(&self, id: HirFieldConjunctId) -> &HirFieldConjunct {
        self.data.field_conjuncts.get(id)
    }
    #[inline]
    #[must_use]
    /// Returns the field conjuncts.
    pub fn field_conjuncts(&self, range: IdxRange<HirFieldConjunctId>) -> &[HirFieldConjunct] {
        self.data.field_conjuncts.get_slice(range)
    }

    #[inline]
    /// Allocates dynamic field.
    pub fn alloc_dynamic_field(&mut self, df: HirDynamicField) -> HirDynamicFieldId {
        Arc::make_mut(&mut self.data).dynamic_fields.alloc(df)
    }
    #[inline]
    #[must_use]
    /// Returns the dynamic field.
    pub fn dynamic_field(&self, id: HirDynamicFieldId) -> &HirDynamicField {
        self.data.dynamic_fields.get(id)
    }
    #[inline]
    /// Returns the dynamic field mut.
    pub fn dynamic_field_mut(&mut self, id: HirDynamicFieldId) -> &mut HirDynamicField {
        Arc::make_mut(&mut self.data).dynamic_fields.get_mut(id)
    }

    #[inline]
    /// Allocates decl.
    pub fn alloc_decl(&mut self, decl: HirDecl) -> HirDeclId {
        Arc::make_mut(&mut self.data).decls.alloc(decl)
    }
    #[inline]
    #[must_use]
    /// Returns the decl.
    pub fn decl(&self, id: HirDeclId) -> &HirDecl {
        self.data.decls.get(id)
    }

    #[inline]
    /// Allocates clause.
    pub fn alloc_clause(&mut self, clause: HirClause) -> HirClauseId {
        Arc::make_mut(&mut self.data).clauses.alloc(clause)
    }
    #[inline]
    #[must_use]
    /// Returns the clause.
    pub fn clause(&self, id: HirClauseId) -> &HirClause {
        self.data.clauses.get(id)
    }

    #[inline]
    /// Allocates comprehension.
    pub fn alloc_comprehension(&mut self, comp: HirComprehension) -> HirComprehensionId {
        Arc::make_mut(&mut self.data).comprehensions.alloc(comp)
    }
    #[inline]
    #[must_use]
    /// Returns the comprehension.
    pub fn comprehension(&self, id: HirComprehensionId) -> &HirComprehension {
        self.data.comprehensions.get(id)
    }

    #[inline]
    /// Allocates pattern.
    pub fn alloc_pattern(&mut self, pat: HirPattern) -> HirPatternId {
        Arc::make_mut(&mut self.data).patterns.alloc(pat)
    }
    #[inline]
    #[must_use]
    /// Returns the pattern.
    pub fn pattern(&self, id: HirPatternId) -> &HirPattern {
        self.data.patterns.get(id)
    }

    #[inline]
    /// Allocates ellipsis.
    pub fn alloc_ellipsis(&mut self, ell: HirEllipsis) -> HirEllipsisId {
        Arc::make_mut(&mut self.data).ellipses.alloc(ell)
    }
    #[inline]
    #[must_use]
    /// Returns the ellipsis.
    pub fn ellipsis(&self, id: HirEllipsisId) -> &HirEllipsis {
        self.data.ellipses.get(id)
    }

    #[inline]
    /// Allocates let.
    pub fn alloc_let(&mut self, l: HirLet) -> HirLetId {
        Arc::make_mut(&mut self.data).lets.alloc(l)
    }
    #[inline]
    #[must_use]
    /// Returns the hir let.
    pub fn hir_let(&self, id: HirLetId) -> &HirLet {
        self.data.lets.get(id)
    }

    #[inline]
    /// Allocates alias.
    pub fn alloc_alias(&mut self, a: HirAlias) -> HirAliasId {
        Arc::make_mut(&mut self.data).aliases.alloc(a)
    }
    #[inline]
    #[must_use]
    /// Returns the alias.
    pub fn alias(&self, id: HirAliasId) -> &HirAlias {
        self.data.aliases.get(id)
    }

    #[inline]
    /// Allocates attr.
    pub fn alloc_attr(&mut self, attr: HirAttr) -> HirAttrId {
        Arc::make_mut(&mut self.data).attrs.alloc(attr)
    }
    #[inline]
    #[must_use]
    /// Returns the attr.
    pub fn attr(&self, id: HirAttrId) -> &HirAttr {
        self.data.attrs.get(id)
    }

    #[inline]
    /// Allocates imports.
    pub fn alloc_imports<I: IntoIterator<Item = ImportRef>>(
        &mut self,
        iter: I,
    ) -> IdxRange<HirImportId> {
        Arc::make_mut(&mut self.data).imports.alloc_slice(iter)
    }
    #[inline]
    /// Allocates import.
    pub fn alloc_import(&mut self, imp: ImportRef) -> HirImportId {
        Arc::make_mut(&mut self.data).imports.alloc(imp)
    }
    #[inline]
    #[must_use]
    /// Returns the import.
    pub fn import(&self, id: HirImportId) -> &ImportRef {
        self.data.imports.get(id)
    }
    #[inline]
    #[must_use]
    /// Returns the import by raw.
    pub fn import_by_raw(&self, import_id: u32) -> &ImportRef {
        self.data.imports.get(HirImportId::from_raw(import_id))
    }
    #[inline]
    #[must_use]
    /// Returns the imports.
    pub fn imports(&self, range: IdxRange<HirImportId>) -> &[ImportRef] {
        self.data.imports.get_slice(range)
    }

    #[inline]
    /// Allocates module.
    pub fn alloc_module(&mut self, module: HirModule) -> HirModuleId {
        Arc::make_mut(&mut self.data).modules.alloc(module)
    }
    #[inline]
    #[must_use]
    /// Returns the module.
    pub fn module(&self, id: HirModuleId) -> &HirModule {
        self.data.modules.get(id)
    }
    #[inline]
    /// Returns the module mut.
    pub fn module_mut(&mut self, id: HirModuleId) -> &mut HirModule {
        Arc::make_mut(&mut self.data).modules.get_mut(id)
    }

    #[inline]
    /// Allocates package.
    pub fn alloc_package(&mut self, pkg: HirPackage) -> HirPackageId {
        Arc::make_mut(&mut self.data).packages.alloc(pkg)
    }
    #[inline]
    #[must_use]
    /// Returns the package.
    pub fn package(&self, id: HirPackageId) -> &HirPackage {
        self.data.packages.get(id)
    }

    // Slice allocators & accessors

    #[inline]
    /// Allocates interp parts.
    pub fn alloc_interp_parts<I: IntoIterator<Item = HirInterpPart>>(
        &mut self,
        iter: I,
    ) -> IdxRange<HirInterpPartId> {
        Arc::make_mut(&mut self.data).interp_parts.alloc_slice(iter)
    }
    #[inline]
    #[must_use]
    /// Returns the interp parts.
    pub fn interp_parts(&self, range: IdxRange<HirInterpPartId>) -> &[HirInterpPart] {
        self.data.interp_parts.get_slice(range)
    }

    #[inline]
    /// Allocates disjunction arms.
    pub fn alloc_disjunction_arms<I: IntoIterator<Item = HirDisjunctionArm>>(
        &mut self,
        iter: I,
    ) -> IdxRange<HirDisjunctionArmId> {
        Arc::make_mut(&mut self.data)
            .disjunction_arms
            .alloc_slice(iter)
    }
    #[inline]
    #[must_use]
    /// Returns the disjunction arms.
    pub fn disjunction_arms(&self, range: IdxRange<HirDisjunctionArmId>) -> &[HirDisjunctionArm] {
        self.data.disjunction_arms.get_slice(range)
    }

    #[inline]
    /// Allocates expr list.
    pub fn alloc_expr_list<I: IntoIterator<Item = HirExprId>>(
        &mut self,
        iter: I,
    ) -> IdxRange<HirExprItemId> {
        Arc::make_mut(&mut self.data).expr_items.alloc_slice(iter)
    }
    #[inline]
    #[must_use]
    /// Returns the expr list.
    pub fn expr_list(&self, range: IdxRange<HirExprItemId>) -> &[HirExprId] {
        self.data.expr_items.get_slice(range)
    }

    #[inline]
    /// Allocates decl list.
    pub fn alloc_decl_list<I: IntoIterator<Item = HirDeclId>>(
        &mut self,
        iter: I,
    ) -> IdxRange<HirDeclItemId> {
        Arc::make_mut(&mut self.data).decl_items.alloc_slice(iter)
    }
    #[inline]
    #[must_use]
    /// Returns the decl list.
    pub fn decl_list(&self, range: IdxRange<HirDeclItemId>) -> &[HirDeclId] {
        self.data.decl_items.get_slice(range)
    }

    #[inline]
    /// Allocates field list.
    pub fn alloc_field_list<I: IntoIterator<Item = HirFieldId>>(
        &mut self,
        iter: I,
    ) -> IdxRange<HirFieldItemId> {
        Arc::make_mut(&mut self.data).field_items.alloc_slice(iter)
    }
    #[inline]
    #[must_use]
    /// Returns the field list.
    pub fn field_list(&self, range: IdxRange<HirFieldItemId>) -> &[HirFieldId] {
        self.data.field_items.get_slice(range)
    }

    #[inline]
    /// Allocates dynamic field list.
    pub fn alloc_dynamic_field_list<I: IntoIterator<Item = HirDynamicFieldId>>(
        &mut self,
        iter: I,
    ) -> IdxRange<HirDynamicFieldItemId> {
        Arc::make_mut(&mut self.data)
            .dynamic_field_items
            .alloc_slice(iter)
    }
    #[inline]
    #[must_use]
    /// Returns the dynamic field list.
    pub fn dynamic_field_list(
        &self,
        range: IdxRange<HirDynamicFieldItemId>,
    ) -> &[HirDynamicFieldId] {
        self.data.dynamic_field_items.get_slice(range)
    }

    #[inline]
    /// Allocates clause list.
    pub fn alloc_clause_list<I: IntoIterator<Item = HirClauseId>>(
        &mut self,
        iter: I,
    ) -> IdxRange<HirClauseItemId> {
        Arc::make_mut(&mut self.data).clause_items.alloc_slice(iter)
    }
    #[inline]
    #[must_use]
    /// Returns the clause list.
    pub fn clause_list(&self, range: IdxRange<HirClauseItemId>) -> &[HirClauseId] {
        self.data.clause_items.get_slice(range)
    }

    #[inline]
    /// Allocates comprehension list.
    pub fn alloc_comprehension_list<I: IntoIterator<Item = HirComprehensionId>>(
        &mut self,
        iter: I,
    ) -> IdxRange<HirComprehensionItemId> {
        Arc::make_mut(&mut self.data)
            .comprehension_items
            .alloc_slice(iter)
    }
    #[inline]
    #[must_use]
    /// Returns the comprehension list.
    pub fn comprehension_list(
        &self,
        range: IdxRange<HirComprehensionItemId>,
    ) -> &[HirComprehensionId] {
        self.data.comprehension_items.get_slice(range)
    }

    #[inline]
    /// Allocates pattern list.
    pub fn alloc_pattern_list<I: IntoIterator<Item = HirPatternId>>(
        &mut self,
        iter: I,
    ) -> IdxRange<HirPatternItemId> {
        Arc::make_mut(&mut self.data)
            .pattern_items
            .alloc_slice(iter)
    }
    #[inline]
    #[must_use]
    /// Returns the pattern list.
    pub fn pattern_list(&self, range: IdxRange<HirPatternItemId>) -> &[HirPatternId] {
        self.data.pattern_items.get_slice(range)
    }

    #[inline]
    /// Allocates ellipsis list.
    pub fn alloc_ellipsis_list<I: IntoIterator<Item = HirEllipsisId>>(
        &mut self,
        iter: I,
    ) -> IdxRange<HirEllipsisItemId> {
        Arc::make_mut(&mut self.data)
            .ellipsis_items
            .alloc_slice(iter)
    }
    #[inline]
    #[must_use]
    /// Returns the ellipsis list.
    pub fn ellipsis_list(&self, range: IdxRange<HirEllipsisItemId>) -> &[HirEllipsisId] {
        self.data.ellipsis_items.get_slice(range)
    }

    #[inline]
    /// Allocates let list.
    pub fn alloc_let_list<I: IntoIterator<Item = HirLetId>>(
        &mut self,
        iter: I,
    ) -> IdxRange<HirLetItemId> {
        Arc::make_mut(&mut self.data).let_items.alloc_slice(iter)
    }
    #[inline]
    #[must_use]
    /// Returns the let list.
    pub fn let_list(&self, range: IdxRange<HirLetItemId>) -> &[HirLetId] {
        self.data.let_items.get_slice(range)
    }

    #[inline]
    /// Allocates alias list.
    pub fn alloc_alias_list<I: IntoIterator<Item = HirAliasId>>(
        &mut self,
        iter: I,
    ) -> IdxRange<HirAliasItemId> {
        Arc::make_mut(&mut self.data).alias_items.alloc_slice(iter)
    }
    #[inline]
    #[must_use]
    /// Returns the alias list.
    pub fn alias_list(&self, range: IdxRange<HirAliasItemId>) -> &[HirAliasId] {
        self.data.alias_items.get_slice(range)
    }

    #[inline]
    /// Allocates attr list.
    pub fn alloc_attr_list<I: IntoIterator<Item = HirAttrId>>(
        &mut self,
        iter: I,
    ) -> IdxRange<HirAttrItemId> {
        Arc::make_mut(&mut self.data).attr_items.alloc_slice(iter)
    }
    #[inline]
    #[must_use]
    /// Returns the attr list.
    pub fn attr_list(&self, range: IdxRange<HirAttrItemId>) -> &[HirAttrId] {
        self.data.attr_items.get_slice(range)
    }

    #[inline]
    /// Allocates module list.
    pub fn alloc_module_list<I: IntoIterator<Item = HirModuleId>>(
        &mut self,
        iter: I,
    ) -> IdxRange<HirModuleItemId> {
        Arc::make_mut(&mut self.data).module_items.alloc_slice(iter)
    }
    #[inline]
    #[must_use]
    /// Returns the module list.
    pub fn module_list(&self, range: IdxRange<HirModuleItemId>) -> &[HirModuleId] {
        self.data.module_items.get_slice(range)
    }
}

macro_rules! impl_arena_for_hir {
    ($id:ty, $node:ty, $field:ident) => {
        impl Arena<$id, $node> for HirArena {
            #[inline]
            fn alloc(&mut self, value: $node) -> $id {
                Arc::make_mut(&mut self.data).$field.alloc(value)
            }
            #[inline]
            fn get(&self, id: $id) -> &$node {
                self.data.$field.get(id)
            }
            #[inline]
            fn get_mut(&mut self, id: $id) -> &mut $node {
                Arc::make_mut(&mut self.data).$field.get_mut(id)
            }
            #[inline]
            fn try_get(&self, id: $id) -> Option<&$node> {
                self.data.$field.try_get(id)
            }
            #[inline]
            fn try_get_mut(&mut self, id: $id) -> Option<&mut $node> {
                Arc::make_mut(&mut self.data).$field.try_get_mut(id)
            }
            #[inline]
            fn len(&self) -> usize {
                self.data.$field.len()
            }
            #[inline]
            fn clear(&mut self) {
                Arc::make_mut(&mut self.data).$field.clear();
            }
        }

        impl Index<$id> for HirArena {
            type Output = $node;

            #[inline]
            fn index(&self, id: $id) -> &Self::Output {
                self.data.$field.get(id)
            }
        }

        impl IndexMut<$id> for HirArena {
            #[inline]
            fn index_mut(&mut self, id: $id) -> &mut Self::Output {
                Arc::make_mut(&mut self.data).$field.get_mut(id)
            }
        }
    };
}

impl_arena_for_hir!(HirExprId, HirExpr, exprs);
impl_arena_for_hir!(HirStructId, HirStruct, structs);
impl_arena_for_hir!(HirFieldId, HirField, fields);
impl_arena_for_hir!(HirFieldConjunctId, HirFieldConjunct, field_conjuncts);
impl_arena_for_hir!(HirDynamicFieldId, HirDynamicField, dynamic_fields);
impl_arena_for_hir!(HirDeclId, HirDecl, decls);
impl_arena_for_hir!(HirClauseId, HirClause, clauses);
impl_arena_for_hir!(HirComprehensionId, HirComprehension, comprehensions);
impl_arena_for_hir!(HirPatternId, HirPattern, patterns);
impl_arena_for_hir!(HirEllipsisId, HirEllipsis, ellipses);
impl_arena_for_hir!(HirLetId, HirLet, lets);
impl_arena_for_hir!(HirAliasId, HirAlias, aliases);
impl_arena_for_hir!(HirAttrId, HirAttr, attrs);
impl_arena_for_hir!(HirImportId, ImportRef, imports);
impl_arena_for_hir!(HirModuleId, HirModule, modules);
impl_arena_for_hir!(HirPackageId, HirPackage, packages);
