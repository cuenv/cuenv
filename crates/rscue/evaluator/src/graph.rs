//! Arena-backed graph nodes, environments, conjuncts, bounds, and regex cache.

use std::borrow::Cow;
use std::sync::{Arc, OnceLock, PoisonError, RwLock};

use regex::Regex;
use rscue_core::{
    Arena, Attr, BottomKind, BoundOp, CueFloat, CueInt, LabelId, PkgId, Span, Spanned,
    ValidatorConstraint, VecArena, define_idx,
};
use rscue_hir::{
    HirArena, HirExpr, HirExprId, HirPackageId, HirStructId, ResolvedRef, ScopeKind, UniverseSymbol,
};
use rscue_parser::FieldConstraint;
use rscue_stdlib::BuiltinFn;
use rustc_hash::{FxBuildHasher, FxHashMap};
use smallvec::SmallVec;

use crate::error::BottomPayload;

/// Process-wide cache of compiled regular expressions.
type GlobalRegexCache = RwLock<FxHashMap<String, Result<Regex, String>>>;

define_idx! {
    /// Typed index into [`EvalArena`] for a CUE lattice vertex.
    pub struct VertexId;
}

define_idx! {
    /// Typed index into [`EvalArena`] for a lexical/package evaluation frame.
    pub struct EnvId;
}

/// Evaluation progress state for demand-driven memoization & cycle detection.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum EvalState {
    /// The unstarted variant.
    Unstarted,
    /// The evaluating variant.
    Evaluating,
    /// The struct expanding variant.
    StructExpanding,
    /// The evaluated variant.
    Evaluated,
}

/// Closedness mode propagated through conjuncts and struct literals.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CloseMode {
    /// Open context (regular fields and top-level packages).
    Open,
    /// Directly a `#Definition` or `#{...}`: creates intrinsic closedness (`from_enclosing_def = false`).
    RecursiveClosed {
        /// Pre-v0.18 embedding rule: sibling fields in the same literal bypass closed embeddings.
        allow_embedding_siblings: bool,
    },
    /// A literal contributed by one declaration of a multiply declared definition.
    DefinitionPart {
        /// The definition.
        definition: VertexId,
        /// The allow embedding siblings.
        allow_embedding_siblings: bool,
        /// The inherited.
        inherited: bool,
    },
    /// A field of a closed definition stays closed through ordinary selections.
    /// A postfix spread can explicitly open it.
    InheritedClosed {
        /// The allow embedding siblings.
        allow_embedding_siblings: bool,
    },
    /// Explicit `close(expr)` closes only the outermost struct (`from_enclosing_def = false`).
    ShallowClosed,
    /// Struct literals in one close call admit each other's fields, including
    /// fields produced later by conditional declarations.
    CloseCall {
        /// The call.
        call: HirExprId,
        /// The env.
        env: EnvId,
    },
    /// Explicit `expr...` (`PostfixOpen`): opens the outermost struct and inherited closedness
    /// from its own definition, while explicit nested `#SubDef`s stay closed.
    PostfixOpened {
        /// The allow embedding siblings.
        allow_embedding_siblings: bool,
    },
    /// Structural wrapper that avoids closing this struct literal itself while propagating
    /// `InheritedClosed` to its children (used for comprehension yields and `&` under `#Def`).
    InheritedChildren {
        /// The allow embedding siblings.
        allow_embedding_siblings: bool,
    },
}

impl CloseMode {
    #[inline]
    #[must_use]
    /// Returns the fn.
    pub const fn is_closed(self) -> bool {
        matches!(
            self,
            Self::RecursiveClosed { .. }
                | Self::DefinitionPart { .. }
                | Self::InheritedClosed { .. }
                | Self::ShallowClosed
                | Self::CloseCall { .. }
        )
    }

    #[inline]
    #[must_use]
    /// Returns the fn.
    pub const fn is_inherited_closed(self) -> bool {
        matches!(
            self,
            Self::InheritedClosed { .. }
                | Self::DefinitionPart {
                    inherited: true,
                    ..
                }
        )
    }

    /// Mode propagated into child fields of a struct evaluated with `self`.
    #[inline]
    #[must_use]
    pub const fn child_mode(self) -> Self {
        match self {
            Self::RecursiveClosed {
                allow_embedding_siblings,
            }
            | Self::InheritedClosed {
                allow_embedding_siblings,
            }
            | Self::InheritedChildren {
                allow_embedding_siblings,
            } => Self::InheritedClosed {
                allow_embedding_siblings,
            },
            Self::DefinitionPart {
                definition,
                allow_embedding_siblings,
                ..
            } => Self::DefinitionPart {
                definition,
                allow_embedding_siblings,
                inherited: true,
            },
            Self::Open
            | Self::ShallowClosed
            | Self::CloseCall { .. }
            | Self::PostfixOpened { .. } => Self::Open,
        }
    }
}

/// What a conjunct inside a [`Vertex`] originated from.
#[derive(Clone, Debug)]
pub enum ConjunctSource {
    /// Unevaluated HIR expression.
    Expr(HirExprId),
    /// Direct HIR struct literal.
    Struct(HirStructId),
    /// Pre-evaluated or pre-constructed vertex handle.
    Vertex(VertexId),
    /// Materialized scalar/validator/list/struct value.
    Value(Arc<VertexValue>),
}

/// A single conjunct attached to a [`Vertex`].
#[derive(Clone, Debug)]
pub struct Conjunct {
    /// The env.
    pub env: EnvId,
    /// The source.
    pub source: ConjunctSource,
    /// The close mode.
    pub close_mode: CloseMode,
    /// The span.
    pub span: Span,
    /// The caller env.
    pub caller_env: Option<EnvId>,
}

/// How the message of a regular expression that does not compile starts.
pub(crate) const INVALID_REGEX: &str = "invalid regex ";

fn global_compile_regex(pattern: &str) -> Result<Regex, String> {
    static GLOBAL_REGEX_CACHE: OnceLock<GlobalRegexCache> = OnceLock::new();
    let lock = GLOBAL_REGEX_CACHE.get_or_init(Default::default);
    if let Some(hit) = lock
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .get(pattern)
    {
        return hit.clone();
    }
    let translated = translate_re2_pattern(pattern);
    let compiled =
        Regex::new(translated.as_ref()).map_err(|e| format!("{INVALID_REGEX}'{pattern}': {e}"));
    lock.write()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(pattern.to_string())
        .or_insert(compiled)
        .clone()
}

/// Cached regex compiler translating Go RE2 escapes (`\v`, `\f`, `\a`, `\pX`) into Rust `regex` syntax.
#[derive(Debug, Default)]
pub struct RegexCache {
    entries: FxHashMap<String, Result<Regex, String>>,
}

impl RegexCache {
    #[must_use]
    /// Creates a new instance.
    pub fn new() -> Self {
        Self::default()
    }

    /// Compiles.
    ///
    /// # Errors
    ///
    /// Returns an error if compile fails.
    pub fn compile(&mut self, pattern: &str) -> Result<Regex, String> {
        if let Some(res) = self.entries.get(pattern) {
            return res.clone();
        }
        let compiled = global_compile_regex(pattern);
        self.entries.insert(pattern.to_string(), compiled.clone());
        compiled
    }

    /// Checks that `pattern` compiles (caching the result) without cloning the `Regex`.
    ///
    /// # Errors
    ///
    /// Returns an error if validate fails.
    pub fn validate(&mut self, pattern: &str) -> Result<(), String> {
        if !self.entries.contains_key(pattern) {
            let compiled = global_compile_regex(pattern);
            self.entries.insert(pattern.to_string(), compiled);
        }
        match &self.entries[pattern] {
            Ok(_) => Ok(()),
            Err(e) => Err(e.clone()),
        }
    }

    /// Returns whether match holds.
    ///
    /// # Errors
    ///
    /// Returns an error if is match fails.
    pub fn is_match(&mut self, pattern: &str, text: &str) -> Result<bool, String> {
        if let Some(res) = self.entries.get(pattern) {
            return match res {
                Ok(re) => Ok(re.is_match(text)),
                Err(e) => Err(e.clone()),
            };
        }
        let compiled = global_compile_regex(pattern);
        let matched = compiled
            .as_ref()
            .map(|re| re.is_match(text))
            .map_err(Clone::clone);
        self.entries.insert(pattern.to_string(), compiled);
        matched
    }
}

pub(crate) fn cached_regex_match(pattern: &str, text: &str) -> Result<bool, String> {
    use std::cell::RefCell;
    thread_local! {
        static TLS_REGEX_CACHE: RefCell<RegexCache> = RefCell::new(RegexCache::new());
    }
    TLS_REGEX_CACHE.with(|cache| cache.borrow_mut().is_match(pattern, text))
}

/// Translates Go RE2 escape sequences (`\v`, `\f`, `\a`, unbraced `\pX`/`\PX`) into Rust `regex` equivalents.
#[must_use]
pub fn translate_re2_pattern(pattern: &str) -> Cow<'_, str> {
    let bytes = pattern.as_bytes();
    let mut needs_rewrite = false;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let next = bytes[i + 1];
            if matches!(next, b'v' | b'f' | b'a') {
                needs_rewrite = true;
                break;
            }
            if (next == b'p' || next == b'P') && i + 2 < bytes.len() && bytes[i + 2] != b'{' {
                needs_rewrite = true;
                break;
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    if !needs_rewrite {
        return Cow::Borrowed(pattern);
    }

    let mut out = String::with_capacity(pattern.len() + 8);
    let mut pos = 0;
    let chars: Vec<char> = pattern.chars().collect();
    let mut idx = 0;
    while idx < chars.len() {
        let ch = chars[idx];
        if ch == '\\' && idx + 1 < chars.len() {
            let next = chars[idx + 1];
            match next {
                'v' => {
                    out.push_str("\\x0B");
                    idx += 2;
                    pos += 2;
                }
                'f' => {
                    out.push_str("\\x0C");
                    idx += 2;
                    pos += 2;
                }
                'a' => {
                    out.push_str("\\x07");
                    idx += 2;
                    pos += 2;
                }
                'p' | 'P' if idx + 2 < chars.len() && chars[idx + 2] != '{' => {
                    out.push('\\');
                    out.push(next);
                    out.push('{');
                    out.push(chars[idx + 2]);
                    out.push('}');
                    idx += 3;
                    pos += 3;
                }
                _ => {
                    out.push('\\');
                    out.push(next);
                    idx += 2;
                    pos += 2;
                }
            }
        } else {
            out.push(ch);
            idx += 1;
            pos += ch.len_utf8();
        }
    }
    let _ = pos;
    Cow::Owned(out)
}

/// Source value bound to a `let` or `alias` slot inside an [`EnvFrame`].
#[derive(Clone, Debug)]
pub enum SlotSource {
    /// Unevaluated `let` expression evaluated lazily on demand.
    LetExpr {
        /// The expr.
        expr: HirExprId,
        /// The cached.
        cached: Option<VertexId>,
        /// The evaluating.
        evaluating: bool,
    },
    /// Directly bound vertex (comprehension `for` value, pattern value alias, etc.).
    Vertex(VertexId),
    /// Directly bound interned string (comprehension `for` key, pattern key alias, etc.).
    String(String),
    /// Directly bound integer (comprehension `for` list index).
    Int(CueInt),
    /// Alias targeting a concrete field's unified value in `struct_vertex`.
    FieldValue {
        /// The struct vertex.
        struct_vertex: VertexId,
        /// The label.
        label: LabelId,
    },
    /// Alias targeting a concrete field's label string.
    FieldLabel(String),
    /// Alias targeting a dynamic field's computed key or value.
    DynamicAlias {
        /// The struct vertex.
        struct_vertex: VertexId,
        /// The dyn idx.
        dyn_idx: usize,
        /// The is label.
        is_label: bool,
    },
}

/// Lexical or package evaluation environment frame matching `rscue-hir` `ScopeFrame` depths.
#[derive(Clone, Debug)]
pub struct EnvFrame {
    /// The kind.
    pub kind: ScopeKind,
    /// The parent.
    pub parent: Option<EnvId>,
    /// The vertex.
    pub vertex: Option<VertexId>,
    /// The pkg id.
    pub pkg_id: PkgId,
    /// The eval pkg.
    pub eval_pkg: Option<usize>,
    /// The hir struct.
    pub hir_struct: Option<HirStructId>,
    /// The lets.
    pub lets: SmallVec<[(u32, SlotSource); 4]>,
    /// The aliases.
    pub aliases: SmallVec<[(u32, SlotSource); 4]>,
    /// The close mode.
    pub close_mode: CloseMode,
    /// The closed group.
    pub closed_group: Option<EnvId>,
}

impl EnvFrame {
    #[inline]
    /// Finds let mut.
    pub fn find_let_mut(&mut self, slot: u32) -> Option<&mut SlotSource> {
        self.lets
            .iter_mut()
            .find_map(|(s, src)| (*s == slot).then_some(src))
    }

    #[inline]
    /// Finds alias mut.
    pub fn find_alias_mut(&mut self, slot: u32) -> Option<&mut SlotSource> {
        self.aliases
            .iter_mut()
            .find_map(|(s, src)| (*s == slot).then_some(src))
    }
}

/// Single unary bound constraint (`!=`, `<`, `<=`, `>`, `>=`, `=~`, `!~`) with an evaluated RHS.
#[derive(Clone, Debug)]
pub struct BoundConstraint {
    /// The op.
    pub op: BoundOp,
    /// The rhs.
    pub rhs: BoundRhs,
    /// The span.
    pub span: Span,
}

/// RHS value stored inside a [`BoundConstraint`].
#[derive(Clone, Debug)]
pub enum BoundRhs {
    /// The null variant.
    Null,
    /// The bool variant.
    Bool(bool),
    /// The int variant.
    Int(CueInt),
    /// The float variant.
    Float(CueFloat),
    /// The string variant.
    String(String),
    /// The bytes variant.
    Bytes(Vec<u8>),
    /// Arbitrary fallback vertex for `!= struct` / `!= list` / symbolic comparisons.
    Vertex(VertexId),
}

impl BoundRhs {
    /// Creates a value from value.
    pub fn from_value(v: &VertexValue, vid: Option<VertexId>) -> Option<Self> {
        match v {
            VertexValue::Null => Some(Self::Null),
            VertexValue::Bool(Some(b)) => Some(Self::Bool(*b)),
            VertexValue::Int {
                concrete: Some(i), ..
            } => Some(Self::Int(i.clone())),
            VertexValue::Float {
                concrete: Some(f), ..
            } => Some(Self::Float(f.clone())),
            VertexValue::String {
                concrete: Some(s), ..
            } => Some(Self::String(s.clone())),
            VertexValue::Bytes {
                concrete: Some(b), ..
            } => Some(Self::Bytes(b.clone())),
            VertexValue::Struct(_) | VertexValue::List(_) => vid.map(Self::Vertex),
            _ => None,
        }
    }
}

/// Unconstrained-base bound list (e.g. `!= null`).
#[derive(Clone, Debug)]
pub struct BoundData {
    /// The constraints.
    pub constraints: SmallVec<[BoundConstraint; 2]>,
    /// The validators.
    pub validators: SmallVec<[Arc<dyn ValidatorConstraint>; 2]>,
}

/// Single branch inside a [`DisjunctionData`].
#[derive(Copy, Clone, Debug)]
pub struct DisjunctBranch {
    /// The is default.
    pub is_default: bool,
    /// The vertex.
    pub vertex: VertexId,
}

/// Disjunction value paired with optional resolved default per CUE rules `U0`–`U2`, `D0`–`D2`, `M0`–`M3`.
#[derive(Clone, Debug)]
pub struct DisjunctionData {
    /// The variants.
    pub variants: SmallVec<[DisjunctBranch; 4]>,
    /// Resolved default branch/value when at least one valid default exists (Rule `U1`/`U2`/`D1`/`D2`).
    /// `None` if unmarked or if defaults conflicted to `_|_` (`(*1|2) & (1|*2)`), or if multiple
    /// incompatible defaults remained (`*1 | *2`).
    pub default_vertex: Option<VertexId>,
    /// `true` if `default_vertex` was explicitly derived from `*`-marked terms.
    pub has_marked_default: bool,
}

/// Field slot inside [`StructData`].
#[derive(Clone, Debug)]
pub struct FieldSlot {
    /// The label.
    pub label: LabelId,
    /// The constraint.
    pub constraint: FieldConstraint,
    /// The attrs.
    pub attrs: SmallVec<[Arc<Attr>; 2]>,
    /// The value.
    pub value: VertexId,
    /// Origin conjunct spans/metadata for closedness & diagnostics.
    pub from_embedding: bool,
}

/// Pattern constraint entry `[pattern]: value` attached to a [`StructData`].
#[derive(Clone, Debug)]
pub struct PatternEntry {
    /// The pattern.
    pub pattern: VertexId,
    /// The template expr.
    pub template_expr: HirExprId,
    /// The env.
    pub env: EnvId,
    /// The key alias.
    pub key_alias: Option<(u32, LabelId, Span)>,
    /// The value alias.
    pub value_alias: Option<(u32, LabelId, Span)>,
    /// The close mode.
    pub close_mode: CloseMode,
    /// The span.
    pub span: Span,
}

/// Dynamic field entry `(expr): value` or `"\(k)": value` pending or resolved on a struct.
#[derive(Clone, Debug)]
pub struct DynamicFieldEntry {
    /// The key expr.
    pub key_expr: HirExprId,
    /// The value expr.
    pub value_expr: HirExprId,
    /// The constraint.
    pub constraint: FieldConstraint,
    /// The env.
    pub env: EnvId,
    /// The attrs.
    pub attrs: SmallVec<[Arc<Attr>; 2]>,
    /// The key alias.
    pub key_alias: Option<(u32, LabelId, Span)>,
    /// The value alias.
    pub value_alias: Option<(u32, LabelId, Span)>,
    /// The close mode.
    pub close_mode: CloseMode,
    /// The span.
    pub span: Span,
    /// The comp root span.
    pub comp_root_span: Option<Span>,
    /// The owner cs.
    pub owner_cs: Option<usize>,
    /// The resolved key.
    pub resolved_key: Option<String>,
    /// The resolved vertex.
    pub resolved_vertex: Option<VertexId>,
}

/// Closedness set contributed by one closed schema literal or `close(...)` call.
#[derive(Clone, Debug)]
pub struct ClosedSet {
    /// The allowed fields.
    pub allowed_fields: SmallVec<[LabelId; 8]>,
    /// The patterns.
    pub patterns: SmallVec<[VertexId; 2]>,
    /// The is open.
    pub is_open: bool,
    /// Definition identity for literals contributed by separate declarations.
    pub definition: Option<VertexId>,
    /// One specific application of close, including its iteration bindings.
    pub close_call: Option<(HirExprId, EnvId)>,
    /// True when closedness was inherited from an enclosing `#Definition` rather than
    /// originating from a `#Definition` or `close(...)` directly on this field.
    pub from_enclosing_def: bool,
    /// Enclosing `EnvId` that originated this inherited closed set (conjuncts sharing the same
    /// `def_env` union their allowed fields instead of rejecting each other).
    pub def_env: Option<EnvId>,
    /// Immediate parent `EnvId` where this top-level conjunct was instantiated.
    pub conjunct_env: Option<EnvId>,
    /// Shared enclosing conjunction `EnvId` propagated down child fields.
    pub closed_group: Option<EnvId>,
    /// Enclosing conjunction `EnvId`s of parent definitions refining this instantiated definition.
    pub parent_groups: SmallVec<[EnvId; 2]>,
    /// The span.
    pub span: Span,
}

/// Ordered regular field chain from a single struct literal or comprehension yield,
/// used by CUE's topological field merge sort (`toposort_fields`).
#[derive(Clone, Debug)]
pub struct FieldChain {
    /// The file.
    pub file: rscue_core::FileId,
    /// The pos.
    pub pos: u32,
    /// The is explicit.
    pub is_explicit: bool,
    /// The is comp.
    pub is_comp: bool,
    /// The is for.
    pub is_for: bool,
    /// The labels.
    pub labels: SmallVec<[LabelId; 8]>,
}

/// Evaluated struct representation.
#[derive(Clone, Debug, Default)]
pub struct StructData {
    /// The fields.
    pub fields: Vec<FieldSlot>,
    /// The field index.
    pub field_index: Option<Box<FxHashMap<LabelId, usize>>>,
    /// Ordered regular field chains per conjunct/comprehension for CUE's topological field merge sort.
    pub field_chains: SmallVec<[FieldChain; 1]>,
    /// Optional export permutation of `fields` indices produced by `toposort_fields`
    /// (Go CUE uses insertion order for comprehension iteration and toposort order for export).
    pub export_order: Vec<usize>,
    /// The origin structs.
    pub origin_structs: SmallVec<[HirStructId; 2]>,
    /// The patterns.
    pub patterns: Vec<PatternEntry>,
    /// The dynamic fields.
    pub dynamic_fields: Vec<DynamicFieldEntry>,
    /// The attrs.
    pub attrs: Vec<Attr>,
    /// The closed sets.
    pub closed_sets: SmallVec<[ClosedSet; 1]>,
    /// The has ellipsis.
    pub has_ellipsis: bool,
    /// A conditional declaration or computed name is still unresolved.
    pub has_pending_fields: bool,
    /// The is closed.
    pub is_closed: bool,
    /// Scalar/list/bound value when struct contains a non-struct embedding alongside definitions/hidden fields.
    pub embedded_scalar: Option<Box<VertexValue>>,
    /// The validators.
    pub validators: SmallVec<[Arc<dyn ValidatorConstraint>; 2]>,
}

// Tarjan's Strongly Connected Components (matches Go CUE `toposort/scc.go` + `graph.go`)
struct TarjanState {
    index: usize,
    indices: Vec<Option<usize>>,
    lowlink: Vec<usize>,
    on_stack: Vec<bool>,
    stack: Vec<usize>,
    sccs: Vec<Vec<usize>>,
}

#[expect(
    clippy::unwrap_used,
    reason = "invariant checked by the surrounding code; the message names it"
)]
fn strongconnect(v: usize, adj: &[SmallVec<[usize; 2]>], st: &mut TarjanState) {
    let v_idx = st.index;
    st.indices[v] = Some(v_idx);
    st.lowlink[v] = v_idx;
    st.index += 1;
    st.stack.push(v);
    st.on_stack[v] = true;

    for &w in &adj[v] {
        if st.indices[w].is_none() {
            strongconnect(w, adj, st);
            st.lowlink[v] = st.lowlink[v].min(st.lowlink[w]);
        } else if st.on_stack[w] {
            st.lowlink[v] = st.lowlink[v].min(st.indices[w].unwrap());
        }
    }

    if st.lowlink[v] == v_idx {
        let mut comp = Vec::new();
        while let Some(w) = st.stack.pop() {
            st.on_stack[w] = false;
            comp.push(w);
            if w == v {
                break;
            }
        }
        st.sccs.push(comp);
    }
}

impl StructData {
    /// Computes Go CUE's topological merge order (`internal/core/toposort`) into `export_order`
    /// while leaving `fields` in Arc insertion order (used by comprehension iteration).
    pub fn toposort_fields(&mut self, interner: &rscue_core::FxInterner) {
        self.export_order = self.compute_export_order(interner);
    }

    /// Computes Go CUE's topological merge order (`internal/core/toposort`) without mutating `&self`.
    /// Returns an empty `Vec` when insertion order in `self.fields` already matches export order.
    #[must_use]
    pub fn compute_export_order(&self, interner: &rscue_core::FxInterner) -> Vec<usize> {
        use rscue_core::{FileId, Interner};
        use std::cmp::Reverse;
        use std::collections::BinaryHeap;

        if self.field_chains.len() <= 1 {
            return Vec::new();
        }
        let mut reg_orig_indices: SmallVec<[usize; 16]> = SmallVec::new();
        let mut non_reg_orig_indices: SmallVec<[usize; 8]> = SmallVec::new();
        for (orig_idx, f) in self.fields.iter().enumerate() {
            if f.label.is_regular() {
                reg_orig_indices.push(orig_idx);
            } else {
                non_reg_orig_indices.push(orig_idx);
            }
        }
        let n = reg_orig_indices.len();
        if n <= 1 {
            return Vec::new();
        }

        let mut lbl_to_idx: FxHashMap<LabelId, usize> =
            FxHashMap::with_capacity_and_hasher(n, FxBuildHasher);
        for (i, &orig_idx) in reg_orig_indices.iter().enumerate() {
            lbl_to_idx.insert(self.fields[orig_idx].label, i);
        }

        let mut chains: SmallVec<[&FieldChain; 8]> = self.field_chains.iter().collect();
        chains.sort_by_key(|c| (c.is_comp, c.file.raw(), c.pos));

        let mut adj: Vec<SmallVec<[usize; 2]>> = vec![SmallVec::new(); n];
        let mut add_edge = |u: usize, v: usize| {
            if u != v && !adj[u].contains(&v) {
                adj[u].push(v);
            }
        };

        let mut node_file: Vec<Option<FileId>> = vec![None; n];
        let mut previous: SmallVec<[usize; 4]> = SmallVec::new();
        let mut prev_file: Option<FileId> = None;
        let mut comp_tails: SmallVec<[(FileId, u32, usize); 8]> = SmallVec::new();
        let mut for_heads: SmallVec<[(FileId, u32, usize); 8]> = SmallVec::new();

        let mut idx = 0usize;
        while idx < chains.len() {
            let head = chains[idx];
            let mut end = idx + 1;
            if !head.is_comp {
                let mut cur_explicit = head.is_explicit;
                while end < chains.len()
                    && !chains[end].is_comp
                    && chains[end].file == head.file
                    && (chains[end].pos == head.pos || (cur_explicit && chains[end].is_explicit))
                {
                    cur_explicit = cur_explicit || chains[end].is_explicit;
                    end += 1;
                }
            }
            let batch = &chains[idx..end];
            idx = end;

            let batch_explicit = head.is_comp || batch.len() > 1 || batch[0].is_explicit;
            if prev_file.is_some_and(|pf| pf != head.file) || head.is_comp {
                previous.clear();
            }

            let mut next_prev: SmallVec<[usize; 4]> = SmallVec::new();
            for chain in batch {
                let mut seen_in_chain: SmallVec<[usize; 8]> = SmallVec::new();
                let mut first_in_chain: Option<usize> = None;
                let mut last: Option<usize> = None;
                for &lbl in &chain.labels {
                    let Some(&cur) = lbl_to_idx.get(&lbl) else {
                        continue;
                    };
                    if seen_in_chain.contains(&cur) {
                        continue;
                    }
                    if !batch_explicit && node_file[cur] == Some(chain.file) {
                        continue;
                    }
                    seen_in_chain.push(cur);
                    node_file[cur] = Some(chain.file);
                    if first_in_chain.is_none() {
                        first_in_chain = Some(cur);
                    }
                    if let Some(p) = last {
                        add_edge(p, cur);
                    } else {
                        for &p in &previous {
                            add_edge(p, cur);
                        }
                    }
                    last = Some(cur);
                }
                if chain.is_for
                    && let Some(fh) = first_in_chain
                {
                    for_heads.push((chain.file, chain.pos, fh));
                }
                if let Some(l) = last {
                    if chain.is_comp && !chain.is_for {
                        comp_tails.push((chain.file, chain.pos, l));
                    }
                    if !next_prev.contains(&l) {
                        next_prev.push(l);
                    }
                } else {
                    for &p in &previous {
                        if !next_prev.contains(&p) {
                            next_prev.push(p);
                        }
                    }
                }
            }
            previous = next_prev;
            prev_file = if head.is_comp { None } else { Some(head.file) };
        }
        for &(ff, fpos, fhead) in &for_heads {
            for &(cf, cpos, ctail) in &comp_tails {
                if cf == ff && cpos <= fpos {
                    add_edge(ctail, fhead);
                }
            }
        }

        let mut tj = TarjanState {
            index: 0,
            indices: vec![None; n],
            lowlink: vec![0; n],
            on_stack: vec![false; n],
            stack: Vec::new(),
            sccs: Vec::new(),
        };
        for i in 0..n {
            if tj.indices[i].is_none() {
                strongconnect(i, &adj, &mut tj);
            }
        }

        let num_sccs = tj.sccs.len();
        let mut node_to_scc = vec![0usize; n];
        for (sid, comp) in tj.sccs.iter_mut().enumerate() {
            comp.sort_by(|&a, &b| {
                interner
                    .resolve(self.fields[reg_orig_indices[a]].label)
                    .cmp(interner.resolve(self.fields[reg_orig_indices[b]].label))
            });
            for &u in comp.iter() {
                node_to_scc[u] = sid;
            }
        }

        let mut scc_adj: Vec<SmallVec<[usize; 2]>> = vec![SmallVec::new(); num_sccs];
        let mut scc_in_deg: Vec<usize> = vec![0; num_sccs];
        for (u, outs) in adj.iter().enumerate() {
            let su = node_to_scc[u];
            for &v in outs {
                let sv = node_to_scc[v];
                if su != sv && !scc_adj[su].contains(&sv) {
                    scc_adj[su].push(sv);
                    scc_in_deg[sv] += 1;
                }
            }
        }

        let scc_key = |sid: usize| -> Vec<&str> {
            tj.sccs[sid]
                .iter()
                .map(|&u| interner.resolve(self.fields[reg_orig_indices[u]].label))
                .collect()
        };

        let mut heap: BinaryHeap<Reverse<(Vec<&str>, usize)>> = BinaryHeap::new();
        for (sid, &deg) in scc_in_deg.iter().enumerate() {
            if deg == 0 {
                heap.push(Reverse((scc_key(sid), sid)));
            }
        }

        let mut ordered: Vec<usize> = Vec::with_capacity(n);
        let mut scc_visited = vec![false; num_sccs];
        while let Some(Reverse((_, sid))) = heap.pop() {
            if scc_visited[sid] {
                continue;
            }
            scc_visited[sid] = true;
            ordered.extend_from_slice(&tj.sccs[sid]);
            for &next_sid in &scc_adj[sid] {
                if !scc_visited[next_sid] {
                    scc_in_deg[next_sid] = scc_in_deg[next_sid].saturating_sub(1);
                    if scc_in_deg[next_sid] == 0 {
                        heap.push(Reverse((scc_key(next_sid), next_sid)));
                    }
                }
            }
        }

        let mut seen = vec![false; n];
        let mut out = Vec::with_capacity(self.fields.len());
        for u in ordered {
            if !seen[u] {
                seen[u] = true;
                out.push(reg_orig_indices[u]);
            }
        }
        for (i, &orig_idx) in reg_orig_indices.iter().enumerate() {
            if !seen[i] {
                out.push(orig_idx);
            }
        }
        out.extend(non_reg_orig_indices);
        out
    }

    /// Returns the iter export fields.
    pub fn iter_export_fields(&self) -> impl Iterator<Item = &FieldSlot> {
        let use_perm = self.export_order.len() == self.fields.len();
        (0..self.fields.len()).map(move |i| {
            if use_perm {
                &self.fields[self.export_order[i]]
            } else {
                &self.fields[i]
            }
        })
    }

    /// Returns the iter export fields with.
    pub fn iter_export_fields_with<'a>(
        &'a self,
        order: &'a [usize],
    ) -> impl Iterator<Item = &'a FieldSlot> {
        let use_perm = order.len() == self.fields.len();
        (0..self.fields.len()).map(move |i| {
            if use_perm {
                &self.fields[order[i]]
            } else {
                &self.fields[i]
            }
        })
    }

    /// Returns the rebuild field index.
    pub fn rebuild_field_index(&mut self) {
        if self.fields.len() <= 8 {
            self.field_index = None;
            return;
        }
        let mut map = self.field_index.take().unwrap_or_else(|| {
            Box::new(FxHashMap::with_capacity_and_hasher(
                self.fields.len(),
                FxBuildHasher,
            ))
        });
        map.clear();
        for (i, f) in self.fields.iter().enumerate() {
            map.insert(f.label, i);
        }
        self.field_index = Some(map);
    }

    /// Ensures field.
    pub fn ensure_field(
        &mut self,
        label: LabelId,
        constraint: FieldConstraint,
        default_vertex: impl FnOnce() -> VertexId,
    ) -> usize {
        if let Some(ref mut map) = self.field_index {
            if let Some(&idx) = map.get(&label) {
                let slot = &mut self.fields[idx];
                slot.constraint = merge_field_constraint(slot.constraint, constraint);
                idx
            } else {
                let idx = self.fields.len();
                map.insert(label, idx);
                self.fields.push(FieldSlot {
                    label,
                    constraint,
                    attrs: SmallVec::new(),
                    value: default_vertex(),
                    from_embedding: false,
                });
                idx
            }
        } else {
            if let Some(idx) = self.fields.iter().position(|f| f.label == label) {
                let slot = &mut self.fields[idx];
                slot.constraint = merge_field_constraint(slot.constraint, constraint);
                return idx;
            }
            let idx = self.fields.len();
            self.fields.push(FieldSlot {
                label,
                constraint,
                attrs: SmallVec::new(),
                value: default_vertex(),
                from_embedding: false,
            });
            if self.fields.len() > 8 {
                self.rebuild_field_index();
            }
            idx
        }
    }

    /// Pushes attr.
    pub fn push_attr(&mut self, attr: Attr) {
        if !self.attrs.iter().any(|a| a.raw == attr.raw) {
            self.attrs.push(attr);
        }
    }

    /// Pushes field attr.
    pub fn push_field_attr(&mut self, slot_idx: usize, attr: Arc<Attr>) {
        let slot = &mut self.fields[slot_idx];
        if !slot.attrs.iter().any(|a| a.raw == attr.raw) {
            slot.attrs.push(attr);
        }
    }

    #[inline]
    #[must_use]
    /// Gets field.
    pub fn get_field(&self, label: LabelId) -> Option<&FieldSlot> {
        if let Some(ref map) = self.field_index {
            map.get(&label).map(|&i| &self.fields[i])
        } else {
            self.fields.iter().find(|f| f.label == label)
        }
    }

    #[inline]
    /// Gets field mut.
    pub fn get_field_mut(&mut self, label: LabelId) -> Option<&mut FieldSlot> {
        if let Some(ref map) = self.field_index {
            map.get(&label).copied().map(|i| &mut self.fields[i])
        } else {
            self.fields.iter_mut().find(|f| f.label == label)
        }
    }
}

/// Combines field constraints per CUE semantics:
/// `None` (regular) overrides `Required` (`!`) and `Optional` (`?`),
/// `Required` (`!`) overrides `Optional` (`?`).
#[inline]
#[must_use]
pub const fn merge_field_constraint(a: FieldConstraint, b: FieldConstraint) -> FieldConstraint {
    match (a, b) {
        (FieldConstraint::None, _) | (_, FieldConstraint::None) => FieldConstraint::None,
        (FieldConstraint::Required, _) | (_, FieldConstraint::Required) => {
            FieldConstraint::Required
        }
        (FieldConstraint::Optional, FieldConstraint::Optional) => FieldConstraint::Optional,
    }
}

/// Evaluated list representation.
#[derive(Clone, Debug, Default)]
pub struct ListData {
    /// The elems.
    pub elems: Vec<VertexId>,
    /// The is open.
    pub is_open: bool,
    /// The open elem.
    pub open_elem: Option<VertexId>,
    /// The validators.
    pub validators: SmallVec<[Arc<dyn ValidatorConstraint>; 2]>,
}

/// Target of a package/builtin symbol reference prior to invocation.
#[derive(Clone, Debug)]
pub enum BuiltinTarget {
    /// Imported standard library package namespace (e.g. `strings`).
    StdlibPkg {
        /// The import path.
        import_path: String,
    },
    /// Imported external CUE package root vertex.
    CuePackage {
        /// The pkg idx.
        pkg_idx: usize,
        /// The root vertex.
        root_vertex: VertexId,
    },
    /// Specific callable/validator builtin from stdlib.
    StdlibFn(Arc<dyn BuiltinFn>),
    /// Universe builtin (`len`, `close`, `and`, `or`, `div`, `mod`, `quo`, `rem`, `error`).
    UniverseFn(UniverseSymbol),
}

/// Evaluated lattice value held inside a [`Vertex`].
#[derive(Clone, Debug)]
pub enum VertexValue {
    /// The top variant.
    Top,
    /// The bottom variant.
    Bottom(BottomPayload),
    /// The null variant.
    Null,
    /// The bool variant.
    Bool(Option<bool>),
    /// The int variant.
    Int {
        /// The concrete.
        concrete: Option<CueInt>,
        /// The bounds.
        bounds: Vec<BoundConstraint>,
        /// The validators.
        validators: Vec<Arc<dyn ValidatorConstraint>>,
    },
    /// The float variant.
    Float {
        /// The concrete.
        concrete: Option<CueFloat>,
        /// The bounds.
        bounds: Vec<BoundConstraint>,
        /// The validators.
        validators: Vec<Arc<dyn ValidatorConstraint>>,
    },
    /// The number variant.
    Number {
        /// The bounds.
        bounds: Vec<BoundConstraint>,
        /// The validators.
        validators: Vec<Arc<dyn ValidatorConstraint>>,
    },
    /// The string variant.
    String {
        /// The concrete.
        concrete: Option<String>,
        /// The bounds.
        bounds: Vec<BoundConstraint>,
        /// The validators.
        validators: Vec<Arc<dyn ValidatorConstraint>>,
    },
    /// The bytes variant.
    Bytes {
        /// The concrete.
        concrete: Option<Vec<u8>>,
        /// The bounds.
        bounds: Vec<BoundConstraint>,
        /// The validators.
        validators: Vec<Arc<dyn ValidatorConstraint>>,
    },
    /// The struct variant.
    Struct(Arc<StructData>),
    /// The list variant.
    List(Arc<ListData>),
    /// The bound variant.
    Bound(Box<BoundData>),
    /// The disjunction variant.
    Disjunction(Arc<DisjunctionData>),
    /// The validator variant.
    Validator(Vec<Arc<dyn ValidatorConstraint>>),
    /// The builtin variant.
    Builtin(BuiltinTarget),
}

impl VertexValue {
    #[inline]
    #[must_use]
    /// Returns the struct val.
    pub fn struct_val(st: StructData) -> Self {
        Self::Struct(Arc::new(st))
    }

    #[inline]
    #[must_use]
    /// Lists val.
    pub fn list_val(list: ListData) -> Self {
        Self::List(Arc::new(list))
    }

    #[inline]
    #[must_use]
    /// Returns the disj val.
    pub fn disj_val(disj: DisjunctionData) -> Self {
        Self::Disjunction(Arc::new(disj))
    }

    #[inline]
    #[must_use]
    /// Returns the bound val.
    pub fn bound_val(bound: BoundData) -> Self {
        Self::Bound(Box::new(bound))
    }

    #[inline]
    #[must_use]
    /// Converts to struct owned.
    pub fn into_struct_owned(arc: Arc<StructData>) -> StructData {
        Arc::try_unwrap(arc).unwrap_or_else(|a| (*a).clone())
    }

    #[inline]
    #[must_use]
    /// Converts to disjunction owned.
    pub fn into_disjunction_owned(arc: Arc<DisjunctionData>) -> DisjunctionData {
        Arc::try_unwrap(arc).unwrap_or_else(|a| (*a).clone())
    }

    #[inline]
    /// Returns the bottom.
    pub fn bottom(kind: BottomKind, message: impl Into<String>, span: Span) -> Self {
        Self::Bottom(BottomPayload::new(kind, message, span))
    }

    #[inline]
    #[must_use]
    /// Returns the int type.
    pub fn int_type() -> Self {
        Self::Int {
            concrete: None,
            bounds: Vec::new(),
            validators: Vec::new(),
        }
    }

    #[inline]
    #[must_use]
    /// Returns the int.
    pub fn int(v: CueInt) -> Self {
        Self::Int {
            concrete: Some(v),
            bounds: Vec::new(),
            validators: Vec::new(),
        }
    }

    #[inline]
    #[must_use]
    /// Returns the float type.
    pub fn float_type() -> Self {
        Self::Float {
            concrete: None,
            bounds: Vec::new(),
            validators: Vec::new(),
        }
    }

    #[inline]
    #[must_use]
    /// Returns the float.
    pub fn float(v: CueFloat) -> Self {
        Self::Float {
            concrete: Some(v),
            bounds: Vec::new(),
            validators: Vec::new(),
        }
    }

    #[inline]
    #[must_use]
    /// Returns the number type.
    pub fn number_type() -> Self {
        Self::Number {
            bounds: Vec::new(),
            validators: Vec::new(),
        }
    }

    #[inline]
    #[must_use]
    /// Returns the string type.
    pub fn string_type() -> Self {
        Self::String {
            concrete: None,
            bounds: Vec::new(),
            validators: Vec::new(),
        }
    }

    #[inline]
    /// Returns the string.
    pub fn string(v: impl Into<String>) -> Self {
        Self::String {
            concrete: Some(v.into()),
            bounds: Vec::new(),
            validators: Vec::new(),
        }
    }

    #[inline]
    #[must_use]
    /// Returns the bytes type.
    pub fn bytes_type() -> Self {
        Self::Bytes {
            concrete: None,
            bounds: Vec::new(),
            validators: Vec::new(),
        }
    }

    #[inline]
    /// Returns the bytes.
    pub fn bytes(v: impl Into<Vec<u8>>) -> Self {
        Self::Bytes {
            concrete: Some(v.into()),
            bounds: Vec::new(),
            validators: Vec::new(),
        }
    }

    #[inline]
    #[must_use]
    /// Returns whether bottom holds.
    pub fn is_bottom(&self) -> bool {
        matches!(self, Self::Bottom(_))
    }

    #[inline]
    #[must_use]
    /// Returns whether hard bottom holds.
    pub fn is_hard_bottom(&self) -> bool {
        matches!(self, Self::Bottom(b) if b.is_hard_error())
    }

    #[inline]
    #[must_use]
    /// Returns whether top holds.
    pub fn is_top(&self) -> bool {
        matches!(self, Self::Top)
    }

    /// Returns `true` if `self` is a concrete scalar (not incomplete/type/bound).
    #[inline]
    #[must_use]
    pub fn is_concrete_scalar(&self) -> bool {
        matches!(
            self,
            Self::Null
                | Self::Bool(Some(_))
                | Self::Int {
                    concrete: Some(_),
                    ..
                }
                | Self::Float {
                    concrete: Some(_),
                    ..
                }
                | Self::String {
                    concrete: Some(_),
                    ..
                }
                | Self::Bytes {
                    concrete: Some(_),
                    ..
                }
        )
    }
}

/// The mat regular constant.
pub const MAT_REGULAR: u8 = 1 << 0;
/// The mat full constant.
pub const MAT_FULL: u8 = 1 << 1;
/// The mat no hard bottom constant.
pub const MAT_NO_HARD_BOTTOM: u8 = 1 << 2;

/// A demand-driven, memoized CUE evaluation node in [`EvalArena`].
#[derive(Clone, Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
pub struct Vertex {
    /// The conjuncts.
    pub conjuncts: SmallVec<[Conjunct; 1]>,
    /// The state.
    pub state: EvalState,
    /// The value.
    pub value: VertexValue,
    /// The span.
    pub span: Span,
    /// Optional HIR struct identity for structural cycle detection across ancestors.
    pub origin_structs: SmallVec<[HirStructId; 2]>,
    /// `true` if this vertex represents an explicitly optional field (`?`).
    pub is_optional_field: bool,
    /// The is definition.
    pub is_definition: bool,
    /// `true` if this vertex represents a required field (`!`) without a concrete/non-required value.
    pub is_required_field: bool,
    /// `true` if a `PostfixOpen` (`expr...`) opened this vertex's top-level struct.
    pub postfix_opened: bool,
    /// Outermost reference-site span propagated from a cross-file struct reference (for CUE toposort).
    pub ref_span: Option<Span>,
    /// `true` when this vertex directly evaluates an explicit `&` conjunction (`A & B`).
    pub is_explicit_unify: bool,
    /// `true` when a struct literal unified with a definition (`#Def & {…}`) produced this
    /// vertex. The vertex keeps its definition closedness while it is evaluated, which checks
    /// the literal against the definition. It drops it afterwards, so a later unification
    /// accepts fields the definition does not declare, as CUE does.
    pub open_after_eval: bool,
    /// `true` when this vertex represents a lazily deferred list-element unification `(ea, eb)`.
    pub lazy_list_pair: bool,
    /// Materialization bitmask (`MAT_REGULAR`, `MAT_FULL`) cleared on reset/mutation.
    pub mat_flags: u8,
    /// Monotonic mutation epoch incremented on reset or conjunct append to prevent stale memoization.
    pub epoch: u32,
    /// Where the value of a concrete scalar comes from when several conjuncts
    /// state it; [`Span::dummy`] until [`EvalArena::annotate_origins`] runs.
    pub origin: Span,
    /// The reference expression the value comes from, when exactly one does;
    /// [`Span::dummy`] until [`EvalArena::annotate_origins`] runs.
    pub reference: Span,
}

/// Positions worked out so far by [`EvalArena::annotate_origins`].
/// Where a value was written.
#[derive(Copy, Clone)]
struct Origin {
    span: Span,
    literal: bool,
    reference: Span,
}

struct OriginMemo<'a> {
    resolved: &'a mut Vec<Option<Origin>>,
    visiting: &'a mut Vec<bool>,
}

impl Vertex {
    #[must_use]
    /// Creates a new instance.
    pub fn new(span: Span) -> Self {
        Self {
            conjuncts: SmallVec::new(),
            state: EvalState::Unstarted,
            value: VertexValue::Top,
            span,
            origin_structs: SmallVec::new(),
            is_optional_field: false,
            is_definition: false,
            is_required_field: false,
            postfix_opened: false,
            ref_span: None,
            is_explicit_unify: false,
            open_after_eval: false,
            lazy_list_pair: false,
            mat_flags: 0,
            epoch: 0,
            origin: Span::dummy(),
            reference: Span::dummy(),
        }
    }

    #[must_use]
    /// Sets the value.
    pub fn with_value(value: VertexValue, span: Span) -> Self {
        Self {
            conjuncts: SmallVec::new(),
            state: EvalState::Evaluated,
            value,
            span,
            origin_structs: SmallVec::new(),
            is_optional_field: false,
            is_definition: false,
            is_required_field: false,
            postfix_opened: false,
            ref_span: None,
            is_explicit_unify: false,
            open_after_eval: false,
            lazy_list_pair: false,
            mat_flags: 0,
            epoch: 0,
            origin: Span::dummy(),
            reference: Span::dummy(),
        }
    }

    #[inline]
    /// Resets unstarted.
    pub fn reset_unstarted(&mut self) {
        self.state = EvalState::Unstarted;
        self.value = VertexValue::Top;
        self.mat_flags = 0;
        self.epoch = self.epoch.wrapping_add(1);
    }

    /// Appends a conjunct and invalidates memoized evaluation, preserving any standalone
    /// materialized value (from `alloc_val`) as an explicit `ConjunctSource::Value` conjunct.
    pub fn push_conjunct(&mut self, c: Conjunct) {
        if self.state == EvalState::Evaluated {
            if self.conjuncts.is_empty() && !matches!(self.value, VertexValue::Top) {
                let prev = std::mem::replace(&mut self.value, VertexValue::Top);
                self.conjuncts.push(Conjunct {
                    env: c.env,
                    source: ConjunctSource::Value(Arc::new(prev)),
                    close_mode: CloseMode::Open,
                    span: self.span,
                    caller_env: None,
                });
            }
            self.reset_unstarted();
        } else {
            self.epoch = self.epoch.wrapping_add(1);
        }
        self.conjuncts.push(c);
    }

    /// Invalidates memoized evaluation when a comprehension or pattern appends a new conjunct.
    pub fn reset_for_conjunct(&mut self) {
        if self.state == EvalState::Evaluated {
            self.reset_unstarted();
        }
    }
}

/// Metadata for a compiled package registered inside the evaluation session.
#[derive(Clone, Debug)]
pub struct EvalPackageEntry {
    /// The canonical key.
    pub canonical_key: String,
    /// The pkg id.
    pub pkg_id: PkgId,
    /// The hir pkg.
    pub hir_pkg: HirPackageId,
    /// The root vertex.
    pub root_vertex: VertexId,
    /// The root env.
    pub root_env: EnvId,
    /// The allow embedding siblings.
    pub allow_embedding_siblings: bool,
    /// Mapping from raw import string in `ImportRef` (including `:pkg` qualifier) to target.
    pub import_targets: FxHashMap<String, ResolvedImportEntry>,
}

/// Resolved import target for an [`rscue_hir::ImportRef`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedImportEntry {
    /// The stdlib variant.
    Stdlib(String),
    /// The package variant.
    Package(usize),
}

/// Central contiguous arena storing all vertices, environment frames, and regex cache.
#[derive(Debug, Default)]
pub struct EvalArena {
    /// The vertices.
    pub vertices: VecArena<VertexId, Vertex>,
    /// The envs.
    pub envs: VecArena<EnvId, EnvFrame>,
    /// The regex cache.
    pub regex_cache: RegexCache,
    /// Active (count, schemas, subject) triples for recursive matchN probes.
    pub(crate) active_matches: SmallVec<[(VertexId, VertexId, VertexId); 4]>,
}

impl Clone for EvalArena {
    fn clone(&self) -> Self {
        Self {
            vertices: self.vertices.clone(),
            envs: self.envs.clone(),
            regex_cache: RegexCache::new(),
            active_matches: SmallVec::new(),
        }
    }
}

impl EvalArena {
    #[must_use]
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            vertices: VecArena::with_capacity(256),
            envs: VecArena::with_capacity(128),
            regex_cache: RegexCache::new(),
            active_matches: SmallVec::new(),
        }
    }

    #[must_use]
    /// Sets the capacity hint.
    pub fn with_capacity_hint(hir_expr_count: usize) -> Self {
        Self {
            vertices: VecArena::with_capacity(hir_expr_count.clamp(256, 4096)),
            envs: VecArena::with_capacity((hir_expr_count / 2).clamp(128, 2048)),
            regex_cache: RegexCache::new(),
            active_matches: SmallVec::new(),
        }
    }

    /// Records where each value was written, as Go's `cue.Value.Pos()` reports
    /// it: the source of the only conjunct; of a concrete scalar, the literal
    /// that gives its value; else the last conjunct that has a source. A
    /// conjunct that is another vertex has the position of that vertex. Also
    /// records the one reference expression a value comes from.
    pub fn annotate_origins(&mut self, hir: &HirArena) {
        let count = self.vertices.as_slice().len();
        let mut resolved: Vec<Option<Origin>> = vec![None; count];
        let mut visiting = vec![false; count];
        for index in 0..count {
            self.origin_of(
                hir,
                VertexId::from_raw(u32::try_from(index).unwrap_or(u32::MAX)),
                &mut OriginMemo {
                    resolved: &mut resolved,
                    visiting: &mut visiting,
                },
            );
        }
        for (id, vertex) in self.vertices.iter_mut() {
            if let Some(Some(origin)) = resolved.get(id.raw() as usize) {
                if !origin.span.is_dummy() {
                    vertex.origin = origin.span;
                }
                vertex.reference = origin.reference;
            }
        }
    }

    /// The vertex a conjunct that is a reference to a field, a `let` or an
    /// alias names.
    fn referenced_field(&self, hir: &HirArena, conjunct: &Conjunct) -> Option<VertexId> {
        let ConjunctSource::Expr(expr) = conjunct.source else {
            return None;
        };
        let HirExpr::Ref { reference, .. } = hir.expr(expr) else {
            return None;
        };
        match *reference {
            ResolvedRef::Field { depth, label } => {
                if label.kind().is_definition() {
                    return None;
                }
                let env = crate::eval_ops::walk_env_depth(conjunct.env, depth, self)?;
                let scope = self.env(env).vertex?;
                let VertexValue::Struct(fields) = &self.vertex(scope).value else {
                    return None;
                };
                Some(fields.get_field(label)?.value)
            }
            ResolvedRef::Let { depth, slot } => {
                let env = crate::eval_ops::walk_env_depth(conjunct.env, depth, self)?;
                let (_, source) = self
                    .env(env)
                    .lets
                    .iter()
                    .find(|(wanted, _)| *wanted == slot)?;
                match source {
                    SlotSource::LetExpr { cached, .. } => *cached,
                    SlotSource::Vertex(vertex) => Some(*vertex),
                    _ => None,
                }
            }
            ResolvedRef::Alias { depth, slot } => {
                let env = crate::eval_ops::walk_env_depth(conjunct.env, depth, self)?;
                let (_, source) = self
                    .env(env)
                    .aliases
                    .iter()
                    .find(|(wanted, _)| *wanted == slot)?;
                match source {
                    SlotSource::Vertex(vertex) => Some(*vertex),
                    SlotSource::FieldValue {
                        struct_vertex,
                        label,
                    } => {
                        let VertexValue::Struct(fields) = &self.vertex(*struct_vertex).value else {
                            return None;
                        };
                        Some(fields.get_field(*label)?.value)
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// The origin of a vertex that is nothing but one reference to a field,
    /// possibly written twice in one scope: the origin of the field it names,
    /// as Go's `Value.ReferencePath` leads there.
    fn referenced_origin(
        &self,
        hir: &HirArena,
        vertex: &Vertex,
        memo: &mut OriginMemo<'_>,
    ) -> Option<Origin> {
        let first = vertex.conjuncts.first()?;
        let ConjunctSource::Expr(expr) = first.source else {
            return None;
        };
        let same = vertex.conjuncts.iter().all(|conjunct| {
            matches!(conjunct.source, ConjunctSource::Expr(other) if other == expr)
                && conjunct.env == first.env
        });
        if !same {
            return None;
        }
        let target = self.referenced_field(hir, first)?;
        let mut origin = self.origin_of(hir, target, memo)?;
        if origin.span.is_dummy() {
            return None;
        }
        origin.reference = hir.expr(expr).span();
        Some(origin)
    }

    /// The origin of a vertex.
    fn origin_of(&self, hir: &HirArena, id: VertexId, memo: &mut OriginMemo<'_>) -> Option<Origin> {
        let index = id.raw() as usize;
        if let Some(done) = memo.resolved[index] {
            return Some(done);
        }
        if memo.visiting[index] {
            return None;
        }
        memo.visiting[index] = true;
        let vertex = self.vertex(id);
        if let Some(origin) = self.referenced_origin(hir, vertex, memo) {
            memo.visiting[index] = false;
            memo.resolved[index] = Some(origin);
            return Some(origin);
        }
        let scalar = vertex.value.is_concrete_scalar();
        let mut positions: SmallVec<[(Span, bool); 4]> = SmallVec::new();
        let mut references: SmallVec<[Span; 2]> = SmallVec::new();
        for conjunct in &vertex.conjuncts {
            let position = match &conjunct.source {
                ConjunctSource::Expr(expr) => {
                    let node = hir.expr(*expr);
                    let literal = matches!(
                        node,
                        HirExpr::Null(_)
                            | HirExpr::Bool { .. }
                            | HirExpr::Int { .. }
                            | HirExpr::Float { .. }
                            | HirExpr::String { .. }
                            | HirExpr::Bytes { .. }
                            | HirExpr::Interpolate { .. }
                            | HirExpr::Binary { .. }
                            | HirExpr::Unary { .. }
                            | HirExpr::Call { .. }
                    );
                    let names_value = match node {
                        HirExpr::Ref {
                            reference: ResolvedRef::Field { label, .. },
                            ..
                        }
                        | HirExpr::Selector { label, .. } => !label.kind().is_definition(),
                        HirExpr::Ref {
                            reference: ResolvedRef::Let { .. } | ResolvedRef::Alias { .. },
                            ..
                        } => true,
                        _ => false,
                    };
                    if names_value && !node.span().is_dummy() {
                        references.push(node.span());
                    }
                    // A concrete scalar is the literal it was written as, however
                    // many references lead there.
                    let through = if scalar {
                        self.referenced_field(hir, conjunct)
                            .and_then(|target| self.origin_of(hir, target, memo))
                            .filter(|inner| !inner.span.is_dummy())
                    } else {
                        None
                    };
                    match through {
                        Some(inner) => Some((inner.span, inner.literal)),
                        None => Some((node.span(), literal)),
                    }
                }
                ConjunctSource::Struct(sid) => Some((hir.hir_struct(*sid).span, false)),
                ConjunctSource::Vertex(target) => {
                    let inner = self.origin_of(hir, *target, memo);
                    if let Some(inner) = inner
                        && !inner.reference.is_dummy()
                    {
                        references.push(inner.reference);
                    }
                    inner.map(|inner| (inner.span, inner.literal))
                }
                ConjunctSource::Value(value) => Some((conjunct.span, value.is_concrete_scalar())),
            };
            if let Some((span, literal)) = position
                && !span.is_dummy()
            {
                positions.push((span, literal));
            }
        }
        let span = if positions.len() == 1 {
            positions.first().copied()
        } else if scalar {
            positions
                .iter()
                .rfind(|(_, literal)| *literal)
                .or(positions.last())
                .copied()
        } else {
            positions.last().copied()
        };
        references.sort_unstable_by_key(|span| (span.file, span.start, span.end));
        references.dedup();
        let reference = match references.as_slice() {
            [only] => *only,
            _ => Span::dummy(),
        };
        let origin = Origin {
            span: span.map_or_else(Span::dummy, |(span, _)| span),
            literal: span.is_some_and(|(_, literal)| literal) || scalar,
            reference,
        };
        memo.visiting[index] = false;
        memo.resolved[index] = Some(origin);
        Some(origin)
    }

    #[inline]
    /// Allocates vertex.
    pub fn alloc_vertex(&mut self, v: Vertex) -> VertexId {
        self.vertices.alloc(v)
    }

    #[inline]
    /// Allocates val.
    pub fn alloc_val(&mut self, value: VertexValue, span: Span) -> VertexId {
        self.vertices.alloc(Vertex::with_value(value, span))
    }

    #[inline]
    /// Allocates conjunct.
    pub fn alloc_conjunct(&mut self, conjunct: Conjunct) -> VertexId {
        let mut v = Vertex::new(conjunct.span);
        v.conjuncts.push(conjunct);
        self.vertices.alloc(v)
    }

    #[inline]
    #[must_use]
    /// Returns the vertex.
    pub fn vertex(&self, id: VertexId) -> &Vertex {
        self.vertices.get(id)
    }

    #[inline]
    /// Returns the vertex mut.
    pub fn vertex_mut(&mut self, id: VertexId) -> &mut Vertex {
        self.vertices.get_mut(id)
    }

    #[inline]
    /// Allocates env.
    pub fn alloc_env(&mut self, frame: EnvFrame) -> EnvId {
        self.envs.alloc(frame)
    }

    #[inline]
    #[must_use]
    /// Returns the env.
    pub fn env(&self, id: EnvId) -> &EnvFrame {
        self.envs.get(id)
    }

    #[inline]
    /// Returns the env mut.
    pub fn env_mut(&mut self, id: EnvId) -> &mut EnvFrame {
        self.envs.get_mut(id)
    }
}
