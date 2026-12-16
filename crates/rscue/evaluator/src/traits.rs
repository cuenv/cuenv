//! Core evaluator traits favoring static dispatch on hot paths.
//!
//! Defines the 9 architectural traits required across `rscue-evaluator`:
//! - [`EvalContext`]
//! - [`Evaluator`]
//! - [`Unifier`]
//! - [`Subsumer`]
//! - [`BoundChecker`]
//! - [`ClosednessPolicy`]
//! - [`CycleDetector`]
//! - [`DefaultResolver`]
//! - [`ComprehensionEngine`]

use regex::Regex;
use rscue_core::{Diagnostic, FxInterner, LabelId, Span};
use rscue_hir::{HirArena, HirComprehensionId, HirExprId, HirPackageId, HirStructId};
use rscue_stdlib::StdlibRegistry;

use crate::error::BottomPayload;
use crate::graph::{
    BoundConstraint, CloseMode, ClosedSet, DisjunctionData, EnvId, EvalArena, EvalPackageEntry,
    VertexId, VertexValue,
};

/// Evaluation context exposing HIR, interning, stdlib registry, packages, tags, and diagnostics.
pub trait EvalContext {
    /// Returns the hir.
    fn hir(&self) -> &HirArena;
    /// Returns the interner.
    fn interner(&self) -> &FxInterner;
    /// Returns the arena.
    fn arena(&self) -> &EvalArena;
    /// Returns the arena mut.
    fn arena_mut(&mut self) -> &mut EvalArena;
    /// Returns the stdlib.
    fn stdlib(&self) -> &dyn StdlibRegistry;
    /// Returns the package entry.
    fn package_entry(&self, idx: usize) -> Option<&EvalPackageEntry>;
    /// Emits diagnostic.
    fn emit_diagnostic(&mut self, diag: Diagnostic);
    /// Returns the diagnostics.
    fn diagnostics(&self) -> &[Diagnostic];
}

/// Top-level demand-driven CUE evaluation interface.
pub trait Evaluator {
    /// Evaluates a compiled package root into a finalized root [`VertexId`].
    fn eval_package(&mut self, pkg_idx: usize) -> VertexId;

    /// Evaluates an arbitrary HIR expression in `env`.
    fn eval_expr(&mut self, expr: HirExprId, env: EnvId, close_mode: CloseMode) -> VertexId;

    /// Forces demand-driven evaluation of `vertex` and returns its evaluated [`VertexId`].
    fn eval_vertex(&mut self, vertex: VertexId) -> VertexId;

    /// Recursively forces evaluation of all non-optional regular/definition/hidden descendants.
    fn materialize_recursive(&mut self, vertex: VertexId);
}

/// Arguments for [`unify_values`].
pub struct UnifierUnifyValuesArgs<'a0, 'a1, 'a2> {
    /// The `lhs` argument.
    pub lhs: &'a0 VertexValue,
    /// The `rhs` argument.
    pub rhs: &'a1 VertexValue,
    /// The `lhs_vid` argument.
    pub lhs_vid: Option<VertexId>,
    /// The `rhs_vid` argument.
    pub rhs_vid: Option<VertexId>,
    /// The `span` argument.
    pub span: Span,
    /// The `ctx` argument.
    pub ctx: &'a2 mut dyn UnifyHelper,
}

/// Lattice unification (`&`) across vertices and lattice values.
pub trait Unifier {
    /// Unifies two evaluated [`VertexValue`]s into a new [`VertexValue`].
    fn unify_values(&self, args: UnifierUnifyValuesArgs<'_, '_, '_>) -> VertexValue;
}

/// Minimal callback surface used by [`Unifier`] when distributing disjunctions or unifying child vertices.
pub trait UnifyHelper {
    /// Returns the arena.
    fn arena(&self) -> &EvalArena;
    /// Returns the arena mut.
    fn arena_mut(&mut self) -> &mut EvalArena;
    /// Returns the interner.
    fn interner(&self) -> &FxInterner;
    /// Returns the arena and interner mut.
    fn arena_and_interner_mut(&mut self) -> (&mut EvalArena, &FxInterner);
    /// Evaluates vertex id.
    fn eval_vertex_id(&mut self, id: VertexId) -> VertexId;
    /// Clones vertex.
    fn clone_vertex(&mut self, id: VertexId) -> VertexId;
    /// Returns the materialize for disjunction check.
    fn materialize_for_disjunction_check(&mut self, id: VertexId);
    /// Unifies vertices.
    fn unify_vertices(&mut self, lhs: VertexId, rhs: VertexId, span: Span) -> VertexId;
    /// Checks bound vs value.
    ///
    /// # Errors
    ///
    /// Returns an error if check bound vs value fails.
    fn check_bound_vs_value(
        &mut self,
        bound: &BoundConstraint,
        val: &VertexValue,
        span: Span,
    ) -> Result<(), BottomPayload>;
    /// Returns the simplify bounds.
    ///
    /// # Errors
    ///
    /// Returns an error if simplify bounds fails.
    fn simplify_bounds(
        &mut self,
        bounds: &[BoundConstraint],
        span: Span,
    ) -> Result<Vec<BoundConstraint>, BottomPayload>;
    /// Checks closedness on struct.
    fn check_closedness_on_struct(&mut self, st: &mut crate::graph::StructData, span: Span);
    /// Applies patterns to fields.
    fn apply_patterns_to_fields(
        &mut self,
        patterns: &[crate::graph::PatternEntry],
        fields: &mut [crate::graph::FieldSlot],
        span: Span,
    );

    /// Propagates enclosing refining `parent_groups` onto child field/element vertices
    /// so nested closed definitions inside them remain mutually compatible.
    fn propagate_parent_groups(&mut self, vid: VertexId, groups: &[EnvId], span: Span) -> VertexId {
        let _ = (groups, span);
        vid
    }
}

/// Lattice subsumption (`a ⊑ b`) checking whether every instance of `sub` is an instance of `sup`.
pub trait Subsumer {
    /// Returns the subsumes.
    fn subsumes(&self, sub: &VertexValue, sup: &VertexValue, arena: &EvalArena) -> bool;
}

/// Arguments for [`check_bound`].
pub struct BoundCheckerCheckBoundArgs<'a0, 'a1, 'a2> {
    /// The `bound` argument.
    pub bound: &'a0 BoundConstraint,
    /// The `val` argument.
    pub val: &'a1 VertexValue,
    /// The `arena` argument.
    pub arena: &'a2 mut EvalArena,
    /// The `span` argument.
    pub span: Span,
}

/// Arguments for [`simplify_bounds`].
pub struct BoundCheckerSimplifyBoundsArgs<'a0, 'a1> {
    /// The `bounds` argument.
    pub bounds: &'a0 [BoundConstraint],
    /// The `is_int_only` argument.
    pub is_int_only: bool,
    /// The `arena` argument.
    pub arena: &'a1 mut EvalArena,
    /// The `span` argument.
    pub span: Span,
}

/// Unary bound checker, simplifier, type compatibility checker, and regex compiler/cache.
pub trait BoundChecker {
    /// Whether float bounds like `>1.0` promote untyped/int literals (`2 & >1.0 & <3.0 -> 2.0`).
    fn promotes_float_bounds(&self) -> bool {
        false
    }

    /// Validates whether `val` satisfies a single unary `bound`.
    ///
    /// # Errors
    ///
    /// Returns an error if check bound fails.
    fn check_bound(
        &self,
        args: BoundCheckerCheckBoundArgs<'_, '_, '_>,
    ) -> Result<(), BottomPayload>;

    /// Simplifies and checks consistency of a slice of bounds (e.g. `>=0 & <=7 & >=3 & <=10` -> `>=3 & <=7`).
    ///
    /// # Errors
    ///
    /// Returns an error if simplify bounds fails.
    fn simplify_bounds(
        &self,
        args: BoundCheckerSimplifyBoundsArgs<'_, '_>,
    ) -> Result<Vec<BoundConstraint>, BottomPayload>;

    /// Compiles and caches a regex pattern (translating Go RE2 escapes like `\v` cleanly).
    ///
    /// # Errors
    ///
    /// Returns an error if compile regex fails.
    fn compile_regex(&self, pattern: &str, arena: &mut EvalArena) -> Result<Regex, String>;
}

/// The `DefaultAllow` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DefaultAllow {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

/// Closedness policy enforcing `#Def`, `close(...)`, `...`, embeddings, and `expr...` (`PostfixOpen`).
pub trait ClosednessPolicy {
    /// Checks if `label` is allowed on a struct given its active [`ClosedSet`]s.
    fn is_field_allowed(
        &self,
        label: LabelId,
        closed_sets: &[ClosedSet],
        matches_pattern: &mut dyn FnMut(VertexId, LabelId) -> bool,
    ) -> bool;

    /// Returns `true` if direct sibling fields in a literal containing a closed embedding
    /// should bypass that embedding's closedness (CUE < v0.18 semantics vs v0.18+).
    fn allow_embedding_siblings(&self, default_allow: DefaultAllow) -> bool {
        let default_allow = matches!(default_allow, DefaultAllow::Yes);
        default_allow
    }

    /// Shallowly closes the outermost struct of `val` (for `close(x)`).
    fn apply_close(&self, val: &mut VertexValue, arena: &EvalArena, span: Span);

    /// Shallowly opens the outermost struct of `val` (for `expr...` / `PostfixOpen`),
    /// stripping closedness inherited solely from the opened struct's own `#Definition`.
    fn apply_postfix_open(&self, val: &mut VertexValue, arena: &mut EvalArena);
}

/// Arguments for [`enter_struct_path`].
pub struct CycleDetectorEnterStructPathArgs<'a0> {
    /// The `struct_vertex` argument.
    pub struct_vertex: VertexId,
    /// The `origin_structs` argument.
    pub origin_structs: &'a0 [HirStructId],
    /// The `conjunct_count` argument.
    pub conjunct_count: usize,
    /// The `span` argument.
    pub span: Span,
}

/// Arguments for [`enter_struct_path_with_key`].
pub struct CycleDetectorEnterStructPathWithKeyArgs<'a0> {
    /// The `struct_vertex` argument.
    pub struct_vertex: VertexId,
    /// The `origin_structs` argument.
    pub origin_structs: &'a0 [HirStructId],
    /// The `conjunct_count` argument.
    pub conjunct_count: usize,
    /// The `conjunct_key` argument.
    pub conjunct_key: u64,
    /// The `span` argument.
    pub span: Span,
}

/// Reference and structural cycle detector (`BottomKind::Cycle` vs `BottomKind::StructuralCycle`).
pub trait CycleDetector {
    /// Records entering `vertex` for value evaluation; returns `Err(BottomPayload)` on reference cycle.
    ///
    /// # Errors
    ///
    /// Returns an error if enter vertex fails.
    fn enter_vertex(&mut self, vertex: VertexId, span: Span) -> Result<(), BottomPayload>;

    /// Exits `vertex` after value evaluation completes.
    fn exit_vertex(&mut self, vertex: VertexId);

    /// Records entering a descendant field path on `struct_vertex`; returns `Err` on structural cycle.
    ///
    /// # Errors
    ///
    /// Returns an error if enter struct path fails.
    fn enter_struct_path(
        &mut self,
        args: CycleDetectorEnterStructPathArgs<'_>,
    ) -> Result<(), BottomPayload>;

    /// Records entering a descendant field path with a structural conjunct fingerprint so
    /// distinct user vertices sharing a `#Definition` are distinguished from true cycles.
    ///
    /// # Errors
    ///
    /// Returns an error if enter struct path with key fails.
    fn enter_struct_path_with_key(
        &mut self,
        CycleDetectorEnterStructPathWithKeyArgs {
            struct_vertex,
            origin_structs,
            conjunct_count,
            conjunct_key,
            span,
        }: CycleDetectorEnterStructPathWithKeyArgs<'_>,
    ) -> Result<(), BottomPayload> {
        let _ = conjunct_key;
        self.enter_struct_path(CycleDetectorEnterStructPathArgs {
            struct_vertex,
            origin_structs,
            conjunct_count,
            span,
        })
    }

    /// Exits the descendant field path.
    fn exit_struct_path(&mut self);

    /// Returns `true` if `struct_vertex` is currently active on the structural cycle path.
    fn is_visiting_struct(&self, _struct_vertex: VertexId) -> bool {
        false
    }

    /// Returns `true` if `vertex` is currently active on the value evaluation stack.
    fn is_evaluating(&self, _vertex: VertexId) -> bool {
        false
    }
}

/// Arguments for [`normalize_disjunction`].
pub struct DefaultResolverNormalizeDisjunctionArgs<'a0> {
    /// The `branches` argument.
    pub branches: Vec<(bool, VertexId)>,
    /// The `is_marked_disjunction` argument.
    pub is_marked_disjunction: bool,
    /// The `arena` argument.
    pub arena: &'a0 mut EvalArena,
    /// The `span` argument.
    pub span: Span,
}

/// Arguments for [`normalize_disjunction_with_interner`].
pub struct DefaultResolverNormalizeDisjunctionWithInternerArgs<'a0, 'a1> {
    /// The `branches` argument.
    pub branches: Vec<(bool, VertexId)>,
    /// The `is_marked_disjunction` argument.
    pub is_marked_disjunction: bool,
    /// The `arena` argument.
    pub arena: &'a0 mut EvalArena,
    /// The `interner` argument.
    pub interner: &'a1 FxInterner,
    /// The `span` argument.
    pub span: Span,
}

/// Disjunction and default (`*`) resolver implementing CUE spec rules `U0`–`U2`, `D0`–`D2`, `M0`–`M3`.
pub trait DefaultResolver {
    /// Resolves the unique default branch/vertex of a [`DisjunctionData`], if one exists.
    fn default_vertex(&self, disj: &DisjunctionData) -> Option<VertexId>;

    /// Normalizes a disjunction (pruning hard bottoms, flattening, deduplicating, resolving single branch).
    fn normalize_disjunction(
        &self,
        args: DefaultResolverNormalizeDisjunctionArgs<'_>,
    ) -> VertexValue;

    /// Normalizes a disjunction with access to the label interner so deepest nested field paths
    /// can be preserved when every branch fails.
    fn normalize_disjunction_with_interner(
        &self,
        DefaultResolverNormalizeDisjunctionWithInternerArgs {
            branches,
            is_marked_disjunction,
            arena,
            interner,
            span,
        }: DefaultResolverNormalizeDisjunctionWithInternerArgs<'_, '_>,
    ) -> VertexValue {
        let _ = interner;
        self.normalize_disjunction(DefaultResolverNormalizeDisjunctionArgs {
            branches,
            is_marked_disjunction,
            arena,
            span,
        })
    }
}

/// Arguments for [`expand_struct_comprehension`].
pub struct ComprehensionEngineExpandStructComprehensionArgs {
    /// The `comp` argument.
    pub comp: HirComprehensionId,
    /// The `env` argument.
    pub env: EnvId,
    /// The `target_struct` argument.
    pub target_struct: VertexId,
    /// The `close_mode` argument.
    pub close_mode: CloseMode,
}

/// Engine expanding chained `for`/`if`/`let`/`try` comprehensions in structs and lists.
pub trait ComprehensionEngine {
    /// Expands a comprehension inside a struct, returning produced struct/scalar vertices
    /// (or fallback if 0 iterations occurred).
    ///
    /// # Errors
    ///
    /// Returns an error if expand struct comprehension fails.
    fn expand_struct_comprehension(
        &mut self,
        args: ComprehensionEngineExpandStructComprehensionArgs,
    ) -> Result<Vec<VertexId>, BottomPayload>;

    /// Expands a comprehension inside a list literal, returning element vertices to splice.
    ///
    /// # Errors
    ///
    /// Returns an error if expand list comprehension fails.
    fn expand_list_comprehension(
        &mut self,
        comp: HirComprehensionId,
        env: EnvId,
        close_mode: CloseMode,
    ) -> Result<Vec<VertexId>, BottomPayload>;
}

/// Helper trait summarizing compiled package metadata for `EvalContext`.
pub trait PackageTable {
    /// Looks up package.
    fn lookup_package(&self, hir_pkg: HirPackageId) -> Option<usize>;
}
