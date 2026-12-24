//! Demand-driven CUE evaluation engine implementing [`EvalContext`],
//! [`ComprehensionEngine`], [`Evaluator`], and [`UnifyHelper`].

use crate::traits::ComprehensionEngineExpandStructComprehensionArgs;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

mod comprehension_order;

use rscue_core::{
    BottomKind, CancelToken, CueNumericOps, Diagnostic, FxInterner, Interner, LabelId, LabelKind,
    PkgId, Span, Spanned,
};
use rscue_hir::{
    HirArena, HirBinaryOp, HirComprehensionId, HirExpr, HirExprId, HirPackageId, HirStructId,
    ResolvedRef, ScopeKind, UniverseSymbol,
};
use rscue_parser::FieldConstraint;
use rscue_stdlib::{DefaultStdlibRegistry, StdlibRegistry};
use rustc_hash::{FxHashMap, FxHasher};
use smallvec::SmallVec;

use crate::engine::comprehension_order::PendingArgs;
use crate::error::BottomPayload;
use crate::eval_ops::{
    CompYield, EvalExprWithPoliciesArgs, ExpandComprehensionRawArgs,
    ExpandComprehensionWithPoliciesArgs, LookupLetSlotArgs, MaterializeRegularForDisjunctionArgs,
    MaterializeVertexWithPoliciesArgs, NormalizeCheckedDisjunctionArgs, ResolveTagAttrValueArgs,
    comprehension_tests_bottom, current_allow_siblings, eval_expr_with_policies, eval_universe,
    expand_comprehension_raw, expand_comprehension_with_policies, lookup_let_slot,
    materialize_regular_for_disjunction, materialize_vertex_with_policies, resolve_tag_attr_value,
    walk_env_depth,
};
use crate::graph::{
    BoundConstraint, BuiltinTarget, CloseMode, ClosedSet, Conjunct, ConjunctSource,
    DisjunctionData, DynamicFieldEntry, EnvFrame, EnvId, EvalArena, EvalPackageEntry, EvalState,
    FieldSlot, PatternEntry, ResolvedImportEntry, SlotSource, StructData, Vertex, VertexId,
    VertexValue, merge_field_constraint,
};
use crate::lattice::{
    BranchesEquivalentArgs, CueBoundChecker, CueClosednessPolicy, CueCycleDetector,
    CueDefaultResolver, CueSubsumer, CueUnifier, Promote, branches_equivalent,
    quick_branches_disjoint, unwrap_default_val,
};
use crate::traits::{
    BoundChecker, BoundCheckerCheckBoundArgs, BoundCheckerSimplifyBoundsArgs, ClosednessPolicy,
    ComprehensionEngine, CycleDetector, DefaultResolver,
    DefaultResolverNormalizeDisjunctionWithInternerArgs, EvalContext, Evaluator, Subsumer, Unifier,
    UnifierUnifyValuesArgs, UnifyHelper,
};

/// A struct literal recipe: source struct, environment, closedness, span and two flags.
type Recipe = (HirStructId, EnvId, CloseMode, Span, bool, bool);
/// Cache of synthetic parent-group tags.
type ParentGroupTagCache = FxHashMap<(VertexId, u32, SmallVec<[EnvId; 2]>), VertexId>;
/// A struct branch under construction with its flag and source vertices.
type Branch = (StructData, bool, SmallVec<[VertexId; 2]>);
/// An installed struct with its environment and optional closed-set index.
type InstalledStruct = (HirStructId, EnvId, Option<usize>);
/// Candidate vertices with their default flags, plus whether a default exists.
type EmbeddingChoice = (Vec<(bool, VertexId)>, bool);

/// CLI / API `-t` tag injection entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TagBinding {
    /// `-t key=value`
    KeyValue {
        /// The key.
        key: String,
        /// The value.
        value: String,
    },
    /// `-t key`
    Flag {
        /// The key.
        key: String,
    },
}

impl TagBinding {
    /// Parses a CLI `-t` argument (`"key=val"` or `"key"`).
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        if let Some((k, v)) = raw.split_once('=') {
            Self::KeyValue {
                key: k.to_string(),
                value: v.to_string(),
            }
        } else {
            Self::Flag {
                key: raw.to_string(),
            }
        }
    }
}

/// Deferred cyclic check entry `(target_vertex, span, deferred_conjunct_vertices)`.
pub type PendingCycleCheck = (VertexId, Span, SmallVec<[VertexId; 4]>);

#[derive(Copy, Clone)]
struct ClosedDefEntry {
    value: VertexId,
    epoch: u32,
}

/// Clonable quiescent snapshot of a partially evaluated engine state (e.g. pre-evaluated shared
/// dependency packages) used to seed parallel root worker engines without re-evaluating deps.
pub(crate) struct EngineSnapshot {
    arena: EvalArena,
    packages: Vec<EvalPackageEntry>,
    diagnostics: Vec<Diagnostic>,
    closed_def_cache: FxHashMap<(VertexId, bool), ClosedDefEntry>,
    closed_def_origins: FxHashMap<VertexId, VertexId>,
    unify_memo: FxHashMap<(VertexId, u32, VertexId, u32), VertexId>,
    applied_def_memo: FxHashMap<(VertexId, u32, VertexId, u32), bool>,
    vertex_parent_groups: FxHashMap<VertexId, SmallVec<[EnvId; 2]>>,
    parent_group_tag_cache: ParentGroupTagCache,
    embedding_hosts: FxHashMap<EnvId, EnvId>,
}

/// Core mutable state separated from evaluator policy structs for zero-unsafe static dispatch.
pub struct EngineState<'hir, R> {
    /// The hir.
    pub hir: &'hir mut HirArena,
    pub(crate) sources: Option<&'hir dyn rscue_core::DynSourceMap>,
    /// The arena.
    pub arena: EvalArena,
    /// The stdlib.
    pub stdlib: &'hir R,
    /// The packages.
    pub packages: Vec<EvalPackageEntry>,
    /// The tags.
    pub tags: Vec<TagBinding>,
    /// The inject vars.
    pub inject_vars: bool,
    /// Polled at every vertex and expression; once set, evaluation stops doing work.
    pub cancel: CancelToken,
    /// The diagnostics.
    pub diagnostics: Vec<Diagnostic>,
    /// The active expand.
    pub active_expand: SmallVec<[VertexId; 8]>,
    /// The eval depth.
    pub eval_depth: usize,
    /// The expr depth.
    pub expr_depth: usize,
    /// The current eval vertex.
    pub current_eval_vertex: Option<VertexId>,
    /// The speculative redirects.
    pub speculative_redirects: SmallVec<[(VertexId, VertexId); 4]>,
    pub(crate) speculative_hits: u64,
    /// The eval delegations.
    pub eval_delegations: SmallVec<[(VertexId, VertexId); 4]>,
    /// The transient cycles.
    pub transient_cycles: SmallVec<[VertexId; 16]>,
    /// The pending cycle checks.
    pub pending_cycle_checks: SmallVec<[PendingCycleCheck; 4]>,
    /// The pending cycle dependents.
    pub pending_cycle_dependents: SmallVec<[VertexId; 16]>,
    closed_def_cache: FxHashMap<(VertexId, bool), ClosedDefEntry>,
    pub(crate) closed_def_origins: FxHashMap<VertexId, VertexId>,
    pub(crate) active_def_lookups: SmallVec<[VertexId; 8]>,
    pub(crate) unify_memo: FxHashMap<(VertexId, u32, VertexId, u32), VertexId>,
    pub(crate) applied_def_memo: FxHashMap<(VertexId, u32, VertexId, u32), bool>,
    pub(crate) active_parent_groups: SmallVec<[EnvId; 4]>,
    pub(crate) vertex_parent_groups: FxHashMap<VertexId, SmallVec<[EnvId; 2]>>,
    pub(crate) parent_group_tag_cache: ParentGroupTagCache,
    embedding_hosts: FxHashMap<EnvId, EnvId>,
}

/// Arguments for [`cache_closed_def`].
pub(crate) struct EngineStateCacheClosedDefArgs {
    /// The `source` argument.
    pub(crate) source: VertexId,
    /// The `allow_siblings` argument.
    pub(crate) allow_siblings: bool,
    /// The `epoch` argument.
    pub(crate) epoch: u32,
    /// The `value` argument.
    pub(crate) value: VertexId,
}

/// The `AllowSiblings` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AllowSiblings {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

impl<R> EngineState<'_, R> {
    pub(crate) fn cached_closed_def(
        &self,
        source: VertexId,
        allow_siblings: AllowSiblings,
    ) -> Option<VertexId> {
        let allow_siblings = matches!(allow_siblings, AllowSiblings::Yes);
        let entry = self.closed_def_cache.get(&(source, allow_siblings))?;
        (entry.epoch == self.arena.vertex(source).epoch).then_some(entry.value)
    }

    pub(crate) fn cache_closed_def(
        &mut self,
        EngineStateCacheClosedDefArgs {
            source,
            allow_siblings,
            epoch,
            value,
        }: EngineStateCacheClosedDefArgs,
    ) {
        self.closed_def_cache
            .insert((source, allow_siblings), ClosedDefEntry { value, epoch });
    }

    #[inline]
    pub(crate) fn resolve_speculative(&mut self, mut id: VertexId) -> VertexId {
        if self.speculative_redirects.is_empty() {
            return id;
        }
        for _ in 0..8 {
            if let Some(&(_, to)) = self
                .speculative_redirects
                .iter()
                .rev()
                .find(|&&(from, _)| from == id)
            {
                self.speculative_hits = self.speculative_hits.wrapping_add(1);
                id = to;
            } else {
                break;
            }
        }
        id
    }
}

/// Core evaluation engine parameterized statically over [`Unifier`], [`BoundChecker`],
/// [`ClosednessPolicy`], [`CycleDetector`], and [`DefaultResolver`].
pub struct CueEvalEngine<
    'hir,
    R = DefaultStdlibRegistry,
    U = CueUnifier,
    B = CueBoundChecker,
    C = CueClosednessPolicy,
    CD = CueCycleDetector,
    DR = CueDefaultResolver,
> {
    /// The state.
    pub state: EngineState<'hir, R>,
    /// The unifier.
    pub unifier: U,
    /// The bound checker.
    pub bound_checker: B,
    /// The closedness.
    pub closedness: C,
    /// The cycle detector.
    pub cycle_detector: CD,
    /// The default resolver.
    pub default_resolver: DR,
}

/// Arguments for [`new`].
pub struct CueEvalEngineNewArgs<'hir, R: StdlibRegistry> {
    /// The `hir` argument.
    pub hir: &'hir mut HirArena,
    /// The `stdlib` argument.
    pub stdlib: &'hir R,
    /// The `tags` argument.
    pub tags: Vec<TagBinding>,
    /// The `inject_vars` argument.
    pub inject_vars: bool,
    /// The `promote_float_bounds` argument.
    pub promote_float_bounds: bool,
}

/// Arguments for [`from_snapshot`].
pub(crate) struct CueEvalEngineFromSnapshotArgs<'a0, 'hir, R: StdlibRegistry> {
    /// The `hir` argument.
    pub(crate) hir: &'hir mut HirArena,
    /// The `stdlib` argument.
    pub(crate) stdlib: &'hir R,
    /// The `snapshot` argument.
    pub(crate) snapshot: &'a0 EngineSnapshot,
    /// The `tags` argument.
    pub(crate) tags: Vec<TagBinding>,
    /// The `inject_vars` argument.
    pub(crate) inject_vars: bool,
    /// The `promote_float_bounds` argument.
    pub(crate) promote_float_bounds: bool,
}

impl<'hir, R: StdlibRegistry>
    CueEvalEngine<
        'hir,
        R,
        CueUnifier,
        CueBoundChecker,
        CueClosednessPolicy,
        CueCycleDetector,
        CueDefaultResolver,
    >
{
    /// Creates a [`CueEvalEngine`] with default CUE policies.
    #[must_use]
    pub fn new(
        CueEvalEngineNewArgs {
            hir,
            stdlib,
            tags,
            inject_vars,
            promote_float_bounds,
        }: CueEvalEngineNewArgs<'hir, R>,
    ) -> Self {
        let arena = EvalArena::with_capacity_hint(hir.expr_count());
        let bound_checker = CueBoundChecker::with_float_promotion(if promote_float_bounds {
            Promote::Yes
        } else {
            Promote::No
        });
        let unifier =
            CueUnifier::with_policies(bound_checker, CueClosednessPolicy, CueDefaultResolver);
        Self {
            state: EngineState {
                hir,
                sources: None,
                arena,
                stdlib,
                packages: Vec::new(),
                tags,
                inject_vars,
                cancel: CancelToken::default(),
                diagnostics: Vec::new(),
                active_expand: SmallVec::new(),
                eval_depth: 0,
                expr_depth: 0,
                current_eval_vertex: None,
                speculative_redirects: SmallVec::new(),
                speculative_hits: 0,
                eval_delegations: SmallVec::new(),
                transient_cycles: SmallVec::new(),
                pending_cycle_checks: SmallVec::new(),
                pending_cycle_dependents: SmallVec::new(),
                closed_def_cache: FxHashMap::default(),
                closed_def_origins: FxHashMap::default(),
                active_def_lookups: SmallVec::new(),
                unify_memo: FxHashMap::default(),
                applied_def_memo: FxHashMap::default(),
                active_parent_groups: SmallVec::new(),
                vertex_parent_groups: FxHashMap::default(),
                parent_group_tag_cache: FxHashMap::default(),
                embedding_hosts: FxHashMap::default(),
            },
            unifier,
            bound_checker,
            closedness: CueClosednessPolicy,
            cycle_detector: CueCycleDetector::new(),
            default_resolver: CueDefaultResolver,
        }
    }

    pub(crate) fn snapshot(&self) -> EngineSnapshot {
        EngineSnapshot {
            arena: self.state.arena.clone(),
            packages: self.state.packages.clone(),
            diagnostics: self.state.diagnostics.clone(),
            closed_def_cache: self.state.closed_def_cache.clone(),
            closed_def_origins: self.state.closed_def_origins.clone(),
            unify_memo: self.state.unify_memo.clone(),
            applied_def_memo: self.state.applied_def_memo.clone(),
            vertex_parent_groups: self.state.vertex_parent_groups.clone(),
            parent_group_tag_cache: self.state.parent_group_tag_cache.clone(),
            embedding_hosts: self.state.embedding_hosts.clone(),
        }
    }

    pub(crate) fn from_snapshot(
        CueEvalEngineFromSnapshotArgs {
            hir,
            stdlib,
            snapshot,
            tags,
            inject_vars,
            promote_float_bounds,
        }: CueEvalEngineFromSnapshotArgs<'_, 'hir, R>,
    ) -> Self {
        let bound_checker = CueBoundChecker::with_float_promotion(if promote_float_bounds {
            Promote::Yes
        } else {
            Promote::No
        });
        let unifier =
            CueUnifier::with_policies(bound_checker, CueClosednessPolicy, CueDefaultResolver);
        Self {
            state: EngineState {
                hir,
                sources: None,
                arena: snapshot.arena.clone(),
                stdlib,
                packages: snapshot.packages.clone(),
                tags,
                inject_vars,
                cancel: CancelToken::default(),
                diagnostics: snapshot.diagnostics.clone(),
                active_expand: SmallVec::new(),
                eval_depth: 0,
                expr_depth: 0,
                current_eval_vertex: None,
                speculative_redirects: SmallVec::new(),
                speculative_hits: 0,
                eval_delegations: SmallVec::new(),
                transient_cycles: SmallVec::new(),
                pending_cycle_checks: SmallVec::new(),
                pending_cycle_dependents: SmallVec::new(),
                closed_def_cache: snapshot.closed_def_cache.clone(),
                closed_def_origins: snapshot.closed_def_origins.clone(),
                active_def_lookups: SmallVec::new(),
                unify_memo: snapshot.unify_memo.clone(),
                applied_def_memo: snapshot.applied_def_memo.clone(),
                active_parent_groups: SmallVec::new(),
                vertex_parent_groups: snapshot.vertex_parent_groups.clone(),
                parent_group_tag_cache: snapshot.parent_group_tag_cache.clone(),
                embedding_hosts: snapshot.embedding_hosts.clone(),
            },
            unifier,
            bound_checker,
            closedness: CueClosednessPolicy,
            cycle_detector: CueCycleDetector::new(),
            default_resolver: CueDefaultResolver,
        }
    }
}

impl<R, U, B, C, CD, DR> EvalContext for CueEvalEngine<'_, R, U, B, C, CD, DR>
where
    R: StdlibRegistry,
{
    #[inline]
    fn hir(&self) -> &HirArena {
        self.state.hir
    }

    #[inline]
    fn interner(&self) -> &FxInterner {
        self.state.hir.interner()
    }

    #[inline]
    fn arena(&self) -> &EvalArena {
        &self.state.arena
    }

    #[inline]
    fn arena_mut(&mut self) -> &mut EvalArena {
        &mut self.state.arena
    }

    #[inline]
    fn stdlib(&self) -> &dyn StdlibRegistry {
        self.state.stdlib
    }

    #[inline]
    fn package_entry(&self, idx: usize) -> Option<&EvalPackageEntry> {
        self.state.packages.get(idx)
    }

    fn emit_diagnostic(&mut self, diag: Diagnostic) {
        self.state.diagnostics.push(diag);
    }

    fn diagnostics(&self) -> &[Diagnostic] {
        &self.state.diagnostics
    }
}

impl<R, U, B, C, CD, DR> Evaluator for CueEvalEngine<'_, R, U, B, C, CD, DR>
where
    R: StdlibRegistry,
    U: Unifier,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    fn eval_package(&mut self, pkg_idx: usize) -> VertexId {
        let root_vid = self.state.packages[pkg_idx].root_vertex;
        let v = self.eval_vertex(root_vid);
        self.materialize_recursive(v);
        v
    }

    fn eval_expr(&mut self, expr: HirExprId, env: EnvId, close_mode: CloseMode) -> VertexId {
        self.eval_expr_impl(expr, env, close_mode)
    }

    fn eval_vertex(&mut self, vertex: VertexId) -> VertexId {
        self.eval_vertex_inner(vertex);
        vertex
    }

    fn materialize_recursive(&mut self, vertex: VertexId) {
        self.materialize_vertex_rec(vertex, 0);
    }
}

/// Bridge exposing `CueEvalEngine` to `Unifier::unify_values` without borrowing `self.unifier`.
struct EngineUnifyBridge<'a, 'hir, R, B, C, CD, DR> {
    state: &'a mut EngineState<'hir, R>,
    bound_checker: &'a B,
    closedness: &'a C,
    cycle_detector: &'a mut CD,
    default_resolver: &'a DR,
    unifier: &'a dyn Unifier,
}

impl<R, B, C, CD, DR> UnifyHelper for EngineUnifyBridge<'_, '_, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    #[inline]
    fn arena(&self) -> &EvalArena {
        &self.state.arena
    }

    #[inline]
    fn arena_mut(&mut self) -> &mut EvalArena {
        &mut self.state.arena
    }

    #[inline]
    fn interner(&self) -> &FxInterner {
        self.state.hir.interner()
    }

    #[inline]
    fn arena_and_interner_mut(&mut self) -> (&mut EvalArena, &FxInterner) {
        (&mut self.state.arena, self.state.hir.interner())
    }

    fn eval_vertex_id(&mut self, id: VertexId) -> VertexId {
        eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
            id,
            state: self.state,
            unifier: self.unifier,
            bound_checker: self.bound_checker,
            closedness: self.closedness,
            cycle_detector: self.cycle_detector,
            default_resolver: self.default_resolver,
        });
        id
    }

    fn clone_vertex(&mut self, id: VertexId) -> VertexId {
        let v = self.state.arena.vertex(id).clone();
        self.state.arena.alloc_vertex(v)
    }

    fn materialize_for_disjunction_check(&mut self, id: VertexId) {
        {
            let v = self.state.arena.vertex(id);
            if v.state == EvalState::Evaluated
                && !matches!(v.value, VertexValue::Struct(_) | VertexValue::List(_))
            {
                return;
            }
        }
        let mut pushed_count = 0usize;
        let mut cur_opt = self.state.current_eval_vertex;
        let max_steps = self.state.eval_delegations.len() + 1;
        let mut steps = 0usize;
        while let Some(target) = cur_opt {
            if steps >= max_steps {
                break;
            }
            steps += 1;
            if target != id {
                self.state.speculative_redirects.push((target, id));
                pushed_count += 1;
            }
            cur_opt = self
                .state
                .eval_delegations
                .iter()
                .rev()
                .find(|&&(child, _)| child == target)
                .map(|&(_, parent)| parent);
        }
        materialize_regular_for_disjunction(MaterializeRegularForDisjunctionArgs {
            id,
            depth: 0,
            state: self.state,
            unifier: self.unifier,
            bound_checker: self.bound_checker,
            closedness: self.closedness,
            cycle_detector: self.cycle_detector,
            default_resolver: self.default_resolver,
        });
        for _ in 0..pushed_count {
            self.state.speculative_redirects.pop();
        }
    }

    fn unify_vertices(&mut self, lhs: VertexId, rhs: VertexId, span: Span) -> VertexId {
        unify_vertices_with_policies(UnifyVerticesWithPoliciesArgs {
            lhs,
            rhs,
            span,
            state: self.state,
            unifier: self.unifier,
            bound_checker: self.bound_checker,
            closedness: self.closedness,
            cycle_detector: self.cycle_detector,
            default_resolver: self.default_resolver,
        })
    }

    fn check_bound_vs_value(
        &mut self,
        bound: &BoundConstraint,
        val: &VertexValue,
        span: Span,
    ) -> Result<(), BottomPayload> {
        self.bound_checker.check_bound(BoundCheckerCheckBoundArgs {
            bound,
            val,
            arena: &mut self.state.arena,
            span,
        })
    }

    fn simplify_bounds(
        &mut self,
        bounds: &[BoundConstraint],
        span: Span,
    ) -> Result<Vec<BoundConstraint>, BottomPayload> {
        self.bound_checker
            .simplify_bounds(BoundCheckerSimplifyBoundsArgs {
                bounds,
                is_int_only: false,
                arena: &mut self.state.arena,
                span,
            })
    }

    fn check_closedness_on_struct(&mut self, st: &mut StructData, span: Span) {
        check_struct_closedness_with_policies(CheckStructClosednessWithPoliciesArgs {
            st,
            span,
            state: self.state,
            unifier: self.unifier,
            bound_checker: self.bound_checker,
            closedness: self.closedness,
            cycle_detector: self.cycle_detector,
            default_resolver: self.default_resolver,
        });
    }

    fn apply_patterns_to_fields(
        &mut self,
        patterns: &[PatternEntry],
        fields: &mut [FieldSlot],
        span: Span,
    ) {
        apply_patterns_with_policies(ApplyPatternsWithPoliciesArgs {
            patterns,
            fields,
            span,
            state: self.state,
            unifier: self.unifier,
            bound_checker: self.bound_checker,
            closedness: self.closedness,
            cycle_detector: self.cycle_detector,
            default_resolver: self.default_resolver,
        });
    }

    fn propagate_parent_groups(&mut self, vid: VertexId, groups: &[EnvId], span: Span) -> VertexId {
        attach_parent_groups_to_vertex(AttachParentGroupsToVertexArgs {
            vid,
            groups,
            state: self.state,
            span,
        })
    }
}

pub(crate) fn collect_parent_groups<R: StdlibRegistry>(
    env: EnvId,
    state: &EngineState<'_, R>,
) -> SmallVec<[EnvId; 2]> {
    let mut out: SmallVec<[EnvId; 2]> = SmallVec::new();
    if let Some(cg) = state.arena.env(env).closed_group {
        out.push(cg);
    }
    for &g in &state.active_parent_groups {
        if !out.contains(&g) {
            out.push(g);
        }
    }
    out
}

/// Arguments for [`attach_parent_groups_to_vertex`].
pub(crate) struct AttachParentGroupsToVertexArgs<'a0, 'a1, 'a2, R: StdlibRegistry> {
    /// The `vid` argument.
    pub(crate) vid: VertexId,
    /// The `groups` argument.
    pub(crate) groups: &'a0 [EnvId],
    /// The `state` argument.
    pub(crate) state: &'a1 mut EngineState<'a2, R>,
    /// The `span` argument.
    pub(crate) span: Span,
}

pub(crate) fn attach_parent_groups_to_vertex<R: StdlibRegistry>(
    AttachParentGroupsToVertexArgs {
        vid,
        groups,
        state,
        span,
    }: AttachParentGroupsToVertexArgs<'_, '_, '_, R>,
) -> VertexId {
    if groups.is_empty() {
        return vid;
    }
    let can_cache = state.arena.vertex(vid).state == EvalState::Evaluated
        && state.speculative_redirects.is_empty()
        && state.transient_cycles.is_empty()
        && state.pending_cycle_checks.is_empty();
    let v_epoch = state.arena.vertex(vid).epoch;
    let key = if can_cache {
        let mut kg: SmallVec<[EnvId; 2]> = SmallVec::from_slice(groups);
        kg.sort_by_key(|e| e.raw());
        kg.dedup();
        let k = (vid, v_epoch, kg);
        if let Some(&cached) = state.parent_group_tag_cache.get(&k) {
            return cached;
        }
        Some(k)
    } else {
        None
    };
    let mut memo: FxHashMap<VertexId, VertexId> = FxHashMap::default();
    let out = attach_parent_groups_inner(AttachParentGroupsInnerArgs {
        vid,
        groups,
        state,
        span,
        memo: &mut memo,
        depth: 0,
    });
    if let Some(k) = key {
        state.parent_group_tag_cache.insert(k, out);
    }
    out
}

struct AttachParentGroupsInnerArgs<'a0, 'a1, 'a2, 'a3, R: StdlibRegistry> {
    vid: VertexId,
    groups: &'a0 [EnvId],
    state: &'a1 mut EngineState<'a2, R>,
    span: Span,
    memo: &'a3 mut FxHashMap<VertexId, VertexId>,
    depth: u8,
}

fn attach_parent_groups_inner<R: StdlibRegistry>(
    AttachParentGroupsInnerArgs {
        vid,
        groups,
        state,
        span,
        memo,
        depth,
    }: AttachParentGroupsInnerArgs<'_, '_, '_, '_, R>,
) -> VertexId {
    if depth > 64 {
        return vid;
    }
    if let Some(&mapped) = memo.get(&vid) {
        return mapped;
    }
    memo.insert(vid, vid);

    let (v_state, v_val) = {
        let v = state.arena.vertex(vid);
        // Only containers are rewritten below; avoid deep-cloning scalar payloads.
        let val = match &v.value {
            VertexValue::Struct(a) => VertexValue::Struct(Arc::clone(a)),
            VertexValue::List(a) => VertexValue::List(Arc::clone(a)),
            VertexValue::Disjunction(a) => VertexValue::Disjunction(Arc::clone(a)),
            _ if v.state == EvalState::Evaluated => return vid,
            _ => VertexValue::Top,
        };
        (v.state, val)
    };
    if v_state != EvalState::Evaluated {
        let mut merged: SmallVec<[EnvId; 2]> = state
            .vertex_parent_groups
            .get(&vid)
            .cloned()
            .unwrap_or_default();
        let conjs = &state.arena.vertex(vid).conjuncts;
        let mut added = false;
        for &g in groups {
            let already_own_group = !conjs.is_empty()
                && conjs
                    .iter()
                    .all(|c| c.env == g || state.arena.env(c.env).closed_group == Some(g));
            if !already_own_group && !merged.contains(&g) {
                merged.push(g);
                added = true;
            }
        }
        if !added {
            return vid;
        }
        let copy_v = state.arena.vertex(vid).clone();
        let copy_vid = state.arena.alloc_vertex(copy_v);
        state.vertex_parent_groups.insert(copy_vid, merged);
        memo.insert(vid, copy_vid);
        return copy_vid;
    }

    let out = match v_val {
        VertexValue::Struct(st_arc) => {
            let cs_needs = st_arc.closed_sets.iter().any(|cs| {
                groups
                    .iter()
                    .any(|&g| cs.closed_group != Some(g) && !cs.parent_groups.contains(&g))
            });
            let mut new_fields: Option<Vec<FieldSlot>> = None;
            for (idx, f) in st_arc.fields.iter().enumerate() {
                if !f.label.is_regular() {
                    continue;
                }
                let child_state = state.arena.vertex(f.value).state;
                let maybe_container = child_state != EvalState::Evaluated
                    || matches!(
                        &state.arena.vertex(f.value).value,
                        VertexValue::Struct(_) | VertexValue::List(_) | VertexValue::Disjunction(_)
                    );
                if !maybe_container {
                    continue;
                }
                let mapped_child = attach_parent_groups_inner(AttachParentGroupsInnerArgs {
                    vid: f.value,
                    groups,
                    state,
                    span,
                    memo,
                    depth: depth.saturating_add(1),
                });
                if mapped_child != f.value {
                    let fields_vec = new_fields.get_or_insert_with(|| st_arc.fields.clone());
                    fields_vec[idx].value = mapped_child;
                }
            }
            if !cs_needs && new_fields.is_none() {
                return vid;
            }
            let mut st = (*st_arc).clone();
            if cs_needs {
                for cs in &mut st.closed_sets {
                    for &g in groups {
                        if cs.closed_group != Some(g) && !cs.parent_groups.contains(&g) {
                            cs.parent_groups.push(g);
                        }
                    }
                }
            }
            if let Some(fields) = new_fields {
                st.fields = fields;
                st.field_index = None;
            }
            let orig_v = state.arena.vertex(vid);
            let mut new_v = Vertex::new(span);
            new_v.value = VertexValue::struct_val(st);
            new_v.state = EvalState::Evaluated;
            new_v.conjuncts.clone_from(&orig_v.conjuncts);
            new_v.origin_structs.clone_from(&orig_v.origin_structs);
            state.arena.alloc_vertex(new_v)
        }
        VertexValue::List(list_arc) => {
            let mut changed = false;
            let mut new_elems = list_arc.elems.clone();
            for elem_slot in &mut new_elems {
                let mapped = attach_parent_groups_inner(AttachParentGroupsInnerArgs {
                    vid: *elem_slot,
                    groups,
                    state,
                    span,
                    memo,
                    depth: depth.saturating_add(1),
                });
                if mapped != *elem_slot {
                    *elem_slot = mapped;
                    changed = true;
                }
            }
            let new_open_elem = match list_arc.open_elem {
                Some(oe) => {
                    let mapped = attach_parent_groups_inner(AttachParentGroupsInnerArgs {
                        vid: oe,
                        groups,
                        state,
                        span,
                        memo,
                        depth: depth.saturating_add(1),
                    });
                    if mapped != oe {
                        changed = true;
                    }
                    Some(mapped)
                }
                None => None,
            };
            if !changed {
                return vid;
            }
            let new_val = VertexValue::list_val(crate::graph::ListData {
                elems: new_elems,
                is_open: list_arc.is_open,
                open_elem: new_open_elem,
                validators: list_arc.validators.clone(),
            });
            let orig_v = state.arena.vertex(vid);
            let mut new_v = Vertex::new(span);
            new_v.value = new_val;
            new_v.state = EvalState::Evaluated;
            new_v.conjuncts.clone_from(&orig_v.conjuncts);
            new_v.origin_structs.clone_from(&orig_v.origin_structs);
            state.arena.alloc_vertex(new_v)
        }
        VertexValue::Disjunction(d_arc) => {
            let mut changed = false;
            let mut new_variants = SmallVec::with_capacity(d_arc.variants.len());
            let mut new_default = d_arc.default_vertex;
            for b in &d_arc.variants {
                let tagged = attach_parent_groups_inner(AttachParentGroupsInnerArgs {
                    vid: b.vertex,
                    groups,
                    state,
                    span,
                    memo,
                    depth: depth.saturating_add(1),
                });
                if tagged != b.vertex {
                    changed = true;
                    if new_default == Some(b.vertex) {
                        new_default = Some(tagged);
                    }
                }
                new_variants.push(crate::graph::DisjunctBranch {
                    is_default: b.is_default,
                    vertex: tagged,
                });
            }
            if !changed {
                return vid;
            }
            let new_val = VertexValue::disj_val(crate::graph::DisjunctionData {
                variants: new_variants,
                default_vertex: new_default,
                has_marked_default: d_arc.has_marked_default,
            });
            let orig_v = state.arena.vertex(vid);
            let mut new_v = Vertex::new(span);
            new_v.value = new_val;
            new_v.state = EvalState::Evaluated;
            new_v.conjuncts.clone_from(&orig_v.conjuncts);
            new_v.origin_structs.clone_from(&orig_v.origin_structs);
            state.arena.alloc_vertex(new_v)
        }
        _ => vid,
    };
    if out != vid {
        memo.insert(vid, out);
    }
    out
}

fn struct_has_evaluated_field_hard_bottom(target_vid: VertexId, arena: &EvalArena) -> bool {
    let VertexValue::Struct(st) = &arena.vertex(target_vid).value else {
        return false;
    };
    st.fields.iter().any(|f| {
        if !f.label.is_regular() || f.constraint == FieldConstraint::Optional {
            return false;
        }
        let fv = arena.vertex(f.value);
        fv.state == EvalState::Evaluated
            && crate::lattice::has_hard_bottom_recursive(&fv.value, arena)
    })
}

/// Arguments for [`add_root_overlay`].
pub struct CueEvalEngineAddRootOverlayArgs {
    /// The index of the package whose root receives the overlay.
    pub pkg_idx: usize,
    /// The compiled overlay.
    pub overlay: HirPackageId,
    /// The package whose hidden fields the overlay's hidden labels name.
    pub overlay_pkg_id: PkgId,
}

/// Arguments for [`register_package`].
pub struct CueEvalEngineRegisterPackageArgs {
    /// The `canonical_key` argument.
    pub canonical_key: String,
    /// The `pkg_id` argument.
    pub pkg_id: PkgId,
    /// The `hir_pkg` argument.
    pub hir_pkg: HirPackageId,
    /// The `allow_embedding_siblings` argument.
    pub allow_embedding_siblings: bool,
    /// The `import_targets` argument.
    pub import_targets: FxHashMap<String, ResolvedImportEntry>,
}

impl<R, U, B, C, CD, DR> CueEvalEngine<'_, R, U, B, C, CD, DR>
where
    R: StdlibRegistry,
    U: Unifier,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    /// Registers a compiled [`HirPackageId`] before evaluation begins.
    pub fn register_package(
        &mut self,
        CueEvalEngineRegisterPackageArgs {
            canonical_key,
            pkg_id,
            hir_pkg,
            allow_embedding_siblings,
            import_targets,
        }: CueEvalEngineRegisterPackageArgs,
    ) -> usize {
        let pkg_idx = self.state.packages.len();
        let pkg = self.state.hir.package(hir_pkg).clone();
        let root_vertex = self.state.arena.alloc_vertex(Vertex::new(pkg.span));
        let root_env = self.state.arena.alloc_env(EnvFrame {
            kind: ScopeKind::PackageRoot,
            parent: None,
            vertex: Some(root_vertex),
            pkg_id,
            eval_pkg: Some(pkg_idx),
            hir_struct: Some(pkg.root_struct),
            lets: SmallVec::new(),
            aliases: SmallVec::new(),
            close_mode: CloseMode::Open,
            closed_group: None,
        });
        self.state
            .arena
            .vertex_mut(root_vertex)
            .conjuncts
            .push(Conjunct {
                env: root_env,
                source: ConjunctSource::Struct(pkg.root_struct),
                close_mode: CloseMode::Open,
                span: pkg.span,
                caller_env: None,
            });
        self.state.packages.push(EvalPackageEntry {
            canonical_key,
            pkg_id,
            hir_pkg,
            root_vertex,
            root_env,
            allow_embedding_siblings,
            import_targets,
        });
        pkg_idx
    }

    /// Unifies the struct of `overlay` into the root of package `pkg_idx`
    /// before it is evaluated. `overlay_pkg_id` scopes the hidden labels the
    /// overlay names: they are the hidden fields of that package.
    pub fn add_root_overlay(
        &mut self,
        CueEvalEngineAddRootOverlayArgs {
            pkg_idx,
            overlay,
            overlay_pkg_id,
        }: CueEvalEngineAddRootOverlayArgs,
    ) {
        let overlay_pkg = self.state.hir.package(overlay).clone();
        let root_vertex = self.state.packages[pkg_idx].root_vertex;
        let env = self.state.arena.alloc_env(EnvFrame {
            kind: ScopeKind::PackageRoot,
            parent: None,
            vertex: Some(root_vertex),
            pkg_id: overlay_pkg_id,
            eval_pkg: Some(pkg_idx),
            hir_struct: Some(overlay_pkg.root_struct),
            lets: SmallVec::new(),
            aliases: SmallVec::new(),
            close_mode: CloseMode::Open,
            closed_group: None,
        });
        self.state
            .arena
            .vertex_mut(root_vertex)
            .conjuncts
            .push(Conjunct {
                env,
                source: ConjunctSource::Struct(overlay_pkg.root_struct),
                close_mode: CloseMode::Open,
                span: overlay_pkg.span,
                caller_env: None,
            });
    }

    /// Evaluates vertex inner.
    pub fn eval_vertex_inner(&mut self, id: VertexId) {
        eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
            id,
            state: &mut self.state,
            unifier: &self.unifier,
            bound_checker: &self.bound_checker,
            closedness: &self.closedness,
            cycle_detector: &mut self.cycle_detector,
            default_resolver: &self.default_resolver,
        });
    }

    fn eval_expr_impl(&mut self, expr: HirExprId, env: EnvId, close_mode: CloseMode) -> VertexId {
        eval_expr_with_policies(EvalExprWithPoliciesArgs {
            expr_id: expr,
            env,
            close_mode,
            state: &mut self.state,
            unifier: &self.unifier,
            bound_checker: &self.bound_checker,
            closedness: &self.closedness,
            cycle_detector: &mut self.cycle_detector,
            default_resolver: &self.default_resolver,
        })
    }

    fn materialize_vertex_rec(&mut self, id: VertexId, depth: usize) {
        materialize_vertex_with_policies(MaterializeVertexWithPoliciesArgs {
            id,
            depth,
            state: &mut self.state,
            unifier: &self.unifier,
            bound_checker: &self.bound_checker,
            closedness: &self.closedness,
            cycle_detector: &mut self.cycle_detector,
            default_resolver: &self.default_resolver,
        });
    }
}

impl<R, U, B, C, CD, DR> ComprehensionEngine for CueEvalEngine<'_, R, U, B, C, CD, DR>
where
    R: StdlibRegistry,
    U: Unifier,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    fn expand_struct_comprehension(
        &mut self,
        ComprehensionEngineExpandStructComprehensionArgs {
            comp,
            env,
            target_struct,
            close_mode,
        }: ComprehensionEngineExpandStructComprehensionArgs,
    ) -> Result<Vec<VertexId>, BottomPayload> {
        let _ = target_struct;
        expand_comprehension_with_policies(ExpandComprehensionWithPoliciesArgs {
            comp_id: comp,
            env,
            close_mode,
            state: &mut self.state,
            unifier: &self.unifier,
            bound_checker: &self.bound_checker,
            closedness: &self.closedness,
            cycle_detector: &mut self.cycle_detector,
            default_resolver: &self.default_resolver,
        })
    }

    fn expand_list_comprehension(
        &mut self,
        comp: HirComprehensionId,
        env: EnvId,
        close_mode: CloseMode,
    ) -> Result<Vec<VertexId>, BottomPayload> {
        expand_comprehension_with_policies(ExpandComprehensionWithPoliciesArgs {
            comp_id: comp,
            env,
            close_mode,
            state: &mut self.state,
            unifier: &self.unifier,
            bound_checker: &self.bound_checker,
            closedness: &self.closedness,
            cycle_detector: &mut self.cycle_detector,
            default_resolver: &self.default_resolver,
        })
    }
}

// ============================================================================
// Core Policy-Parameterized Evaluation Functions
// ============================================================================

/// Arguments for [`call_unifier`].
pub(crate) struct CallUnifierArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    /// The `lhs` argument.
    pub(crate) lhs: &'a0 VertexValue,
    /// The `rhs` argument.
    pub(crate) rhs: &'a1 VertexValue,
    /// The `lhs_vid` argument.
    pub(crate) lhs_vid: Option<VertexId>,
    /// The `rhs_vid` argument.
    pub(crate) rhs_vid: Option<VertexId>,
    /// The `span` argument.
    pub(crate) span: Span,
    /// The `state` argument.
    pub(crate) state: &'a2 mut EngineState<'a3, R>,
    /// The `unifier` argument.
    pub(crate) unifier: &'a4 dyn Unifier,
    /// The `bound_checker` argument.
    pub(crate) bound_checker: &'a5 B,
    /// The `closedness` argument.
    pub(crate) closedness: &'a6 C,
    /// The `cycle_detector` argument.
    pub(crate) cycle_detector: &'a7 mut CD,
    /// The `default_resolver` argument.
    pub(crate) default_resolver: &'a8 DR,
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn call_unifier<R, B, C, CD, DR>(
    CallUnifierArgs {
        lhs,
        rhs,
        lhs_vid,
        rhs_vid,
        span,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: CallUnifierArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) -> VertexValue
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    let mut bridge = EngineUnifyBridge {
        state,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
        unifier,
    };
    unifier.unify_values(UnifierUnifyValuesArgs {
        lhs,
        rhs,
        lhs_vid,
        rhs_vid,
        span,
        ctx: &mut bridge,
    })
}

#[inline]
fn hash_env_lexical<R>(mut env_id: EnvId, state: &EngineState<'_, R>, h: &mut FxHasher) {
    loop {
        let f = state.arena.env(env_id);
        match f.kind {
            ScopeKind::ComprehensionClause | ScopeKind::Pattern | ScopeKind::ValueAlias => {
                1u8.hash(h);
                env_id.raw().hash(h);
            }
            ScopeKind::List => {
                4u8.hash(h);
                f.pkg_id.raw().hash(h);
            }
            ScopeKind::Struct => {
                2u8.hash(h);
                f.hir_struct.map(|s| s.raw()).hash(h);
                f.pkg_id.raw().hash(h);
            }
            ScopeKind::PackageRoot => {
                3u8.hash(h);
                f.pkg_id.raw().hash(h);
                break;
            }
        }
        let Some(p) = f.parent else { break };
        env_id = p;
    }
}

pub(crate) fn compute_conjunct_key<R>(conjuncts: &[Conjunct], state: &EngineState<'_, R>) -> u64 {
    let mut h = FxHasher::default();
    conjuncts.len().hash(&mut h);
    for c in conjuncts {
        match &c.source {
            ConjunctSource::Struct(sid) => {
                0u8.hash(&mut h);
                sid.raw().hash(&mut h);
            }
            ConjunctSource::Expr(eid) => {
                1u8.hash(&mut h);
                eid.raw().hash(&mut h);
            }
            ConjunctSource::Vertex(vid) => {
                2u8.hash(&mut h);
                vid.raw().hash(&mut h);
            }
            ConjunctSource::Value(val) => {
                3u8.hash(&mut h);
                std::mem::discriminant(&**val).hash(&mut h);
            }
        }
        hash_env_lexical(c.env, state, &mut h);
    }
    h.finish()
}

pub(crate) fn compute_recipes_conjunct_key<R>(
    recipes: &[Recipe],
    extra: &[VertexId],
    state: &EngineState<'_, R>,
) -> u64 {
    let mut h = FxHasher::default();
    (recipes.len() + extra.len()).hash(&mut h);
    for &(sid, env, _, _, _, _) in recipes {
        0u8.hash(&mut h);
        sid.raw().hash(&mut h);
        hash_env_lexical(env, state, &mut h);
    }
    let fallback_env = recipes.first().map_or_else(|| EnvId::from_raw(0), |r| r.1);
    for &ev in extra {
        2u8.hash(&mut h);
        ev.raw().hash(&mut h);
        let ev_env = state
            .arena
            .vertex(ev)
            .conjuncts
            .first()
            .map_or(fallback_env, |c| c.env);
        hash_env_lexical(ev_env, state, &mut h);
    }
    h.finish()
}

fn contains_cycle_bottom(val: &VertexValue, arena: &EvalArena, depth: u8) -> bool {
    if depth > 8 {
        return false;
    }
    match val {
        VertexValue::Bottom(b) => b.kind == BottomKind::Cycle,
        VertexValue::Struct(st) => {
            if let Some(sc) = &st.embedded_scalar
                && contains_cycle_bottom(sc, arena, depth + 1)
            {
                return true;
            }
            st.fields.iter().any(|f| {
                f.constraint != FieldConstraint::Optional
                    && contains_cycle_bottom(&arena.vertex(f.value).value, arena, depth + 1)
            })
        }
        VertexValue::List(l) => l
            .elems
            .iter()
            .any(|&e| contains_cycle_bottom(&arena.vertex(e).value, arena, depth + 1)),
        VertexValue::Disjunction(d) => d
            .default_vertex
            .is_some_and(|dv| contains_cycle_bottom(&arena.vertex(dv).value, arena, depth + 1)),
        _ => false,
    }
}

fn is_pure_def_leaf_expr(eid: HirExprId, hir: &HirArena) -> bool {
    match hir.expr(eid) {
        HirExpr::Ref {
            reference: ResolvedRef::Field { label, .. },
            ..
        }
        | HirExpr::Selector { label, .. } => label.is_definition(),
        HirExpr::Disjunction { arms, .. } => hir
            .disjunction_arms(*arms)
            .iter()
            .all(|arm| is_pure_def_leaf_expr(arm.expr, hir)),
        HirExpr::Binary {
            op: HirBinaryOp::And,
            lhs,
            rhs,
            ..
        } => is_pure_def_leaf_expr(*lhs, hir) && is_pure_def_leaf_expr(*rhs, hir),
        HirExpr::Struct { struct_id, .. } => {
            let hs = hir.hir_struct(*struct_id);
            hs.embeddings.is_empty()
                && hs.comprehensions.is_empty()
                && hs.patterns.is_empty()
                && hs.dynamic_fields.is_empty()
                && hs.lets.is_empty()
                && hs.aliases.is_empty()
        }
        _ => false,
    }
}

fn is_pure_def_disj_expr(eid: HirExprId, hir: &HirArena) -> bool {
    matches!(hir.expr(eid), HirExpr::Disjunction { .. }) && is_pure_def_leaf_expr(eid, hir)
}

#[inline]
fn vertex_has_origin<R>(state: &EngineState<'_, R>, vid: VertexId, sid: HirStructId) -> bool {
    let v = state.arena.vertex(vid);
    v.origin_structs.contains(&sid)
        || matches!(&v.value, VertexValue::Struct(st) if st.origin_structs.contains(&sid))
}

fn resolve_pure_def_expr_vertex<R>(
    eid: HirExprId,
    env: EnvId,
    state: &EngineState<'_, R>,
) -> Option<VertexId> {
    match state.hir.expr(eid) {
        HirExpr::Ref {
            reference: ResolvedRef::Field { depth, label },
            ..
        } if label.is_definition() => {
            let target_env = walk_env_depth(env, *depth, &state.arena)?;
            let struct_vid = state.arena.env(target_env).vertex?;
            let VertexValue::Struct(st) = &state.arena.vertex(struct_vid).value else {
                return None;
            };
            let slot = st.get_field(*label)?;
            if slot.constraint == FieldConstraint::Optional {
                return None;
            }
            let def_vid = slot.value;
            let dv = state.arena.vertex(def_vid);
            if dv.state != EvalState::Evaluated {
                return None;
            }
            match &dv.value {
                VertexValue::Disjunction(_) => Some(def_vid),
                VertexValue::Struct(dst) => {
                    let allow_sib = current_allow_siblings(target_env, state);
                    if let Some(cached) = state.cached_closed_def(
                        def_vid,
                        if allow_sib {
                            AllowSiblings::Yes
                        } else {
                            AllowSiblings::No
                        },
                    ) {
                        return Some(cached);
                    }
                    if dst.is_closed { Some(def_vid) } else { None }
                }
                _ => None,
            }
        }
        HirExpr::Selector { base, label, .. } if label.is_definition() => {
            let base_expr = state.hir.expr(*base);
            let root_vid = match base_expr {
                HirExpr::Ref {
                    reference: ResolvedRef::Import { import_id: imp_id },
                    ..
                } => {
                    let imp = *state.hir.import_by_raw(*imp_id);
                    let base_path = state.hir.str(imp.import_path);
                    let lookup_key = match imp.pkg_qualifier {
                        Some(q) => format!("{base_path}:{}", state.hir.str(q)),
                        None => base_path.to_string(),
                    };
                    let mut cur = env;
                    let mut found = None;
                    loop {
                        let f = state.arena.env(cur);
                        if let Some(pkg_idx) = f.eval_pkg {
                            if let Some(ResolvedImportEntry::Package(target_idx)) = state.packages
                                [pkg_idx]
                                .import_targets
                                .get(&lookup_key)
                                .or_else(|| state.packages[pkg_idx].import_targets.get(base_path))
                            {
                                found = Some(state.packages[*target_idx].root_vertex);
                            }
                            break;
                        }
                        let Some(p) = f.parent else { break };
                        cur = p;
                    }
                    found?
                }
                _ => return None,
            };
            let VertexValue::Struct(st) = &state.arena.vertex(root_vid).value else {
                return None;
            };
            let slot = st.get_field(*label)?;
            if slot.constraint == FieldConstraint::Optional {
                return None;
            }
            let def_vid = slot.value;
            let dv = state.arena.vertex(def_vid);
            if dv.state != EvalState::Evaluated {
                return None;
            }
            match &dv.value {
                VertexValue::Disjunction(_) => Some(def_vid),
                VertexValue::Struct(dst) => {
                    let allow_sib = current_allow_siblings(env, state);
                    if let Some(cached) = state.cached_closed_def(
                        def_vid,
                        if allow_sib {
                            AllowSiblings::Yes
                        } else {
                            AllowSiblings::No
                        },
                    ) {
                        return Some(cached);
                    }
                    if dst.is_closed { Some(def_vid) } else { None }
                }
                _ => None,
            }
        }
        _ => None,
    }
}

struct DefinitionReusePolicies<'a, B, C, CD, DR> {
    unifier: &'a dyn Unifier,
    bound_checker: &'a B,
    closedness: &'a C,
    cycle_detector: &'a mut CD,
    default_resolver: &'a DR,
}

struct VertexAlreadySatisfiedByDefArgs<'a0, 'a1, 'a2, 'a3, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    elem_vid: VertexId,
    def_vid: VertexId,
    state: &'a0 mut EngineState<'a1, R>,
    policies: &'a2 mut DefinitionReusePolicies<'a3, B, C, CD, DR>,
    depth: u8,
}

fn vertex_already_satisfied_by_def<R, B, C, CD, DR>(
    VertexAlreadySatisfiedByDefArgs {
        elem_vid,
        def_vid,
        state,
        policies,
        depth,
    }: VertexAlreadySatisfiedByDefArgs<'_, '_, '_, '_, R, B, C, CD, DR>,
) -> bool
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    if depth > 64 {
        return false;
    }
    if elem_vid == def_vid {
        return true;
    }
    let elem_v = state.arena.vertex(elem_vid);
    let def_v = state.arena.vertex(def_vid);
    if elem_v.state != EvalState::Evaluated || def_v.state != EvalState::Evaluated {
        return false;
    }
    if policies.cycle_detector.is_visiting_struct(elem_vid)
        || policies.cycle_detector.is_evaluating(elem_vid)
        || policies.cycle_detector.is_visiting_struct(def_vid)
        || policies.cycle_detector.is_evaluating(def_vid)
    {
        return false;
    }
    let elem_epoch = elem_v.epoch;
    let def_epoch = def_v.epoch;
    let can_cache = (state.speculative_redirects.is_empty() || state.speculative_hits == 0)
        && state.transient_cycles.is_empty()
        && state.pending_cycle_checks.is_empty();
    if can_cache
        && let Some(&cached) = state
            .applied_def_memo
            .get(&(elem_vid, elem_epoch, def_vid, def_epoch))
    {
        return cached;
    }
    let ok = match (&elem_v.value, &def_v.value) {
        (VertexValue::Struct(_), VertexValue::Struct(_)) => {
            struct_already_applied_by(StructAlreadyAppliedByArgs {
                lhs_vid: elem_vid,
                rhs_variant_vid: def_vid,
                state,
                policies,
                depth: depth + 1,
            })
        }
        (VertexValue::Struct(_), VertexValue::Disjunction(d)) => {
            let d = d.clone();
            try_reuse_pure_def_disjunction_inner(TryReusePureDefDisjunctionInnerArgs {
                struct_vid: elem_vid,
                disj_vid: def_vid,
                disj: &d,
                state,
                policies,
                depth: depth + 1,
            })
        }
        (VertexValue::List(la), VertexValue::List(lb)) => {
            let la = la.clone();
            let lb = lb.clone();
            if lb.is_open
                && lb.elems.is_empty()
                && lb.validators.is_empty()
                && la.validators.is_empty()
            {
                if let Some(open_b) = lb.open_elem {
                    let all_elems = la.elems.iter().all(|&e| {
                        vertex_already_satisfied_by_def(VertexAlreadySatisfiedByDefArgs {
                            elem_vid: e,
                            def_vid: open_b,
                            state,
                            policies,
                            depth: depth + 1,
                        })
                    });
                    let open_ok = if la.is_open {
                        la.open_elem.is_some_and(|oa| {
                            vertex_already_satisfied_by_def(VertexAlreadySatisfiedByDefArgs {
                                elem_vid: oa,
                                def_vid: open_b,
                                state,
                                policies,
                                depth: depth + 1,
                            })
                        })
                    } else {
                        true
                    };
                    all_elems && open_ok
                } else {
                    true
                }
            } else {
                false
            }
        }
        (VertexValue::List(_), VertexValue::Disjunction(d)) => {
            let d = d.clone();
            let mut matched = false;
            let mut all_ok = true;
            for b in &d.variants {
                let bv = state.arena.vertex(b.vertex);
                if bv.state != EvalState::Evaluated {
                    all_ok = false;
                    break;
                }
                if matches!(bv.value, VertexValue::List(_)) {
                    if vertex_already_satisfied_by_def(VertexAlreadySatisfiedByDefArgs {
                        elem_vid,
                        def_vid: b.vertex,
                        state,
                        policies,
                        depth: depth + 1,
                    }) {
                        matched = true;
                    } else {
                        all_ok = false;
                        break;
                    }
                } else if !quick_branches_disjoint(
                    &state.arena.vertex(elem_vid).value,
                    &bv.value,
                    &state.arena,
                ) {
                    all_ok = false;
                    break;
                }
            }
            let def_ok = match d.default_vertex {
                None => true,
                Some(dv) => {
                    let dv_v = state.arena.vertex(dv);
                    dv_v.state == EvalState::Evaluated
                        && (quick_branches_disjoint(
                            &state.arena.vertex(elem_vid).value,
                            &dv_v.value,
                            &state.arena,
                        ) || vertex_already_satisfied_by_def(VertexAlreadySatisfiedByDefArgs {
                            elem_vid,
                            def_vid: dv,
                            state,
                            policies,
                            depth: depth + 1,
                        }))
                }
            };
            matched && all_ok && def_ok
        }
        (ev, dv) if !ev.is_bottom() && !dv.is_bottom() => {
            let has_vals = match dv {
                VertexValue::Int { validators, .. }
                | VertexValue::Float { validators, .. }
                | VertexValue::Number { validators, .. }
                | VertexValue::String { validators, .. }
                | VertexValue::Bytes { validators, .. } => !validators.is_empty(),
                VertexValue::Validator(_) | VertexValue::Bound(_) => true,
                _ => false,
            };
            !has_vals && CueSubsumer.subsumes(ev, dv, &state.arena)
        }
        _ => false,
    };
    if can_cache && ok {
        state
            .applied_def_memo
            .insert((elem_vid, elem_epoch, def_vid, def_epoch), true);
    }
    ok
}

struct FieldAlreadySatisfiedByArgs<'a0, 'a1, 'a2, 'a3, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    fa_vid: VertexId,
    fa_constraint: FieldConstraint,
    fb_vid: VertexId,
    fb_constraint: FieldConstraint,
    state: &'a0 mut EngineState<'a1, R>,
    policies: &'a2 mut DefinitionReusePolicies<'a3, B, C, CD, DR>,
    depth: u8,
}

fn field_already_satisfied_by<R, B, C, CD, DR>(
    FieldAlreadySatisfiedByArgs {
        fa_vid,
        fa_constraint,
        fb_vid,
        fb_constraint,
        state,
        policies,
        depth,
    }: FieldAlreadySatisfiedByArgs<'_, '_, '_, '_, R, B, C, CD, DR>,
) -> bool
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    if fa_vid == fb_vid {
        return true;
    }
    let va = state.arena.vertex(fa_vid);
    let vb = state.arena.vertex(fb_vid);

    if vb.state == EvalState::Unstarted {
        if fb_constraint != FieldConstraint::Optional {
            return false;
        }
        if fa_constraint == FieldConstraint::Optional
            && va.state == EvalState::Unstarted
            && va.conjuncts.len() == 1
            && vb.conjuncts.len() == 1
        {
            let ca = &va.conjuncts[0];
            let cb = &vb.conjuncts[0];
            let same_src = match (&ca.source, &cb.source) {
                (ConjunctSource::Struct(sa), ConjunctSource::Struct(sb)) => sa == sb,
                (ConjunctSource::Expr(ea), ConjunctSource::Expr(eb)) => ea == eb,
                _ => false,
            };
            if same_src
                && (ca.env == cb.env
                    || (state.arena.env(ca.env).lets.is_empty()
                        && state.arena.env(ca.env).aliases.is_empty()
                        && state.arena.env(cb.env).lets.is_empty()
                        && state.arena.env(cb.env).aliases.is_empty()))
            {
                return true;
            }
        }
        if vb.conjuncts.len() == 1 && va.state == EvalState::Evaluated {
            let cb_env = vb.conjuncts[0].env;
            match vb.conjuncts[0].source {
                ConjunctSource::Expr(eid) => {
                    if let HirExpr::List {
                        elems,
                        ellipsis: Some(ell),
                        ..
                    } = state.hir.expr(eid).clone()
                        && state.hir.expr_list(elems).is_empty()
                        && let VertexValue::List(la) = va.value.clone()
                    {
                        if !la.validators.is_empty() {
                            return false;
                        }
                        let Some(ty_eid) = ell.ty else {
                            return true;
                        };
                        if let Some(def_vid) = resolve_pure_def_expr_vertex(ty_eid, cb_env, state) {
                            let all_elems = la.elems.iter().all(|&e| {
                                vertex_already_satisfied_by_def(VertexAlreadySatisfiedByDefArgs {
                                    elem_vid: e,
                                    def_vid,
                                    state,
                                    policies,
                                    depth: depth + 1,
                                })
                            });
                            let open_ok = if la.is_open {
                                la.open_elem.is_some_and(|oa| {
                                    vertex_already_satisfied_by_def(
                                        VertexAlreadySatisfiedByDefArgs {
                                            elem_vid: oa,
                                            def_vid,
                                            state,
                                            policies,
                                            depth: depth + 1,
                                        },
                                    )
                                })
                            } else {
                                true
                            };
                            return all_elems && open_ok;
                        }
                        if let HirExpr::Ref {
                            reference: ResolvedRef::Universe(sym),
                            ..
                        } = state.hir.expr(ty_eid)
                            && *sym != UniverseSymbol::SelfValue
                        {
                            let uval = eval_universe(*sym);
                            let sub = CueSubsumer;
                            let all_elems = la.elems.iter().all(|&e| {
                                let ev = state.arena.vertex(e);
                                ev.state == EvalState::Evaluated
                                    && !ev.value.is_bottom()
                                    && sub.subsumes(&ev.value, &uval, &state.arena)
                            });
                            let open_ok = if la.is_open {
                                la.open_elem.is_some_and(|oa| {
                                    let ov = state.arena.vertex(oa);
                                    ov.state == EvalState::Evaluated
                                        && !ov.value.is_bottom()
                                        && sub.subsumes(&ov.value, &uval, &state.arena)
                                })
                            } else {
                                true
                            };
                            return all_elems && open_ok;
                        }
                    }
                    return false;
                }
                ConjunctSource::Struct(sid) => {
                    if let VertexValue::Struct(sa_child) = &va.value {
                        let hs = state.hir.hir_struct(sid);
                        if hs.fields.is_empty()
                            && hs.embeddings.is_empty()
                            && hs.comprehensions.is_empty()
                            && hs.dynamic_fields.is_empty()
                            && hs.lets.is_empty()
                            && hs.aliases.is_empty()
                            && sa_child.origin_structs.contains(&sid)
                        {
                            let pat_count = state.hir.pattern_list(hs.patterns).len();
                            if sa_child.patterns.len() >= pat_count
                                && (pat_count == 0
                                    || state.hir.pattern_list(hs.patterns).iter().all(|&pid| {
                                        let hp = state.hir.pattern(pid);
                                        sa_child
                                            .patterns
                                            .iter()
                                            .any(|pa| pa.template_expr == hp.value)
                                    }))
                            {
                                return true;
                            }
                        }
                    }
                    return false;
                }
                _ => return false,
            }
        }
        return false;
    }

    if va.state != EvalState::Evaluated {
        return false;
    }
    if vb.value.is_top() {
        return true;
    }
    if let VertexValue::Bottom(bb) = &vb.value {
        if bb.is_hard_error() && bb.kind != BottomKind::Cycle {
            return matches!(
                &va.value,
                VertexValue::Bottom(ba) if ba.is_hard_error() && ba.kind != BottomKind::Cycle
            );
        }
        return false;
    }
    if va.value.is_bottom() {
        return false;
    }
    match (&va.value, &vb.value) {
        (VertexValue::Struct(_), VertexValue::Struct(_)) => {
            struct_already_applied_by(StructAlreadyAppliedByArgs {
                lhs_vid: fa_vid,
                rhs_variant_vid: fb_vid,
                state,
                policies,
                depth: depth + 1,
            })
        }
        (VertexValue::List(_), VertexValue::List(_)) => {
            vertex_already_satisfied_by_def(VertexAlreadySatisfiedByDefArgs {
                elem_vid: fa_vid,
                def_vid: fb_vid,
                state,
                policies,
                depth: depth + 1,
            })
        }
        (av, bv) => {
            let has_vals = match bv {
                VertexValue::Int { validators, .. }
                | VertexValue::Float { validators, .. }
                | VertexValue::Number { validators, .. }
                | VertexValue::String { validators, .. }
                | VertexValue::Bytes { validators, .. } => !validators.is_empty(),
                VertexValue::Validator(_) | VertexValue::Bound(_) => true,
                _ => false,
            };
            !has_vals && CueSubsumer.subsumes(av, bv, &state.arena)
        }
    }
}

struct StructAlreadyAppliedByArgs<'a0, 'a1, 'a2, 'a3, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    lhs_vid: VertexId,
    rhs_variant_vid: VertexId,
    state: &'a0 mut EngineState<'a1, R>,
    policies: &'a2 mut DefinitionReusePolicies<'a3, B, C, CD, DR>,
    depth: u8,
}

fn struct_already_applied_by<R, B, C, CD, DR>(
    StructAlreadyAppliedByArgs {
        lhs_vid,
        rhs_variant_vid,
        state,
        policies,
        depth,
    }: StructAlreadyAppliedByArgs<'_, '_, '_, '_, R, B, C, CD, DR>,
) -> bool
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    if depth > 64 {
        return false;
    }
    if lhs_vid == rhs_variant_vid {
        return true;
    }
    let lhs_v = state.arena.vertex(lhs_vid);
    let rhs_v = state.arena.vertex(rhs_variant_vid);
    if lhs_v.state != EvalState::Evaluated || rhs_v.state != EvalState::Evaluated {
        return false;
    }
    if policies.cycle_detector.is_visiting_struct(lhs_vid)
        || policies.cycle_detector.is_evaluating(lhs_vid)
        || policies.cycle_detector.is_visiting_struct(rhs_variant_vid)
        || policies.cycle_detector.is_evaluating(rhs_variant_vid)
    {
        return false;
    }
    let (VertexValue::Struct(sa), VertexValue::Struct(sb)) = (&lhs_v.value, &rhs_v.value) else {
        return false;
    };
    if sa.embedded_scalar.is_some()
        || sb.embedded_scalar.is_some()
        || !sa.validators.is_empty()
        || !sb.validators.is_empty()
        || !sb.dynamic_fields.is_empty()
    {
        return false;
    }
    if rhs_v.origin_structs.is_empty() && sb.origin_structs.is_empty() {
        return false;
    }
    if !rhs_v
        .origin_structs
        .iter()
        .chain(sb.origin_structs.iter())
        .all(|&os| vertex_has_origin(state, lhs_vid, os))
    {
        return false;
    }
    let lhs_epoch = lhs_v.epoch;
    let rhs_epoch = rhs_v.epoch;
    let can_cache = (state.speculative_redirects.is_empty() || state.speculative_hits == 0)
        && state.transient_cycles.is_empty()
        && state.pending_cycle_checks.is_empty();
    if can_cache
        && let Some(&cached) =
            state
                .applied_def_memo
                .get(&(lhs_vid, lhs_epoch, rhs_variant_vid, rhs_epoch))
    {
        return cached;
    }

    if !sb
        .attrs
        .iter()
        .all(|a| sa.attrs.iter().any(|la| la.raw == a.raw))
    {
        return false;
    }
    if sb.is_closed && !sb.has_ellipsis && (!sa.is_closed || sa.has_ellipsis) {
        return false;
    }

    let ops = CueNumericOps::default();
    if !sb.patterns.is_empty() {
        for pb in &sb.patterns {
            let pb_val = &state.arena.vertex(pb.pattern).value;
            let matched = sa.patterns.iter().any(|pa| {
                pa.template_expr == pb.template_expr
                    && (pa.env == pb.env
                        || (state.arena.env(pa.env).lets.is_empty()
                            && state.arena.env(pa.env).aliases.is_empty()
                            && state.arena.env(pb.env).lets.is_empty()
                            && state.arena.env(pb.env).aliases.is_empty()))
                    && branches_equivalent(BranchesEquivalentArgs {
                        a: &state.arena.vertex(pa.pattern).value,
                        b: pb_val,
                        arena: &state.arena,
                        ops,
                    })
            });
            if !matched {
                return false;
            }
        }
    }

    let sa = Arc::clone(sa);
    let sb = Arc::clone(sb);

    if !sb.closed_sets.is_empty() {
        let regular_non_opt: SmallVec<[LabelId; 8]> = sa
            .fields
            .iter()
            .filter(|f| f.label.is_regular() && f.constraint != FieldConstraint::Optional)
            .map(|f| f.label)
            .collect();
        for csb in &sb.closed_sets {
            if csb.is_open {
                continue;
            }
            let csb_slice = std::slice::from_ref(csb);
            for &lbl in &regular_non_opt {
                let allowed =
                    policies
                        .closedness
                        .is_field_allowed(lbl, csb_slice, &mut |pat_vid, l| {
                            eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
                                id: pat_vid,
                                state,
                                unifier: policies.unifier,
                                bound_checker: policies.bound_checker,
                                closedness: policies.closedness,
                                cycle_detector: policies.cycle_detector,
                                default_resolver: policies.default_resolver,
                            });
                            let pat_val = state.arena.vertex(pat_vid).value.clone();
                            let lbl_val = VertexValue::string(state.hir.label(l).to_string());
                            !call_unifier(CallUnifierArgs {
                                lhs: &pat_val,
                                rhs: &lbl_val,
                                lhs_vid: Some(pat_vid),
                                rhs_vid: None,
                                span: Span::dummy(),
                                state,
                                unifier: policies.unifier,
                                bound_checker: policies.bound_checker,
                                closedness: policies.closedness,
                                cycle_detector: policies.cycle_detector,
                                default_resolver: policies.default_resolver,
                            })
                            .is_bottom()
                        });
                if !allowed {
                    return false;
                }
            }
            if csb.from_enclosing_def {
                let has_matching = sa.closed_sets.iter().any(|csa| {
                    !csa.is_open
                        && ((csa.def_env.is_some() && csa.def_env == csb.def_env)
                            || (csa.allowed_fields.len() <= csb.allowed_fields.len()
                                && csa
                                    .allowed_fields
                                    .iter()
                                    .all(|al| csb.allowed_fields.contains(al))))
                });
                if !has_matching {
                    return false;
                }
            } else {
                let has_enforcing_csa = sa.closed_sets.iter().any(|csa| {
                    !csa.is_open
                        && !csa.from_enclosing_def
                        && csa.patterns.len() == csb.patterns.len()
                        && csa.allowed_fields.iter().all(|&al| {
                            csb.allowed_fields.contains(&al)
                                || (!csb.patterns.is_empty()
                                    && policies.closedness.is_field_allowed(
                                        al,
                                        csb_slice,
                                        &mut |pat_vid, l| {
                                            eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
                                                id: pat_vid,
                                                state,
                                                unifier: policies.unifier,
                                                bound_checker: policies.bound_checker,
                                                closedness: policies.closedness,
                                                cycle_detector: policies.cycle_detector,
                                                default_resolver: policies.default_resolver,
                                            });
                                            let pat_val = state.arena.vertex(pat_vid).value.clone();
                                            let lbl_val =
                                                VertexValue::string(state.hir.label(l).to_string());
                                            !call_unifier(CallUnifierArgs {
                                                lhs: &pat_val,
                                                rhs: &lbl_val,
                                                lhs_vid: Some(pat_vid),
                                                rhs_vid: None,
                                                span: Span::dummy(),
                                                state,
                                                unifier: policies.unifier,
                                                bound_checker: policies.bound_checker,
                                                closedness: policies.closedness,
                                                cycle_detector: policies.cycle_detector,
                                                default_resolver: policies.default_resolver,
                                            })
                                            .is_bottom()
                                        },
                                    ))
                        })
                });
                if !has_enforcing_csa {
                    return false;
                }
            }
        }
    }

    for fb in &sb.fields {
        let Some(fa) = sa.get_field(fb.label) else {
            return false;
        };
        if merge_field_constraint(fa.constraint, fb.constraint) != fa.constraint {
            return false;
        }
        if !fb
            .attrs
            .iter()
            .all(|a| fa.attrs.iter().any(|la| la.raw == a.raw))
        {
            return false;
        }
        if !field_already_satisfied_by(FieldAlreadySatisfiedByArgs {
            fa_vid: fa.value,
            fa_constraint: fa.constraint,
            fb_vid: fb.value,
            fb_constraint: fb.constraint,
            state,
            policies,
            depth,
        }) {
            return false;
        }
    }

    if can_cache {
        state
            .applied_def_memo
            .insert((lhs_vid, lhs_epoch, rhs_variant_vid, rhs_epoch), true);
    }
    true
}

struct TryReusePureDefDisjunctionInnerArgs<'a0, 'a1, 'a2, 'a3, 'a4, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    struct_vid: VertexId,
    disj_vid: VertexId,
    disj: &'a0 DisjunctionData,
    state: &'a1 mut EngineState<'a2, R>,
    policies: &'a3 mut DefinitionReusePolicies<'a4, B, C, CD, DR>,
    depth: u8,
}

fn try_reuse_pure_def_disjunction_inner<R, B, C, CD, DR>(
    TryReusePureDefDisjunctionInnerArgs {
        struct_vid,
        disj_vid,
        disj,
        state,
        policies,
        depth,
    }: TryReusePureDefDisjunctionInnerArgs<'_, '_, '_, '_, '_, R, B, C, CD, DR>,
) -> bool
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    if depth > 64 || disj.variants.is_empty() {
        return false;
    }
    if policies.cycle_detector.is_visiting_struct(struct_vid)
        || policies.cycle_detector.is_evaluating(struct_vid)
        || policies.cycle_detector.is_visiting_struct(disj_vid)
        || policies.cycle_detector.is_evaluating(disj_vid)
    {
        return false;
    }
    let struct_v = state.arena.vertex(struct_vid);
    let disj_v = state.arena.vertex(disj_vid);
    if struct_v.state != EvalState::Evaluated || disj_v.state != EvalState::Evaluated {
        return false;
    }
    let VertexValue::Struct(ref sa) = struct_v.value else {
        return false;
    };
    if sa.embedded_scalar.is_some() || !sa.validators.is_empty() {
        return false;
    }
    let struct_epoch = struct_v.epoch;
    let disj_epoch = disj_v.epoch;
    let can_cache = (state.speculative_redirects.is_empty() || state.speculative_hits == 0)
        && state.transient_cycles.is_empty()
        && state.pending_cycle_checks.is_empty();
    if can_cache
        && let Some(&cached) =
            state
                .applied_def_memo
                .get(&(struct_vid, struct_epoch, disj_vid, disj_epoch))
    {
        return cached;
    }

    let mut applied_count = 0usize;
    for b in &disj.variants {
        let bv = state.arena.vertex(b.vertex);
        if bv.state != EvalState::Evaluated {
            return false;
        }
        if matches!(bv.value, VertexValue::Struct(_))
            && struct_already_applied_by(StructAlreadyAppliedByArgs {
                lhs_vid: struct_vid,
                rhs_variant_vid: b.vertex,
                state,
                policies,
                depth,
            })
        {
            applied_count += 1;
            continue;
        }
        let s_val = &state.arena.vertex(struct_vid).value;
        let b_val = &state.arena.vertex(b.vertex).value;
        if !quick_branches_disjoint(s_val, b_val, &state.arena) {
            return false;
        }
    }
    if applied_count == 0 {
        return false;
    }
    if let Some(dv) = disj.default_vertex {
        let dv_v = state.arena.vertex(dv);
        if dv_v.state != EvalState::Evaluated {
            return false;
        }
        let s_val = &state.arena.vertex(struct_vid).value;
        let dv_val = &dv_v.value;
        let def_ok = quick_branches_disjoint(s_val, dv_val, &state.arena)
            || (matches!(dv_val, VertexValue::Struct(_))
                && struct_already_applied_by(StructAlreadyAppliedByArgs {
                    lhs_vid: struct_vid,
                    rhs_variant_vid: dv,
                    state,
                    policies,
                    depth,
                }));
        if !def_ok {
            return false;
        }
    }

    if can_cache {
        state
            .applied_def_memo
            .insert((struct_vid, struct_epoch, disj_vid, disj_epoch), true);
    }
    true
}

/// Arguments for [`try_fast_reuse_pure_def`].
pub(crate) struct TryFastReusePureDefArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    /// The `lhs` argument.
    pub(crate) lhs: VertexId,
    /// The `rhs` argument.
    pub(crate) rhs: VertexId,
    /// The `state` argument.
    pub(crate) state: &'a0 mut EngineState<'a1, R>,
    /// The `unifier` argument.
    pub(crate) unifier: &'a2 dyn Unifier,
    /// The `bound_checker` argument.
    pub(crate) bound_checker: &'a3 B,
    /// The `closedness` argument.
    pub(crate) closedness: &'a4 C,
    /// The `cycle_detector` argument.
    pub(crate) cycle_detector: &'a5 mut CD,
    /// The `default_resolver` argument.
    pub(crate) default_resolver: &'a6 DR,
}

#[allow(clippy::too_many_arguments)]
#[expect(
    clippy::match_same_arms,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
pub(crate) fn try_fast_reuse_pure_def<R, B, C, CD, DR>(
    TryFastReusePureDefArgs {
        lhs,
        rhs,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: TryFastReusePureDefArgs<'_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) -> Option<VertexId>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    if !state.active_parent_groups.is_empty() {
        return None;
    }
    let lv = state.arena.vertex(lhs);
    let rv = state.arena.vertex(rhs);
    if lv.state != EvalState::Evaluated || rv.state != EvalState::Evaluated {
        return None;
    }
    let (struct_val, other_val) = match (&lv.value, &rv.value) {
        (VertexValue::Struct(dst_st), VertexValue::Disjunction(d)) => (dst_st, d),
        (VertexValue::Disjunction(d), VertexValue::Struct(dst_st)) => (dst_st, d),
        _ => return None,
    };
    let other_pg_mismatch = other_val.variants.iter().any(|b| {
        let VertexValue::Struct(src_st) = &state.arena.vertex(b.vertex).value else {
            return false;
        };
        src_st.closed_sets.iter().any(|scs| {
            scs.parent_groups.iter().any(|&g| {
                struct_val
                    .closed_sets
                    .iter()
                    .any(|dcs| dcs.from_enclosing_def && dcs.closed_group == Some(g))
            })
        })
    });
    if other_pg_mismatch {
        return None;
    }
    let policies = &mut DefinitionReusePolicies {
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    };
    match (&lv.value, &rv.value) {
        (VertexValue::Struct(_), VertexValue::Disjunction(d)) => {
            let d = d.clone();
            if try_reuse_pure_def_disjunction_inner(TryReusePureDefDisjunctionInnerArgs {
                struct_vid: lhs,
                disj_vid: rhs,
                disj: &d,
                state,
                policies,
                depth: 0,
            }) {
                return Some(lhs);
            }
        }
        (VertexValue::Disjunction(d), VertexValue::Struct(_)) => {
            let d = d.clone();
            if try_reuse_pure_def_disjunction_inner(TryReusePureDefDisjunctionInnerArgs {
                struct_vid: rhs,
                disj_vid: lhs,
                disj: &d,
                state,
                policies,
                depth: 0,
            }) {
                return Some(rhs);
            }
        }
        _ => {}
    }
    None
}

/// Arguments for [`unify_vertices_with_policies`].
pub(crate) struct UnifyVerticesWithPoliciesArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    /// The `lhs` argument.
    pub(crate) lhs: VertexId,
    /// The `rhs` argument.
    pub(crate) rhs: VertexId,
    /// The `span` argument.
    pub(crate) span: Span,
    /// The `state` argument.
    pub(crate) state: &'a0 mut EngineState<'a1, R>,
    /// The `unifier` argument.
    pub(crate) unifier: &'a2 dyn Unifier,
    /// The `bound_checker` argument.
    pub(crate) bound_checker: &'a3 B,
    /// The `closedness` argument.
    pub(crate) closedness: &'a4 C,
    /// The `cycle_detector` argument.
    pub(crate) cycle_detector: &'a5 mut CD,
    /// The `default_resolver` argument.
    pub(crate) default_resolver: &'a6 DR,
}

#[allow(clippy::too_many_arguments)]
#[expect(
    clippy::match_same_arms,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
pub(crate) fn unify_vertices_with_policies<R, B, C, CD, DR>(
    UnifyVerticesWithPoliciesArgs {
        lhs,
        rhs,
        span,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: UnifyVerticesWithPoliciesArgs<'_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) -> VertexId
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    if lhs == rhs {
        eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
            id: lhs,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        });
        return lhs;
    }

    let eval_if_unstarted_ref =
        |vid: VertexId, state: &mut EngineState<'_, R>, cycle_detector: &mut CD| {
            let should_eval = {
                let v = state.arena.vertex(vid);
                v.state == EvalState::Unstarted
                    && v.conjuncts.len() == 1
                    && !state.active_expand.contains(&vid)
                    && matches!(
                        v.conjuncts[0].source,
                        ConjunctSource::Expr(eid)
                            if matches!(
                                state.hir.expr(eid),
                                HirExpr::Ref { .. } | HirExpr::Selector { .. }
                            ) || is_pure_def_disj_expr(eid, state.hir)
                    )
            };
            if should_eval {
                eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
                    id: vid,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                });
            }
        };
    eval_if_unstarted_ref(lhs, state, cycle_detector);
    eval_if_unstarted_ref(rhs, state, cycle_detector);

    let can_memo_unify = state.speculative_redirects.is_empty()
        && state.transient_cycles.is_empty()
        && state.pending_cycle_checks.is_empty()
        && state.eval_delegations.is_empty()
        && state.active_parent_groups.is_empty()
        && !state.vertex_parent_groups.contains_key(&lhs)
        && !state.vertex_parent_groups.contains_key(&rhs)
        && !cycle_detector.is_visiting_struct(lhs)
        && !cycle_detector.is_evaluating(lhs)
        && !cycle_detector.is_visiting_struct(rhs)
        && !cycle_detector.is_evaluating(rhs);
    let lhs_was_eval = state.arena.vertex(lhs).state == EvalState::Evaluated;
    let rhs_was_eval = state.arena.vertex(rhs).state == EvalState::Evaluated;
    let lhs_epoch = state.arena.vertex(lhs).epoch;
    let rhs_epoch = state.arena.vertex(rhs).epoch;
    if can_memo_unify
        && lhs_was_eval
        && rhs_was_eval
        && let Some(&cached) = state.unify_memo.get(&(lhs, lhs_epoch, rhs, rhs_epoch))
    {
        return cached;
    }

    let lhs_has_origin = |sid: HirStructId| -> bool {
        let v = state.arena.vertex(lhs);
        v.origin_structs.contains(&sid)
            || matches!(&v.value, VertexValue::Struct(st) if st.origin_structs.contains(&sid))
    };
    let rhs_has_origin = |sid: HirStructId| -> bool {
        let v = state.arena.vertex(rhs);
        v.origin_structs.contains(&sid)
            || matches!(&v.value, VertexValue::Struct(st) if st.origin_structs.contains(&sid))
    };
    let is_pkg_or_def_inner_struct = |mut env_id: EnvId| -> bool {
        loop {
            let f = state.arena.env(env_id);
            match f.kind {
                ScopeKind::PackageRoot => return true,
                ScopeKind::Struct => {
                    let ok_def = f.hir_struct.is_some_and(lhs_has_origin)
                        && f.vertex.is_some_and(|fv| {
                            let fv_v = state.arena.vertex(fv);
                            let fv_conjs = &fv_v.conjuncts;
                            fv_v.state == EvalState::Evaluated
                                && !fv_conjs.is_empty()
                                && fv_conjs.iter().all(|vc| {
                                    state.arena.env(vc.env).kind == ScopeKind::PackageRoot
                                })
                                && !fv_v.origin_structs.is_empty()
                                && fv_v.origin_structs.iter().all(|&os| lhs_has_origin(os))
                                && matches!(
                                    &fv_v.value,
                                    VertexValue::Struct(st)
                                        if st.origin_structs.iter().all(|&os| lhs_has_origin(os))
                                )
                        });
                    if !ok_def {
                        return false;
                    }
                    match f.parent {
                        Some(p) => env_id = p,
                        None => return false,
                    }
                }
                _ => return false,
            }
        }
    };
    let is_pkg_or_def_inner_struct_rhs = |mut env_id: EnvId| -> bool {
        loop {
            let f = state.arena.env(env_id);
            match f.kind {
                ScopeKind::PackageRoot => return true,
                ScopeKind::Struct => {
                    let ok_def = f.hir_struct.is_some_and(rhs_has_origin)
                        && f.vertex.is_some_and(|fv| {
                            let fv_v = state.arena.vertex(fv);
                            let fv_conjs = &fv_v.conjuncts;
                            fv_v.state == EvalState::Evaluated
                                && !fv_conjs.is_empty()
                                && fv_conjs.iter().all(|vc| {
                                    state.arena.env(vc.env).kind == ScopeKind::PackageRoot
                                })
                                && !fv_v.origin_structs.is_empty()
                                && fv_v.origin_structs.iter().all(|&os| rhs_has_origin(os))
                                && matches!(
                                    &fv_v.value,
                                    VertexValue::Struct(st)
                                        if st.origin_structs.iter().all(|&os| rhs_has_origin(os))
                                )
                        });
                    if !ok_def {
                        return false;
                    }
                    match f.parent {
                        Some(p) => env_id = p,
                        None => return false,
                    }
                }
                _ => return false,
            }
        }
    };
    let is_pure_pkg_def = |vid: VertexId, has_origin: &dyn Fn(HirStructId) -> bool| -> bool {
        let v = state.arena.vertex(vid);
        if v.state != EvalState::Evaluated || v.origin_structs.is_empty() {
            return false;
        }
        let VertexValue::Struct(ref st) = v.value else {
            return false;
        };
        if !v.origin_structs.iter().all(|&os| has_origin(os))
            || !st.origin_structs.iter().all(|&os| has_origin(os))
        {
            return false;
        }
        v.conjuncts.len() == 1
            && matches!(
                v.conjuncts[0].source,
                ConjunctSource::Expr(eid)
                    if match state.hir.expr(eid) {
                        HirExpr::Ref {
                            reference: rscue_hir::ResolvedRef::Field { label, .. },
                            ..
                        } => label.is_definition(),
                        HirExpr::Selector { label, .. } => label.is_definition(),
                        _ => false,
                    }
            )
    };
    let struct_has_matching_pg = |target: VertexId, src: VertexId| -> bool {
        let VertexValue::Struct(dst_st) = &state.arena.vertex(target).value else {
            return false;
        };
        let VertexValue::Struct(src_st) = &state.arena.vertex(src).value else {
            return false;
        };
        src_st.closed_sets.iter().any(|scs| {
            scs.parent_groups.iter().any(|&g| {
                dst_st
                    .closed_sets
                    .iter()
                    .any(|dcs| dcs.from_enclosing_def && dcs.closed_group == Some(g))
            })
        })
    };
    let skip_return_lhs = !state.active_parent_groups.is_empty()
        || state.vertex_parent_groups.contains_key(&rhs)
        || struct_has_matching_pg(lhs, rhs);
    let skip_return_rhs = !state.active_parent_groups.is_empty()
        || state.vertex_parent_groups.contains_key(&lhs)
        || struct_has_matching_pg(rhs, lhs);
    let rhs_conjs = &state.arena.vertex(rhs).conjuncts;
    if !skip_return_lhs
        && lhs_was_eval
        && matches!(&state.arena.vertex(lhs).value, VertexValue::Struct(_))
        && !rhs_conjs.is_empty()
        && (rhs_conjs.iter().all(|c| {
            matches!(
                c.source,
                ConjunctSource::Struct(rsid)
                    if is_pkg_or_def_inner_struct(c.env) && lhs_has_origin(rsid)
            )
        }) || is_pure_pkg_def(rhs, &lhs_has_origin))
    {
        return lhs;
    }
    let lhs_conjs = &state.arena.vertex(lhs).conjuncts;
    if !skip_return_rhs
        && rhs_was_eval
        && matches!(&state.arena.vertex(rhs).value, VertexValue::Struct(_))
        && !lhs_conjs.is_empty()
        && (lhs_conjs.iter().all(|c| {
            matches!(
                c.source,
                ConjunctSource::Struct(lsid)
                    if is_pkg_or_def_inner_struct_rhs(c.env) && rhs_has_origin(lsid)
            )
        }) || is_pure_pkg_def(lhs, &rhs_has_origin))
    {
        return rhs;
    }

    if let Some(reused) = try_fast_reuse_pure_def(TryFastReusePureDefArgs {
        lhs,
        rhs,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }) {
        return reused;
    }

    let both_eval_non_struct = lhs_was_eval
        && rhs_was_eval
        && !matches!(
            &state.arena.vertex(lhs).value,
            VertexValue::Struct(_) | VertexValue::Bottom(_)
        )
        && !matches!(
            &state.arena.vertex(rhs).value,
            VertexValue::Struct(_) | VertexValue::Bottom(_)
        );
    let has_struct_hint = !both_eval_non_struct
        && state
            .arena
            .vertex(lhs)
            .conjuncts
            .iter()
            .chain(state.arena.vertex(rhs).conjuncts.iter())
            .any(|c| {
                matches!(
                    c.source,
                    ConjunctSource::Struct(_) | ConjunctSource::Expr(_)
                )
            });
    let combined = state.arena.alloc_vertex(Vertex::new(span));
    if has_struct_hint {
        let lhs_has_pg =
            !state.vertex_parent_groups.is_empty() && state.vertex_parent_groups.contains_key(&lhs);
        let rhs_has_pg =
            !state.vertex_parent_groups.is_empty() && state.vertex_parent_groups.contains_key(&rhs);
        let lhs_conjs_empty = state.arena.vertex(lhs).conjuncts.is_empty();
        let rhs_conjs_empty = state.arena.vertex(rhs).conjuncts.is_empty();
        if lhs_conjs_empty || lhs_has_pg {
            let lhs_env = state
                .arena
                .vertex(lhs)
                .conjuncts
                .first()
                .map_or_else(|| state.arena.vertex(rhs).conjuncts[0].env, |c| c.env);
            state.arena.vertex_mut(combined).conjuncts.push(Conjunct {
                env: lhs_env,
                source: ConjunctSource::Vertex(lhs),
                close_mode: CloseMode::Open,
                span,
                caller_env: None,
            });
        } else {
            let conjs = state.arena.vertex(lhs).conjuncts.clone();
            state.arena.vertex_mut(combined).conjuncts.extend(conjs);
        }
        if rhs_conjs_empty || rhs_has_pg {
            let fallback_env = state.arena.vertex(combined).conjuncts[0].env;
            state.arena.vertex_mut(combined).conjuncts.push(Conjunct {
                env: fallback_env,
                source: ConjunctSource::Vertex(rhs),
                close_mode: CloseMode::Open,
                span,
                caller_env: None,
            });
        } else {
            let conjs = state.arena.vertex(rhs).conjuncts.clone();
            state.arena.vertex_mut(combined).conjuncts.extend(conjs);
        }
        let pushed_del = if let Some(cur) = state.current_eval_vertex {
            state.eval_delegations.push((combined, cur));
            true
        } else {
            false
        };
        eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
            id: combined,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        });
        if pushed_del {
            state.eval_delegations.pop();
        }
    } else {
        eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
            id: lhs,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        });
        eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
            id: rhs,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        });

        let lv = state.arena.vertex(lhs).value.clone();
        let rv = state.arena.vertex(rhs).value.clone();
        let unified = call_unifier(CallUnifierArgs {
            lhs: &lv,
            rhs: &rv,
            lhs_vid: Some(lhs),
            rhs_vid: Some(rhs),
            span,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        });
        if let VertexValue::Struct(ref st) = unified {
            state
                .arena
                .vertex_mut(combined)
                .origin_structs
                .clone_from(&st.origin_structs);
        }
        state.arena.vertex_mut(combined).value = unified;
        state.arena.vertex_mut(combined).state = EvalState::Evaluated;
    }

    if can_memo_unify
        && lhs_was_eval
        && rhs_was_eval
        && state.speculative_redirects.is_empty()
        && state.transient_cycles.is_empty()
        && state.pending_cycle_checks.is_empty()
        && state.eval_delegations.is_empty()
        && state.active_parent_groups.is_empty()
        && !state.vertex_parent_groups.contains_key(&lhs)
        && !state.vertex_parent_groups.contains_key(&rhs)
    {
        let cv = state.arena.vertex(combined);
        if cv.state == EvalState::Evaluated
            && matches!(
                cv.value,
                VertexValue::Struct(_) | VertexValue::List(_) | VertexValue::Disjunction(_)
            )
            && !contains_cycle_bottom(&cv.value, &state.arena, 0)
        {
            state
                .unify_memo
                .insert((lhs, lhs_epoch, rhs, rhs_epoch), combined);
        }
    }
    combined
}

/// Arguments for [`eval_vertex_with_policies`].
pub(crate) struct EvalVertexWithPoliciesArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    /// The `id` argument.
    pub(crate) id: VertexId,
    /// The `state` argument.
    pub(crate) state: &'a0 mut EngineState<'a1, R>,
    /// The `unifier` argument.
    pub(crate) unifier: &'a2 dyn Unifier,
    /// The `bound_checker` argument.
    pub(crate) bound_checker: &'a3 B,
    /// The `closedness` argument.
    pub(crate) closedness: &'a4 C,
    /// The `cycle_detector` argument.
    pub(crate) cycle_detector: &'a5 mut CD,
    /// The `default_resolver` argument.
    pub(crate) default_resolver: &'a6 DR,
}

pub(crate) fn eval_vertex_with_policies<R, B, C, CD, DR>(
    EvalVertexWithPoliciesArgs {
        id,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: EvalVertexWithPoliciesArgs<'_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    let cur_state = state.arena.vertex(id).state;
    if cur_state == EvalState::Evaluated || cur_state == EvalState::StructExpanding {
        return;
    }
    let span = state.arena.vertex(id).span;
    if state.cancel.is_cancelled() {
        state.arena.vertex_mut(id).value =
            VertexValue::bottom(BottomKind::EvalError, "evaluation cancelled", span);
        state.arena.vertex_mut(id).state = EvalState::Evaluated;
        return;
    }
    if state.eval_depth > 1024 {
        state.arena.vertex_mut(id).value = VertexValue::bottom(
            BottomKind::StructuralCycle,
            "evaluation nests more than 1024 levels deep: a structure that is too deep, or references that depend on each other through a disjunction",
            span,
        );
        state.arena.vertex_mut(id).state = EvalState::Evaluated;
        return;
    }
    if let Err(cyc) = cycle_detector.enter_vertex(id, span) {
        state.arena.vertex_mut(id).value = VertexValue::Bottom(cyc);
        state.arena.vertex_mut(id).state = EvalState::Evaluated;
        return;
    }

    let pcc_before = state.pending_cycle_checks.len();
    let apg_mark = state.active_parent_groups.len();
    if !state.vertex_parent_groups.is_empty()
        && let Some(pgs) = state.vertex_parent_groups.get(&id).cloned()
    {
        for g in pgs {
            if !state.active_parent_groups.contains(&g) {
                state.active_parent_groups.push(g);
            }
        }
    }
    state.eval_depth += 1;
    eval_vertex_with_policies_body(EvalVertexWithPoliciesBodyArgs {
        id,
        span,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    });
    state.eval_depth -= 1;
    state.active_parent_groups.truncate(apg_mark);
    cycle_detector.exit_vertex(id);
    if state.arena.vertex(id).open_after_eval
        && state.arena.vertex(id).state == EvalState::Evaluated
        && let VertexValue::Struct(ref mut st_arc) = state.arena.vertex_mut(id).value
        && (st_arc.is_closed || !st_arc.closed_sets.is_empty())
    {
        // Only what the definition passed down is dropped. A `close(...)` call and a
        // reference to a definition close this struct themselves, and CUE keeps that.
        let st = Arc::make_mut(st_arc);
        st.closed_sets.retain(|cs| !cs.from_enclosing_def);
        st.is_closed = !st.closed_sets.is_empty();
    }
    if state.eval_depth > 0
        && matches!(
            &state.arena.vertex(id).value,
            VertexValue::Bottom(b) if b.kind == BottomKind::Cycle
        )
        && !state.transient_cycles.contains(&id)
    {
        state.transient_cycles.push(id);
    }
    if state.eval_depth > 0
        && state.pending_cycle_checks.len() > pcc_before
        && !state.pending_cycle_dependents.contains(&id)
    {
        state.pending_cycle_dependents.push(id);
    }
    if state.eval_depth == 0 && !state.pending_cycle_checks.is_empty() {
        let to_reset: SmallVec<[VertexId; 16]> = state.transient_cycles.drain(..).collect();
        for tv in to_reset {
            if state.arena.vertex(tv).state == EvalState::Evaluated {
                state.arena.vertex_mut(tv).reset_unstarted();
            }
        }
        let checks = std::mem::take(&mut state.pending_cycle_checks);
        for (cid, cspan, defs) in checks {
            let mut cur_acc = state.arena.vertex(cid).value.clone();
            if cur_acc.is_bottom() {
                continue;
            }
            for def_ev in defs {
                if state.arena.vertex(def_ev).state == EvalState::Evaluated {
                    state.arena.vertex_mut(def_ev).reset_unstarted();
                }
                state.eval_delegations.push((def_ev, cid));
                eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
                    id: def_ev,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                });
                state.eval_delegations.pop();
                let def_val = state.arena.vertex(def_ev).value.clone();
                cur_acc = call_unifier(CallUnifierArgs {
                    lhs: &cur_acc,
                    rhs: &def_val,
                    lhs_vid: None,
                    rhs_vid: Some(def_ev),
                    span: cspan,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                });
                if cur_acc.is_bottom() {
                    break;
                }
            }
            let cm = state.arena.vertex_mut(cid);
            cm.value = cur_acc;
            cm.mat_flags = 0;
        }
        let deps = std::mem::take(&mut state.pending_cycle_dependents);
        for dep_vid in deps {
            if state.arena.vertex(dep_vid).state == EvalState::Evaluated {
                state.arena.vertex_mut(dep_vid).reset_unstarted();
                eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
                    id: dep_vid,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                });
            }
        }
    }
}

// Install the fields of literal alternatives without following references
// in their children. The caller must check each surviving branch in context.
struct LiteralStructArmsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    expr: HirExprId,
    env: EnvId,
    close_mode: CloseMode,
    state: &'a0 mut EngineState<'a1, R>,
    unifier: &'a2 dyn Unifier,
    bound_checker: &'a3 B,
    closedness: &'a4 C,
    cycle_detector: &'a5 mut CD,
    default_resolver: &'a6 DR,
}

#[allow(clippy::too_many_arguments)]
fn literal_struct_arms<R, B, C, CD, DR>(
    LiteralStructArmsArgs {
        expr,
        env,
        close_mode,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: LiteralStructArmsArgs<'_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) -> Option<EmbeddingChoice>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    let HirExpr::Disjunction {
        arms, has_defaults, ..
    } = *state.hir.expr(expr)
    else {
        return None;
    };
    let literals = state.hir.disjunction_arms(arms);
    if !literals.iter().all(|arm| {
        let HirExpr::Struct { struct_id, .. } = *state.hir.expr(arm.expr) else {
            return false;
        };
        let st = state.hir.hir_struct(struct_id);
        st.embeddings.is_empty()
            && st.comprehensions.is_empty()
            && st.dynamic_fields.is_empty()
            && st.patterns.is_empty()
    }) {
        return None;
    }
    let n = literals.len();
    let mut branches = Vec::with_capacity(n);
    for i in 0..n {
        let arm = state.hir.disjunction_arms(arms)[i];
        let vid = eval_expr_with_policies(EvalExprWithPoliciesArgs {
            expr_id: arm.expr,
            env,
            close_mode,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        });
        branches.push((arm.is_default, vid));
    }
    Some((branches, has_defaults))
}

fn is_literal(c: &Conjunct, hir: &HirArena) -> bool {
    match c.source {
        ConjunctSource::Struct(_) => true,
        ConjunctSource::Expr(id) => matches!(hir.expr(id), HirExpr::Struct { .. }),
        _ => false,
    }
}

fn is_spread(c: &Conjunct, hir: &HirArena) -> bool {
    matches!(c.source, ConjunctSource::Expr(id) if matches!(hir.expr(id), HirExpr::PostfixOpen { .. }))
}

fn has_structural_self_reference(id: VertexId, hir: &HirArena, arena: &EvalArena) -> bool {
    let mut pending = SmallVec::<[(HirExprId, EnvId); 4]>::new();
    for c in &arena.vertex(id).conjuncts {
        if let ConjunctSource::Expr(expr) = c.source {
            pending.push((expr, c.env));
        }
    }
    while let Some((expr, env)) = pending.pop() {
        let scope = match *hir.expr(expr) {
            HirExpr::Binary {
                op: HirBinaryOp::And,
                lhs,
                rhs,
                ..
            } => {
                pending.push((lhs, env));
                pending.push((rhs, env));
                continue;
            }
            HirExpr::Ref {
                reference: ResolvedRef::Universe(UniverseSymbol::SelfValue),
                ..
            } => env,
            HirExpr::Ref {
                reference: ResolvedRef::Let { depth, slot },
                ..
            } => {
                let Some(scope) = walk_env_depth(env, depth, arena) else {
                    continue;
                };
                let Some((_, SlotSource::LetExpr { expr, .. })) =
                    arena.env(scope).lets.iter().find(|(s, _)| *s == slot)
                else {
                    continue;
                };
                if !matches!(
                    hir.expr(*expr),
                    HirExpr::Ref {
                        reference: ResolvedRef::Universe(UniverseSymbol::SelfValue),
                        ..
                    }
                ) {
                    continue;
                }
                scope
            }
            _ => continue,
        };
        if let Some(parent) = crate::eval_ops::enclosing_value(scope, arena)
            && let VertexValue::Struct(st) = &arena.vertex(parent).value
            && st
                .fields
                .iter()
                .any(|f| f.value == id && f.constraint != FieldConstraint::Optional)
        {
            return true;
        }
    }
    false
}

struct EvalVertexWithPoliciesBodyArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    id: VertexId,
    span: Span,
    state: &'a0 mut EngineState<'a1, R>,
    unifier: &'a2 dyn Unifier,
    bound_checker: &'a3 B,
    closedness: &'a4 C,
    cycle_detector: &'a5 mut CD,
    default_resolver: &'a6 DR,
}

#[allow(clippy::too_many_arguments)]
fn eval_vertex_with_policies_body<R, B, C, CD, DR>(
    EvalVertexWithPoliciesBodyArgs {
        id,
        span,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: EvalVertexWithPoliciesBodyArgs<'_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    state.arena.vertex_mut(id).state = EvalState::Evaluating;
    let conj_len = state.arena.vertex(id).conjuncts.len();

    // A required field directly unified with its enclosing value is a
    // structural cycle. The parent may be shared through another vertex,
    // so checking only the current materialization stack misses this edge.
    if state.hir.uses_self() && has_structural_self_reference(id, state.hir, &state.arena) {
        let vm = state.arena.vertex_mut(id);
        vm.value = VertexValue::bottom(BottomKind::StructuralCycle, "structural cycle", span);
        vm.state = EvalState::Evaluated;
        return;
    }
    if conj_len == 0 {
        state.arena.vertex_mut(id).state = EvalState::Evaluated;
        return;
    }

    if conj_len == 1 {
        let single_is_and = matches!(
            state.arena.vertex(id).conjuncts[0].source,
            ConjunctSource::Expr(eid)
                if matches!(
                    state.hir.expr(eid),
                    HirExpr::Binary {
                        op: HirBinaryOp::And,
                        ..
                    }
                )
        );
        if !single_is_and {
            let c = state.arena.vertex(id).conjuncts[0].clone();
            match &c.source {
                ConjunctSource::Struct(sid) => {
                    eval_struct_recipes_with_policies(EvalStructRecipesWithPoliciesArgs {
                        target_vid: id,
                        recipes: &[(*sid, c.env, c.close_mode, c.span, false, false)],
                        extra_struct_vals: &[],
                        span: c.span,
                        state,
                        unifier,
                        bound_checker,
                        closedness,
                        cycle_detector,
                        default_resolver,
                    });
                    return;
                }
                ConjunctSource::Vertex(vid) => {
                    let target = *vid;
                    eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
                        id: target,
                        state,
                        unifier,
                        bound_checker,
                        closedness,
                        cycle_detector,
                        default_resolver,
                    });
                    let mut val = state.arena.vertex(target).value.clone();
                    if matches!(c.close_mode, CloseMode::ShallowClosed) {
                        closedness.apply_close(&mut val, &state.arena, c.span);
                    } else if c.close_mode.is_closed() && matches!(val, VertexValue::Struct(_)) {
                        let mut recipes = Vec::new();
                        let mut extra = Vec::new();
                        if try_unwrap_vertex_recipes(TryUnwrapVertexRecipesArgs {
                            vid: target,
                            close_mode: c.close_mode,
                            span: c.span,
                            recipes: &mut recipes,
                            extra_vals: &mut extra,
                            state,
                            unifier,
                            bound_checker,
                            closedness,
                            cycle_detector,
                            default_resolver,
                        }) && extra.is_empty()
                        {
                            eval_struct_recipes_with_policies(EvalStructRecipesWithPoliciesArgs {
                                target_vid: id,
                                recipes: &recipes,
                                extra_struct_vals: &extra,
                                span: c.span,
                                state,
                                unifier,
                                bound_checker,
                                closedness,
                                cycle_detector,
                                default_resolver,
                            });
                            return;
                        }
                    }
                    state.arena.vertex_mut(id).value = val;
                    let origin_structs = state.arena.vertex(target).origin_structs.clone();
                    state.arena.vertex_mut(id).origin_structs = origin_structs;
                    state.arena.vertex_mut(id).state = EvalState::Evaluated;
                    return;
                }
                ConjunctSource::Value(val) => {
                    let mut out = (**val).clone();
                    if matches!(c.close_mode, CloseMode::ShallowClosed) {
                        closedness.apply_close(&mut out, &state.arena, c.span);
                    }
                    state.arena.vertex_mut(id).value = out;
                    state.arena.vertex_mut(id).state = EvalState::Evaluated;
                    return;
                }
                ConjunctSource::Expr(eid) => {
                    if let HirExpr::Struct {
                        struct_id,
                        span: st_span,
                    } = state.hir.expr(*eid)
                    {
                        let sid = *struct_id;
                        let encloses = c.span.file == st_span.file
                            && c.span.start <= st_span.start
                            && c.span.end >= st_span.end;
                        let force_ref = c.span != Span::dummy() && c.span != *st_span && !encloses;
                        eval_struct_recipes_with_policies(EvalStructRecipesWithPoliciesArgs {
                            target_vid: id,
                            recipes: &[(sid, c.env, c.close_mode, c.span, false, force_ref)],
                            extra_struct_vals: &[],
                            span: c.span,
                            state,
                            unifier,
                            bound_checker,
                            closedness,
                            cycle_detector,
                            default_resolver,
                        });
                        return;
                    }
                    // A recursive lookup can narrow an unmarked definition
                    // before its other alternatives have been checked.
                    if state.arena.vertex(id).is_definition
                        && matches!(
                            state.hir.expr(*eid),
                            HirExpr::Disjunction {
                                has_defaults: false,
                                ..
                            }
                        )
                        && let Some((branches, _)) = literal_struct_arms(LiteralStructArmsArgs {
                            expr: *eid,
                            env: c.env,
                            close_mode: c.close_mode,
                            state,
                            unifier,
                            bound_checker,
                            closedness,
                            cycle_detector,
                            default_resolver,
                        })
                    {
                        let vm = state.arena.vertex_mut(id);
                        vm.state = EvalState::StructExpanding;
                        vm.value = VertexValue::disj_val(DisjunctionData {
                            variants: branches
                                .iter()
                                .map(|&(_, vertex)| crate::graph::DisjunctBranch {
                                    is_default: false,
                                    vertex,
                                })
                                .collect(),
                            default_vertex: None,
                            has_marked_default: false,
                        });
                        for &(_, vid) in &branches {
                            materialize_regular_for_disjunction(
                                MaterializeRegularForDisjunctionArgs {
                                    id: vid,
                                    depth: 0,
                                    state,
                                    unifier,
                                    bound_checker,
                                    closedness,
                                    cycle_detector,
                                    default_resolver,
                                },
                            );
                        }
                        let value = crate::eval_ops::normalize_checked_disjunction(
                            NormalizeCheckedDisjunctionArgs {
                                branches,
                                has_defaults: false,
                                span: c.span,
                                state,
                                unifier,
                                bound_checker,
                                closedness,
                                cycle_detector,
                                default_resolver,
                            },
                        );
                        let vm = state.arena.vertex_mut(id);
                        vm.value = value;
                        vm.state = EvalState::Evaluated;
                        return;
                    }
                    let res_vid = eval_expr_with_policies(EvalExprWithPoliciesArgs {
                        expr_id: *eid,
                        env: c.env,
                        close_mode: c.close_mode,
                        state,
                        unifier,
                        bound_checker,
                        closedness,
                        cycle_detector,
                        default_resolver,
                    });
                    let val = state.arena.vertex(res_vid).value.clone();
                    state.arena.vertex_mut(id).value = val;
                    let origin_structs = state.arena.vertex(res_vid).origin_structs.clone();
                    state.arena.vertex_mut(id).origin_structs = origin_structs;
                    state.arena.vertex_mut(id).state = EvalState::Evaluated;
                    return;
                }
            }
        }
    }

    let conjuncts = state.arena.vertex(id).conjuncts.clone();

    if state.arena.vertex(id).lazy_list_pair
        && conjuncts.len() == 2
        && let (ConjunctSource::Vertex(ea), ConjunctSource::Vertex(eb)) =
            (&conjuncts[0].source, &conjuncts[1].source)
    {
        let (ea, eb) = (*ea, *eb);
        eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
            id: eb,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        });
        if matches!(&state.arena.vertex(eb).value, VertexValue::Disjunction(_)) {
            let ea_is_ref_or_eval = {
                let ev = state.arena.vertex(ea);
                ev.state == EvalState::Evaluated
                    || (ev.conjuncts.len() == 1
                        && matches!(
                            ev.conjuncts[0].source,
                            ConjunctSource::Expr(eid)
                                if matches!(
                                    state.hir.expr(eid),
                                    HirExpr::Ref { .. } | HirExpr::Selector { .. }
                                )
                        ))
            };
            if ea_is_ref_or_eval {
                eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
                    id: ea,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                });
                if let Some(reused) = try_fast_reuse_pure_def(TryFastReusePureDefArgs {
                    lhs: ea,
                    rhs: eb,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                }) {
                    let val = state.arena.vertex(reused).value.clone();
                    let origins = state.arena.vertex(reused).origin_structs.clone();
                    state.arena.vertex_mut(id).origin_structs = origins;
                    state.arena.vertex_mut(id).value = val;
                    state.arena.vertex_mut(id).state = EvalState::Evaluated;
                    return;
                }
            }
        } else {
            eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
                id: ea,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            let a_val = state.arena.vertex(ea).value.clone();
            let b_val = state.arena.vertex(eb).value.clone();
            if matches!(
                (&a_val, &b_val),
                (VertexValue::Struct(_), VertexValue::Struct(_))
            ) {
                let unified_vid = unify_vertices_with_policies(UnifyVerticesWithPoliciesArgs {
                    lhs: ea,
                    rhs: eb,
                    span,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                });
                let val = state.arena.vertex(unified_vid).value.clone();
                let origins = state.arena.vertex(unified_vid).origin_structs.clone();
                state.arena.vertex_mut(id).origin_structs = origins;
                state.arena.vertex_mut(id).value = val;
            } else {
                let unified = call_unifier(CallUnifierArgs {
                    lhs: &a_val,
                    rhs: &b_val,
                    lhs_vid: Some(ea),
                    rhs_vid: Some(eb),
                    span,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                });
                state.arena.vertex_mut(id).value = unified;
            }
            state.arena.vertex_mut(id).state = EvalState::Evaluated;
            return;
        }
    }

    // Flatten top-level `&` expressions in conjuncts so cyclic arms inside `s1: s2 & {a: 1}`
    // can defer and retry against non-cyclic arms just like separate conjunct declarations.
    // Keep definition operands together so a root ellipsis can open their shared scope.
    let mut flat_conjuncts: Vec<Conjunct> = Vec::with_capacity(conjuncts.len());
    {
        let mut stack: Vec<Conjunct> = conjuncts.iter().cloned().rev().collect();
        while let Some(item) = stack.pop() {
            if item.caller_env.is_none()
                && !matches!(item.close_mode, CloseMode::RecursiveClosed { .. })
                && let ConjunctSource::Expr(eid) = item.source
                && let HirExpr::Binary {
                    op: HirBinaryOp::And,
                    lhs,
                    rhs,
                    ..
                } = state.hir.expr(eid).clone()
            {
                state.arena.vertex_mut(id).is_explicit_unify = true;
                let child_cm = match item.close_mode {
                    CloseMode::InheritedClosed {
                        allow_embedding_siblings,
                    } => CloseMode::InheritedChildren {
                        allow_embedding_siblings,
                    },
                    other => other,
                };
                stack.push(Conjunct {
                    env: item.env,
                    source: ConjunctSource::Expr(rhs),
                    close_mode: child_cm,
                    span: item.span,
                    caller_env: None,
                });
                stack.push(Conjunct {
                    env: item.env,
                    source: ConjunctSource::Expr(lhs),
                    close_mode: child_cm,
                    span: item.span,
                    caller_env: None,
                });
                continue;
            }
            flat_conjuncts.push(item);
        }
    }
    let conjuncts = flat_conjuncts;
    // A spread and a literal declared at the same field of one
    // definition contribute to the same closed set. Keep independent
    // enclosing definitions separate.
    let local_spread = conjuncts.len() > 1
        && conjuncts.iter().all(|c| {
            c.env == conjuncts[0].env
                && c.close_mode.is_inherited_closed()
                && matches!(c.source, ConjunctSource::Expr(_))
                && (is_literal(c, state.hir) || is_spread(c, state.hir))
        })
        && conjuncts.iter().any(|c| is_spread(c, state.hir));
    let tc_mark = state.transient_cycles.len();
    let mut recipes: Vec<Recipe> = Vec::new();
    let mut recipe_caller_envs: Vec<Option<EnvId>> = Vec::new();
    let mut extra_vals: Vec<VertexId> = Vec::new();
    let mut hard_err: Option<BottomPayload> = None;
    let mut unwrapped_evaluated = false;

    for c in &conjuncts {
        let ce = c.caller_env.unwrap_or(c.env);
        match &c.source {
            ConjunctSource::Struct(sid) => {
                recipes.push((*sid, c.env, c.close_mode, c.span, false, false));
                recipe_caller_envs.push(Some(ce));
            }
            ConjunctSource::Expr(eid) => {
                if matches!(
                    state.hir.expr(*eid),
                    HirExpr::Binary {
                        op: HirBinaryOp::And,
                        ..
                    }
                ) {
                    state.arena.vertex_mut(id).is_explicit_unify = true;
                }
                let before_r = recipes.len();
                let before_e = extra_vals.len();
                let unwrapped = try_collect_struct_recipes(TryCollectStructRecipesArgs {
                    expr_id: *eid,
                    env: c.env,
                    close_mode: c.close_mode,
                    recipes: &mut recipes,
                    extra_vals: &mut extra_vals,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                });
                if unwrapped && extra_vals.len() == before_e {
                    if matches!(
                        state.hir.expr(*eid),
                        HirExpr::Ref { .. } | HirExpr::Selector { .. }
                    ) {
                        unwrapped_evaluated = true;
                    }
                    let expr_span = state.hir.expr(*eid).span();
                    let encloses = c.span.file == expr_span.file
                        && c.span.start <= expr_span.start
                        && c.span.end >= expr_span.end;
                    if c.span != Span::dummy() && c.span != expr_span && !encloses {
                        for r in &mut recipes[before_r..] {
                            r.3 = c.span;
                            r.5 = true;
                        }
                    }
                    if local_spread {
                        for r in &mut recipes[before_r..] {
                            r.2 = CloseMode::DefinitionPart {
                                definition: id,
                                inherited: true,
                                allow_embedding_siblings: current_allow_siblings(ce, state),
                            };
                        }
                    }
                    recipe_caller_envs.resize(recipes.len(), Some(ce));
                } else {
                    recipes.truncate(before_r);
                    extra_vals.truncate(before_e);
                    let ev = eval_expr_with_policies(EvalExprWithPoliciesArgs {
                        expr_id: *eid,
                        env: c.env,
                        close_mode: c.close_mode,
                        state,
                        unifier,
                        bound_checker,
                        closedness,
                        cycle_detector,
                        default_resolver,
                    });
                    if let VertexValue::Bottom(b) = &state.arena.vertex(ev).value
                        && b.is_hard_error()
                        && !(b.kind == BottomKind::Cycle && conjuncts.len() > 1)
                        && hard_err.is_none()
                    {
                        hard_err = Some(b.clone());
                    }
                    if matches!(&state.arena.vertex(ev).value, VertexValue::Bottom(b) if b.kind == BottomKind::Cycle)
                        && conjuncts.len() > 1
                    {
                        let retry_v = state.arena.alloc_vertex(Vertex::new(c.span));
                        state.arena.vertex_mut(retry_v).conjuncts.push(c.clone());
                        state.arena.vertex_mut(retry_v).value =
                            state.arena.vertex(ev).value.clone();
                        state.arena.vertex_mut(retry_v).state = EvalState::Evaluated;
                        extra_vals.push(retry_v);
                    } else {
                        extra_vals.push(ev);
                    }
                }
            }
            ConjunctSource::Vertex(vid) => {
                let target = *vid;
                let target_is_field_ref = state.arena.vertex(target).conjuncts.len() == 1
                    && matches!(
                        state.arena.vertex(target).conjuncts[0].source,
                        ConjunctSource::Expr(eid)
                            if matches!(
                                state.hir.expr(eid),
                                HirExpr::Ref { .. } | HirExpr::Selector { .. }
                            )
                    );
                let target_has_pg = !state.vertex_parent_groups.is_empty()
                    && state.vertex_parent_groups.contains_key(&target);
                let before_r = recipes.len();
                let before_e = extra_vals.len();
                let unwrapped = !target_is_field_ref
                    && !target_has_pg
                    && try_unwrap_vertex_recipes(TryUnwrapVertexRecipesArgs {
                        vid: target,
                        close_mode: c.close_mode,
                        span: c.span,
                        recipes: &mut recipes,
                        extra_vals: &mut extra_vals,
                        state,
                        unifier,
                        bound_checker,
                        closedness,
                        cycle_detector,
                        default_resolver,
                    });
                if unwrapped && extra_vals.len() == before_e {
                    recipe_caller_envs.resize(recipes.len(), Some(ce));
                } else {
                    recipes.truncate(before_r);
                    extra_vals.truncate(before_e);
                    eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
                        id: target,
                        state,
                        unifier,
                        bound_checker,
                        closedness,
                        cycle_detector,
                        default_resolver,
                    });
                    if let VertexValue::Bottom(b) = &state.arena.vertex(target).value
                        && b.is_hard_error()
                        && !(b.kind == BottomKind::Cycle && conjuncts.len() > 1)
                        && hard_err.is_none()
                    {
                        hard_err = Some(b.clone());
                    }
                    extra_vals.push(target);
                }
            }
            ConjunctSource::Value(v) => {
                let ev = state.arena.alloc_val((**v).clone(), c.span);
                extra_vals.push(ev);
            }
        }
    }

    if let Some(err) = hard_err {
        state.arena.vertex_mut(id).value = VertexValue::Bottom(err);
        state.arena.vertex_mut(id).state = EvalState::Evaluated;
        return;
    }

    if !recipes.is_empty()
        && extra_vals.iter().all(|&ev| {
            matches!(
                &state.arena.vertex(ev).value,
                VertexValue::Top | VertexValue::Struct(_)
            )
        })
    {
        eval_struct_recipes_with_caller_envs(EvalStructRecipesWithCallerEnvsArgs {
            target_vid: id,
            recipes: &recipes,
            extra_struct_vals: &extra_vals,
            caller_envs: &recipe_caller_envs,
            span,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        });
        return;
    }

    if !recipes.is_empty()
        && !unwrapped_evaluated
        && extra_vals.iter().all(|&ev| {
            matches!(
                &state.arena.vertex(ev).value,
                VertexValue::Top | VertexValue::Struct(_) | VertexValue::Disjunction(_)
            )
        })
        && let Some(disj_idx) = extra_vals
            .iter()
            .position(|&ev| matches!(&state.arena.vertex(ev).value, VertexValue::Disjunction(_)))
        && let VertexValue::Disjunction(d) = state.arena.vertex(extra_vals[disj_idx]).value.clone()
    {
        let mut branches: Vec<(bool, VertexId)> = Vec::with_capacity(d.variants.len());
        let is_exp = state.arena.vertex(id).is_explicit_unify;
        let ref_sp = state.arena.vertex(id).ref_span;
        for b in &d.variants {
            let arm_val = state.arena.vertex(b.vertex).value.clone();
            if let VertexValue::Bottom(bot) = arm_val {
                let bv = state.arena.alloc_val(VertexValue::Bottom(bot), span);
                branches.push((b.is_default, bv));
            } else {
                let cand = state.arena.alloc_vertex(Vertex::new(span));
                state.arena.vertex_mut(cand).is_explicit_unify = is_exp;
                state.arena.vertex_mut(cand).ref_span = ref_sp;
                for (ri, &(sid, env, cm, rspan, is_emb, is_exp_r)) in recipes.iter().enumerate() {
                    let _ = (is_emb, is_exp_r);
                    let c_env = recipe_caller_envs.get(ri).copied().flatten();
                    state.arena.vertex_mut(cand).conjuncts.push(Conjunct {
                        env,
                        source: ConjunctSource::Struct(sid),
                        close_mode: cm,
                        span: rspan,
                        caller_env: c_env,
                    });
                }
                for (ei, &ev) in extra_vals.iter().enumerate() {
                    let use_ev = if ei == disj_idx { b.vertex } else { ev };
                    let ev_env = state
                        .arena
                        .vertex(use_ev)
                        .conjuncts
                        .first()
                        .map_or_else(|| recipes[0].1, |c| c.env);
                    state.arena.vertex_mut(cand).conjuncts.push(Conjunct {
                        env: ev_env,
                        source: ConjunctSource::Vertex(use_ev),
                        close_mode: CloseMode::Open,
                        span,
                        caller_env: None,
                    });
                }
                let pushed_del = if let Some(cur) = state.current_eval_vertex
                    && cur != id
                {
                    state.eval_delegations.push((cand, cur));
                    true
                } else {
                    false
                };
                state.eval_delegations.push((cand, id));
                eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
                    id: cand,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                });
                let mut pushed_redir = 0usize;
                let mut cur_opt = Some(id);
                let max_steps = state.eval_delegations.len() + 1;
                let mut steps = 0usize;
                while let Some(target) = cur_opt {
                    if steps >= max_steps {
                        break;
                    }
                    steps += 1;
                    if target != cand {
                        state.speculative_redirects.push((target, cand));
                        pushed_redir += 1;
                    }
                    cur_opt = state
                        .eval_delegations
                        .iter()
                        .rev()
                        .find(|&&(child, _)| child == target)
                        .map(|&(_, parent)| parent);
                }
                materialize_regular_for_disjunction(MaterializeRegularForDisjunctionArgs {
                    id: cand,
                    depth: 0,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                });
                for _ in 0..pushed_redir {
                    state.speculative_redirects.pop();
                }
                state.eval_delegations.pop();
                if pushed_del {
                    state.eval_delegations.pop();
                }
                branches.push((b.is_default, cand));
            }
        }
        let norm =
            crate::eval_ops::normalize_checked_disjunction(NormalizeCheckedDisjunctionArgs {
                branches,
                has_defaults: d.has_marked_default,
                span,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
        if let VertexValue::Struct(ref st) = norm {
            state
                .arena
                .vertex_mut(id)
                .origin_structs
                .clone_from(&st.origin_structs);
        }
        state.arena.vertex_mut(id).value = norm;
        state.arena.vertex_mut(id).state = EvalState::Evaluated;
        return;
    }

    if !recipes.is_empty() {
        let struct_vid = state.arena.alloc_vertex(Vertex::new(span));
        state.arena.vertex_mut(struct_vid).is_explicit_unify =
            state.arena.vertex(id).is_explicit_unify;
        state.arena.vertex_mut(struct_vid).ref_span = state.arena.vertex(id).ref_span;
        eval_struct_recipes_with_caller_envs(EvalStructRecipesWithCallerEnvsArgs {
            target_vid: struct_vid,
            recipes: &recipes,
            extra_struct_vals: &[],
            caller_envs: &recipe_caller_envs,
            span,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        });
        extra_vals.insert(0, struct_vid);
    }

    let prev_eval_target = state.current_eval_vertex;
    state.current_eval_vertex = Some(id);
    let mut acc = VertexValue::Top;
    let mut acc_vid: Option<VertexId> = None;
    let mut has_acc = false;
    let mut deferred_cyclic: SmallVec<[VertexId; 4]> = SmallVec::new();

    for &ev in &extra_vals {
        state.eval_delegations.push((ev, id));
        eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
            id: ev,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        });
        state.eval_delegations.pop();
        let ev_val = state.arena.vertex(ev).value.clone();
        if matches!(&ev_val, VertexValue::Bottom(b) if b.kind == BottomKind::Cycle)
            && extra_vals.len() > 1
        {
            deferred_cyclic.push(ev);
            continue;
        }
        if has_acc {
            if let Some(aid) = acc_vid
                && matches!(
                    (&acc, &ev_val),
                    (VertexValue::Struct(_), VertexValue::Disjunction(_))
                        | (VertexValue::Disjunction(_), VertexValue::Struct(_))
                )
                && let Some(reused) = try_fast_reuse_pure_def(TryFastReusePureDefArgs {
                    lhs: aid,
                    rhs: ev,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                })
            {
                acc = state.arena.vertex(reused).value.clone();
                acc_vid = Some(reused);
                continue;
            }
            acc = call_unifier(CallUnifierArgs {
                lhs: &acc,
                rhs: &ev_val,
                lhs_vid: acc_vid,
                rhs_vid: Some(ev),
                span,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            acc_vid = None;
        } else {
            acc = ev_val;
            acc_vid = Some(ev);
            has_acc = true;
        }
        if acc.is_bottom() {
            break;
        }
    }

    if !deferred_cyclic.is_empty() && !acc.is_bottom() && !acc.is_top() && has_acc {
        let partial_vid = state.arena.alloc_val(acc.clone(), span);
        state.speculative_redirects.push((id, partial_vid));
        let to_reset: SmallVec<[VertexId; 16]> = state.transient_cycles.drain(tc_mark..).collect();
        for tv in to_reset {
            if tv != id && state.arena.vertex(tv).state == EvalState::Evaluated {
                state.arena.vertex_mut(tv).reset_unstarted();
            }
        }
        let mut still_cyclic: SmallVec<[VertexId; 4]> = SmallVec::new();
        for &def_ev in &deferred_cyclic {
            if state.arena.vertex(def_ev).state == EvalState::Evaluated {
                state.arena.vertex_mut(def_ev).reset_unstarted();
            }
            state.eval_delegations.push((def_ev, id));
            eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
                id: def_ev,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            state.eval_delegations.pop();
            let def_val = state.arena.vertex(def_ev).value.clone();
            if matches!(&def_val, VertexValue::Bottom(b) if b.kind == BottomKind::Cycle)
                && state.eval_depth > 1
            {
                still_cyclic.push(def_ev);
                continue;
            }
            acc = call_unifier(CallUnifierArgs {
                lhs: &acc,
                rhs: &def_val,
                lhs_vid: acc_vid,
                rhs_vid: Some(def_ev),
                span,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            acc_vid = None;
            if acc.is_bottom() {
                break;
            }
        }
        state.speculative_redirects.pop();
        if !still_cyclic.is_empty() && !acc.is_bottom() {
            let post_reset: SmallVec<[VertexId; 16]> =
                state.transient_cycles.drain(tc_mark..).collect();
            for tv in post_reset {
                if tv != id && state.arena.vertex(tv).state == EvalState::Evaluated {
                    state.arena.vertex_mut(tv).reset_unstarted();
                }
            }
            state.pending_cycle_checks.push((id, span, still_cyclic));
        }
    } else if !deferred_cyclic.is_empty() && (!has_acc || !acc.is_bottom()) {
        acc = state.arena.vertex(deferred_cyclic[0]).value.clone();
    }
    state.transient_cycles.truncate(tc_mark);
    state.current_eval_vertex = prev_eval_target;

    if let VertexValue::Struct(ref st) = acc {
        let mut origins = st.origin_structs.clone();
        for &ev_id in &extra_vals {
            for &os in &state.arena.vertex(ev_id).origin_structs {
                if !origins.contains(&os) {
                    origins.push(os);
                }
            }
        }
        state.arena.vertex_mut(id).origin_structs = origins;
    }
    state.arena.vertex_mut(id).value = acc;
    state.arena.vertex_mut(id).state = EvalState::Evaluated;
}

/// Arguments for [`try_collect_struct_recipes`].
pub(crate) struct TryCollectStructRecipesArgs<
    'a0,
    'a1,
    'a2,
    'a3,
    'a4,
    'a5,
    'a6,
    'a7,
    'a8,
    R,
    B,
    C,
    CD,
    DR,
> where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    /// The `expr_id` argument.
    pub(crate) expr_id: HirExprId,
    /// The `env` argument.
    pub(crate) env: EnvId,
    /// The `close_mode` argument.
    pub(crate) close_mode: CloseMode,
    /// The `recipes` argument.
    pub(crate) recipes: &'a0 mut Vec<Recipe>,
    /// The `extra_vals` argument.
    pub(crate) extra_vals: &'a1 mut Vec<VertexId>,
    /// The `state` argument.
    pub(crate) state: &'a2 mut EngineState<'a3, R>,
    /// The `unifier` argument.
    pub(crate) unifier: &'a4 dyn Unifier,
    /// The `bound_checker` argument.
    pub(crate) bound_checker: &'a5 B,
    /// The `closedness` argument.
    pub(crate) closedness: &'a6 C,
    /// The `cycle_detector` argument.
    pub(crate) cycle_detector: &'a7 mut CD,
    /// The `default_resolver` argument.
    pub(crate) default_resolver: &'a8 DR,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn try_collect_struct_recipes<R, B, C, CD, DR>(
    TryCollectStructRecipesArgs {
        expr_id,
        env,
        close_mode,
        recipes,
        extra_vals,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: TryCollectStructRecipesArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) -> bool
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    let expr = state.hir.expr(expr_id).clone();
    match expr {
        HirExpr::Struct { struct_id, span } => {
            recipes.push((struct_id, env, close_mode, span, false, false));
            true
        }
        HirExpr::Binary {
            op: HirBinaryOp::And,
            lhs,
            rhs,
            ..
        } => {
            let before_r = recipes.len();
            let before_e = extra_vals.len();
            if let CloseMode::RecursiveClosed {
                allow_embedding_siblings,
            } = close_mode
            {
                let mut pending: SmallVec<[HirExprId; 4]> = smallvec::smallvec![rhs, lhs];
                let mut local_literals: SmallVec<[usize; 4]> = SmallVec::new();
                while let Some(operand) = pending.pop() {
                    let mode = match state.hir.expr(operand) {
                        HirExpr::Binary {
                            op: HirBinaryOp::And,
                            lhs,
                            rhs,
                            ..
                        } => {
                            pending.push(*rhs);
                            pending.push(*lhs);
                            continue;
                        }
                        HirExpr::Struct { .. } => {
                            local_literals.push(recipes.len());
                            CloseMode::InheritedClosed {
                                allow_embedding_siblings,
                            }
                        }
                        _ => close_mode,
                    };
                    if !try_collect_struct_recipes(TryCollectStructRecipesArgs {
                        expr_id: operand,
                        env,
                        close_mode: mode,
                        recipes,
                        extra_vals,
                        state,
                        unifier,
                        bound_checker,
                        closedness,
                        cycle_detector,
                        default_resolver,
                    }) {
                        let value = eval_expr_with_policies(EvalExprWithPoliciesArgs {
                            expr_id: operand,
                            env,
                            close_mode: mode,
                            state,
                            unifier,
                            bound_checker,
                            closedness,
                            cycle_detector,
                            default_resolver,
                        });
                        if !matches!(state.arena.vertex(value).value, VertexValue::Struct(_)) {
                            recipes.truncate(before_r);
                            extra_vals.truncate(before_e);
                            return false;
                        }
                        extra_vals.push(value);
                    }
                }
                if recipes.len() == before_r {
                    extra_vals.truncate(before_e);
                    return false;
                }
                if recipes[before_r..]
                    .iter()
                    .any(|recipe| state.hir.hir_struct(recipe.0).has_ellipsis)
                    || extra_vals[before_e..].iter().any(|&vid| {
                        matches!(&state.arena.vertex(vid).value, VertexValue::Struct(st) if st.has_ellipsis)
                    })
                {
                    // The ellipsis opens the definition's own conjuncts at this level.
                    // Each referenced definition and nested field retains its own closedness.
                    for index in local_literals {
                        recipes[index].2 = CloseMode::InheritedChildren { allow_embedding_siblings };
                    }
                }
                return true;
            }
            let ok_l = try_collect_struct_recipes(TryCollectStructRecipesArgs {
                expr_id: lhs,
                env,
                close_mode,
                recipes,
                extra_vals,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            if !ok_l {
                recipes.truncate(before_r);
                extra_vals.truncate(before_e);
                let ev = eval_expr_with_policies(EvalExprWithPoliciesArgs {
                    expr_id: lhs,
                    env,
                    close_mode,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                });
                if matches!(state.arena.vertex(ev).value, VertexValue::Struct(_)) {
                    extra_vals.push(ev);
                } else {
                    return false;
                }
            }
            let ok_r = try_collect_struct_recipes(TryCollectStructRecipesArgs {
                expr_id: rhs,
                env,
                close_mode,
                recipes,
                extra_vals,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            if !ok_r {
                if ok_l && recipes.len() > before_r {
                    let ev = eval_expr_with_policies(EvalExprWithPoliciesArgs {
                        expr_id: rhs,
                        env,
                        close_mode,
                        state,
                        unifier,
                        bound_checker,
                        closedness,
                        cycle_detector,
                        default_resolver,
                    });
                    if matches!(state.arena.vertex(ev).value, VertexValue::Struct(_)) {
                        extra_vals.push(ev);
                        return true;
                    }
                }
                recipes.truncate(before_r);
                extra_vals.truncate(before_e);
                return false;
            }
            if recipes.len() == before_r {
                extra_vals.truncate(before_e);
                return false;
            }
            true
        }
        HirExpr::Call {
            func,
            args,
            ellipsis: None,
            ..
        } if matches!(
            state.hir.expr(func),
            HirExpr::Ref {
                reference: ResolvedRef::Universe(UniverseSymbol::Close),
                ..
            }
        ) && matches!(close_mode, CloseMode::Open | CloseMode::ShallowClosed) =>
        {
            let &[arg] = state.hir.expr_list(args) else {
                return false;
            };
            // Closing an already evaluated snapshot would lose guards whose
            // inputs become concrete only after the outer unification.
            let start = recipes.len();
            let extra = extra_vals.len();
            if try_collect_struct_recipes(TryCollectStructRecipesArgs {
                expr_id: arg,
                env,
                close_mode: CloseMode::Open,
                recipes,
                extra_vals,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            }) && extra_vals.len() == extra
                && recipes.len() > start
            {
                let parts = &mut recipes[start..];
                if parts.iter().all(|r| matches!(r.2, CloseMode::Open)) {
                    let mode = if parts.len() == 1 {
                        CloseMode::ShallowClosed
                    } else {
                        CloseMode::CloseCall { call: expr_id, env }
                    };
                    for part in parts {
                        part.2 = mode;
                    }
                    return true;
                }
                // Nested close calls are idempotent. `close(#Def)` closes the outermost struct
                // only: the structs `#Def` declares inline stay as open as they are in CUE.
                if parts.iter().all(|r| r.2.is_closed()) {
                    let mode = if parts.len() == 1 {
                        CloseMode::ShallowClosed
                    } else {
                        CloseMode::CloseCall { call: expr_id, env }
                    };
                    for part in parts.iter_mut() {
                        if matches!(part.2, CloseMode::RecursiveClosed { .. }) {
                            part.2 = mode;
                        }
                    }
                    return true;
                }
            }
            recipes.truncate(start);
            extra_vals.truncate(extra);
            false
        }
        HirExpr::Ref { reference, span } => {
            try_collect_recipes_from_ref(TryCollectRecipesFromRefArgs {
                reference,
                env,
                close_mode,
                span,
                recipes,
                extra_vals,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            })
        }
        HirExpr::Selector { base, label, span } => {
            let base_vid = eval_expr_with_policies(EvalExprWithPoliciesArgs {
                expr_id: base,
                env,
                close_mode: CloseMode::Open,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            let eff_close = if matches!(close_mode, CloseMode::PostfixOpened { .. }) {
                close_mode
            } else if label.is_definition() {
                let allow_sib = current_allow_siblings(env, state);
                CloseMode::RecursiveClosed {
                    allow_embedding_siblings: allow_sib,
                }
            } else {
                close_mode
            };
            let target_root = match &state.arena.vertex(base_vid).value {
                VertexValue::Builtin(BuiltinTarget::CuePackage { root_vertex, .. }) => {
                    Some(*root_vertex)
                }
                VertexValue::Struct(_) => Some(base_vid),
                _ => None,
            };
            if let Some(root_v) = target_root {
                eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
                    id: root_v,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                });
                if let VertexValue::Struct(st) = &state.arena.vertex(root_v).value
                    && let Some(slot) = st.get_field(label)
                    && slot.constraint != FieldConstraint::Optional
                {
                    let slot_v = slot.value;
                    // A selected child is a closed value in its own right.
                    // Its former siblings no longer contribute allowed fields.
                    let conjuncts = &state.arena.vertex(slot_v).conjuncts;
                    let eff_close = if matches!(eff_close, CloseMode::Open)
                        && !conjuncts.is_empty()
                        && conjuncts.iter().all(|c| c.close_mode.is_inherited_closed())
                    {
                        CloseMode::RecursiveClosed {
                            allow_embedding_siblings: current_allow_siblings(env, state),
                        }
                    } else {
                        eff_close
                    };
                    return try_unwrap_vertex_recipes(TryUnwrapVertexRecipesArgs {
                        vid: slot_v,
                        close_mode: eff_close,
                        span,
                        recipes,
                        extra_vals,
                        state,
                        unifier,
                        bound_checker,
                        closedness,
                        cycle_detector,
                        default_resolver,
                    });
                }
            }
            false
        }
        HirExpr::PostfixOpen { expr, .. } => {
            let allow_sib = current_allow_siblings(env, state);
            let opened_cm = CloseMode::PostfixOpened {
                allow_embedding_siblings: allow_sib,
            };
            let before_r = recipes.len();
            let before_e = extra_vals.len();
            if try_collect_struct_recipes(TryCollectStructRecipesArgs {
                expr_id: expr,
                env,
                close_mode: opened_cm,
                recipes,
                extra_vals,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            }) {
                true
            } else {
                recipes.truncate(before_r);
                extra_vals.truncate(before_e);
                false
            }
        }
        _ => false,
    }
}

struct TryCollectRecipesFromRefArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    reference: ResolvedRef,
    env: EnvId,
    close_mode: CloseMode,
    span: Span,
    recipes: &'a0 mut Vec<Recipe>,
    extra_vals: &'a1 mut Vec<VertexId>,
    state: &'a2 mut EngineState<'a3, R>,
    unifier: &'a4 dyn Unifier,
    bound_checker: &'a5 B,
    closedness: &'a6 C,
    cycle_detector: &'a7 mut CD,
    default_resolver: &'a8 DR,
}

#[allow(clippy::too_many_arguments)]
fn try_collect_recipes_from_ref<R, B, C, CD, DR>(
    TryCollectRecipesFromRefArgs {
        reference,
        env,
        close_mode,
        span,
        recipes,
        extra_vals,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: TryCollectRecipesFromRefArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) -> bool
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    match reference {
        ResolvedRef::Field { depth, label } => {
            let Some(target_env) = walk_env_depth(env, depth, &state.arena) else {
                return false;
            };
            let Some(struct_vid) = state.arena.env(target_env).vertex else {
                return false;
            };
            if state.active_expand.contains(&struct_vid) {
                return false;
            }
            let eff_close = if matches!(close_mode, CloseMode::PostfixOpened { .. }) {
                close_mode
            } else if label.is_definition() {
                let allow_sib = current_allow_siblings(target_env, state);
                CloseMode::RecursiveClosed {
                    allow_embedding_siblings: allow_sib,
                }
            } else {
                close_mode
            };
            if state.arena.vertex(struct_vid).state == EvalState::Unstarted {
                eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
                    id: struct_vid,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                });
            }
            if let VertexValue::Struct(st) = &state.arena.vertex(struct_vid).value
                && let Some(slot) = st.get_field(label)
                && slot.constraint != FieldConstraint::Optional
            {
                let slot_v = slot.value;
                // A let can embed its own enclosing struct. Reinstalling
                // its recipes creates a fresh let scope on each lookup.
                // Reuse the fields already known in the original scope.
                let source = state.arena.vertex(slot_v);
                if matches!(source.value, VertexValue::Struct(_))
                    && (source.state == EvalState::StructExpanding
                        || state.active_def_lookups.contains(&slot_v))
                {
                    let mut scope = env;
                    while scope != target_env {
                        let frame = state.arena.env(scope);
                        if frame
                            .hir_struct
                            .is_some_and(|sid| source.origin_structs.contains(&sid))
                            && frame.lets.iter().any(|(_, src)| {
                                matches!(
                                    src,
                                    SlotSource::LetExpr {
                                        evaluating: true,
                                        ..
                                    }
                                )
                            })
                        {
                            extra_vals.push(slot_v);
                            return true;
                        }
                        let Some(parent) = frame.parent else { break };
                        scope = parent;
                    }
                }
                return try_unwrap_vertex_recipes(TryUnwrapVertexRecipesArgs {
                    vid: slot_v,
                    close_mode: eff_close,
                    span,
                    recipes,
                    extra_vals,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                });
            }
            false
        }
        ResolvedRef::Let { depth, slot } => {
            let Some(target_env) = walk_env_depth(env, depth, &state.arena) else {
                return false;
            };
            let vid = lookup_let_slot(LookupLetSlotArgs {
                env: target_env,
                slot,
                span,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            let before_r = recipes.len();
            if try_unwrap_vertex_recipes(TryUnwrapVertexRecipesArgs {
                vid,
                close_mode,
                span,
                recipes,
                extra_vals,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            }) {
                for r in &mut recipes[before_r..] {
                    if span != Span::dummy() {
                        r.3 = span;
                    }
                    r.5 = true;
                }
                true
            } else {
                false
            }
        }
        _ => false,
    }
}

/// Arguments for [`try_unwrap_vertex_recipes`].
pub(crate) struct TryUnwrapVertexRecipesArgs<
    'a0,
    'a1,
    'a2,
    'a3,
    'a4,
    'a5,
    'a6,
    'a7,
    'a8,
    R,
    B,
    C,
    CD,
    DR,
> where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    /// The `vid` argument.
    pub(crate) vid: VertexId,
    /// The `close_mode` argument.
    pub(crate) close_mode: CloseMode,
    /// The `span` argument.
    pub(crate) span: Span,
    /// The `recipes` argument.
    pub(crate) recipes: &'a0 mut Vec<Recipe>,
    /// The `extra_vals` argument.
    pub(crate) extra_vals: &'a1 mut Vec<VertexId>,
    /// The `state` argument.
    pub(crate) state: &'a2 mut EngineState<'a3, R>,
    /// The `unifier` argument.
    pub(crate) unifier: &'a4 dyn Unifier,
    /// The `bound_checker` argument.
    pub(crate) bound_checker: &'a5 B,
    /// The `closedness` argument.
    pub(crate) closedness: &'a6 C,
    /// The `cycle_detector` argument.
    pub(crate) cycle_detector: &'a7 mut CD,
    /// The `default_resolver` argument.
    pub(crate) default_resolver: &'a8 DR,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn try_unwrap_vertex_recipes<R, B, C, CD, DR>(
    TryUnwrapVertexRecipesArgs {
        vid,
        close_mode,
        span,
        recipes,
        extra_vals,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: TryUnwrapVertexRecipesArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) -> bool
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    if state.active_expand.contains(&vid) || state.arena.vertex(vid).postfix_opened {
        return false;
    }
    state.active_expand.push(vid);
    let vertex = state.arena.vertex(vid);
    let named_definition = vertex.is_definition;
    let opened_after_eval = vertex.open_after_eval;
    let conjuncts = vertex.conjuncts.clone();
    // Repeated declarations have the same semantics as a single
    // conjunction. A local literal can refine a referenced definition,
    // while the referenced definition still restricts additional fields.
    let repeated = conjuncts.len() > 1
        && (named_definition || conjuncts.iter().all(|c| c.close_mode.is_inherited_closed()));
    let refines_definition = repeated
        && conjuncts.iter().any(|c| {
            let ConjunctSource::Expr(id) = c.source else {
                return false;
            };
            matches!(state.hir.expr(id), HirExpr::Ref {
            reference: ResolvedRef::Field { label, .. }, ..
        } if label.is_definition())
        });
    let repeated_literals = repeated
        && conjuncts
            .iter()
            .all(|c| is_literal(c, state.hir) || is_spread(c, state.hir));
    if conjuncts.is_empty() {
        state.active_expand.pop();
        if matches!(state.arena.vertex(vid).value, VertexValue::Struct(_))
            && state.arena.vertex(vid).origin_structs.is_empty()
        {
            extra_vals.push(vid);
            return true;
        }
        return false;
    }
    let before_r = recipes.len();
    let before_e = extra_vals.len();
    for c in &conjuncts {
        let mut eff_cm = if opened_after_eval {
            CloseMode::Open
        } else if matches!(
            close_mode,
            CloseMode::PostfixOpened { .. }
                | CloseMode::InheritedChildren { .. }
                | CloseMode::RecursiveClosed { .. }
                | CloseMode::InheritedClosed { .. }
                | CloseMode::DefinitionPart { .. }
        ) || (matches!(close_mode, CloseMode::ShallowClosed) && !c.close_mode.is_closed())
        {
            close_mode
        } else {
            c.close_mode
        };
        if let CloseMode::RecursiveClosed {
            allow_embedding_siblings,
        } = eff_cm
        {
            if repeated_literals {
                eff_cm = CloseMode::DefinitionPart {
                    definition: vid,
                    allow_embedding_siblings,
                    inherited: false,
                };
            } else if refines_definition && is_literal(c, state.hir) {
                eff_cm = CloseMode::InheritedChildren {
                    allow_embedding_siblings,
                };
            }
        }
        match &c.source {
            ConjunctSource::Struct(sid) => {
                let use_span = if span != Span::dummy() && c.span.file != span.file {
                    span
                } else {
                    c.span
                };
                recipes.push((*sid, c.env, eff_cm, use_span, false, false));
            }
            ConjunctSource::Expr(eid) => {
                let before_r2 = recipes.len();
                let root_expr = match state.hir.expr(*eid) {
                    // The reference closes the alias again at its own definition boundary.
                    HirExpr::PostfixOpen { expr, .. }
                        if (named_definition || c.close_mode.is_inherited_closed())
                            && matches!(eff_cm, CloseMode::RecursiveClosed { .. }) =>
                    {
                        *expr
                    }
                    _ => *eid,
                };
                if !try_collect_struct_recipes(TryCollectStructRecipesArgs {
                    expr_id: root_expr,
                    env: c.env,
                    close_mode: eff_cm,
                    recipes,
                    extra_vals,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                }) {
                    recipes.truncate(before_r);
                    extra_vals.truncate(before_e);
                    state.active_expand.pop();
                    return false;
                }
                if matches!(eff_cm, CloseMode::DefinitionPart { .. })
                    && matches!(state.hir.expr(*eid), HirExpr::PostfixOpen { .. })
                {
                    for recipe in &mut recipes[before_r2..] {
                        recipe.2 = eff_cm;
                    }
                }
                if span != Span::dummy() {
                    for r in &mut recipes[before_r2..] {
                        if r.3.file != span.file {
                            r.3 = span;
                        }
                    }
                }
            }
            ConjunctSource::Vertex(inner_vid) => {
                let use_span = if span != Span::dummy() && c.span.file != span.file {
                    span
                } else {
                    c.span
                };
                if !try_unwrap_vertex_recipes(TryUnwrapVertexRecipesArgs {
                    vid: *inner_vid,
                    close_mode: eff_cm,
                    span: use_span,
                    recipes,
                    extra_vals,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                }) {
                    recipes.truncate(before_r);
                    extra_vals.truncate(before_e);
                    state.active_expand.pop();
                    return false;
                }
            }
            ConjunctSource::Value(v) => {
                if matches!(**v, VertexValue::Struct(_)) {
                    let tmp = state.arena.alloc_val((**v).clone(), c.span);
                    extra_vals.push(tmp);
                } else {
                    recipes.truncate(before_r);
                    extra_vals.truncate(before_e);
                    state.active_expand.pop();
                    let _ = span;
                    return false;
                }
            }
        }
    }
    state.active_expand.pop();
    true
}

// ============================================================================
// Struct Recipe Expansion
// ============================================================================

struct PendingEmb {
    expr: HirExprId,
    env: EnvId,
    close_mode: CloseMode,
    owner_cs: Option<usize>,
    sibling_fields: SmallVec<[LabelId; 8]>,
    span: Span,
}

#[derive(Clone, Copy)]
struct PendingComp {
    done: bool,
    comp_id: HirComprehensionId,
    env: EnvId,
    close_mode: CloseMode,
    owner_cs: Option<usize>,
    has_bottom_test: bool,
    root_span: Option<Span>,
}

/// Arguments for [`eval_struct_recipes_with_policies`].
pub(crate) struct EvalStructRecipesWithPoliciesArgs<
    'a0,
    'a1,
    'a2,
    'a3,
    'a4,
    'a5,
    'a6,
    'a7,
    'a8,
    R,
    B,
    C,
    CD,
    DR,
> where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    /// The `target_vid` argument.
    pub(crate) target_vid: VertexId,
    /// The `recipes` argument.
    pub(crate) recipes: &'a0 [Recipe],
    /// The `extra_struct_vals` argument.
    pub(crate) extra_struct_vals: &'a1 [VertexId],
    /// The `span` argument.
    pub(crate) span: Span,
    /// The `state` argument.
    pub(crate) state: &'a2 mut EngineState<'a3, R>,
    /// The `unifier` argument.
    pub(crate) unifier: &'a4 dyn Unifier,
    /// The `bound_checker` argument.
    pub(crate) bound_checker: &'a5 B,
    /// The `closedness` argument.
    pub(crate) closedness: &'a6 C,
    /// The `cycle_detector` argument.
    pub(crate) cycle_detector: &'a7 mut CD,
    /// The `default_resolver` argument.
    pub(crate) default_resolver: &'a8 DR,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn eval_struct_recipes_with_policies<R, B, C, CD, DR>(
    EvalStructRecipesWithPoliciesArgs {
        target_vid,
        recipes,
        extra_struct_vals,
        span,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: EvalStructRecipesWithPoliciesArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    eval_struct_recipes_with_caller_env(EvalStructRecipesWithCallerEnvArgs {
        target_vid,
        recipes,
        extra_struct_vals,
        caller_env: None,
        span,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    });
}

/// Arguments for [`eval_struct_recipes_with_caller_env`].
pub(crate) struct EvalStructRecipesWithCallerEnvArgs<
    'a0,
    'a1,
    'a2,
    'a3,
    'a4,
    'a5,
    'a6,
    'a7,
    'a8,
    R,
    B,
    C,
    CD,
    DR,
> where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    /// The `target_vid` argument.
    pub(crate) target_vid: VertexId,
    /// The `recipes` argument.
    pub(crate) recipes: &'a0 [Recipe],
    /// The `extra_struct_vals` argument.
    pub(crate) extra_struct_vals: &'a1 [VertexId],
    /// The `caller_env` argument.
    pub(crate) caller_env: Option<EnvId>,
    /// The `span` argument.
    pub(crate) span: Span,
    /// The `state` argument.
    pub(crate) state: &'a2 mut EngineState<'a3, R>,
    /// The `unifier` argument.
    pub(crate) unifier: &'a4 dyn Unifier,
    /// The `bound_checker` argument.
    pub(crate) bound_checker: &'a5 B,
    /// The `closedness` argument.
    pub(crate) closedness: &'a6 C,
    /// The `cycle_detector` argument.
    pub(crate) cycle_detector: &'a7 mut CD,
    /// The `default_resolver` argument.
    pub(crate) default_resolver: &'a8 DR,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn eval_struct_recipes_with_caller_env<R, B, C, CD, DR>(
    EvalStructRecipesWithCallerEnvArgs {
        target_vid,
        recipes,
        extra_struct_vals,
        caller_env,
        span,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: EvalStructRecipesWithCallerEnvArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    let envs = vec![caller_env; recipes.len()];
    eval_struct_recipes_with_caller_envs(EvalStructRecipesWithCallerEnvsArgs {
        target_vid,
        recipes,
        extra_struct_vals,
        caller_envs: &envs,
        span,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    });
}

/// A seen embedding: expression, environment and recipe-local index.
type SeenEmb = (HirExprId, Option<EnvId>, Option<usize>);

/// A disjunction split: branches, default flag, index and labels.
type DisjunctionSplit = (
    Vec<(bool, VertexId)>,
    bool,
    Option<usize>,
    SmallVec<[LabelId; 8]>,
);

/// Arguments for [`eval_struct_recipes_with_caller_envs`].
pub(crate) struct EvalStructRecipesWithCallerEnvsArgs<
    'a0,
    'a1,
    'a2,
    'a3,
    'a4,
    'a5,
    'a6,
    'a7,
    'a8,
    'a9,
    R,
    B,
    C,
    CD,
    DR,
> where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    /// The `target_vid` argument.
    pub(crate) target_vid: VertexId,
    /// The `recipes` argument.
    pub(crate) recipes: &'a0 [Recipe],
    /// The `extra_struct_vals` argument.
    pub(crate) extra_struct_vals: &'a1 [VertexId],
    /// The `caller_envs` argument.
    pub(crate) caller_envs: &'a2 [Option<EnvId>],
    /// The `span` argument.
    pub(crate) span: Span,
    /// The `state` argument.
    pub(crate) state: &'a3 mut EngineState<'a4, R>,
    /// The `unifier` argument.
    pub(crate) unifier: &'a5 dyn Unifier,
    /// The `bound_checker` argument.
    pub(crate) bound_checker: &'a6 B,
    /// The `closedness` argument.
    pub(crate) closedness: &'a7 C,
    /// The `cycle_detector` argument.
    pub(crate) cycle_detector: &'a8 mut CD,
    /// The `default_resolver` argument.
    pub(crate) default_resolver: &'a9 DR,
}

#[allow(clippy::too_many_arguments)]
#[expect(
    clippy::expect_used,
    reason = "invariant checked by the surrounding code; the message names it"
)]
pub(crate) fn eval_struct_recipes_with_caller_envs<R, B, C, CD, DR>(
    EvalStructRecipesWithCallerEnvsArgs {
        target_vid,
        recipes,
        extra_struct_vals,
        caller_envs,
        span,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: EvalStructRecipesWithCallerEnvsArgs<
        '_,
        '_,
        '_,
        '_,
        '_,
        '_,
        '_,
        '_,
        '_,
        '_,
        R,
        B,
        C,
        CD,
        DR,
    >,
) where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    let mut emb_idx = 0usize;

    {
        let vm = state.arena.vertex_mut(target_vid);
        vm.state = EvalState::StructExpanding;
        vm.value = VertexValue::struct_val(StructData::default());
        vm.mat_flags = 0;
    }
    if state.arena.vertex(target_vid).conjuncts.is_empty() && !recipes.is_empty() {
        let mut init_conjs = SmallVec::with_capacity(recipes.len() + extra_struct_vals.len());
        for (idx, &(sid, r_env, r_cm, r_span, _, _)) in recipes.iter().enumerate() {
            init_conjs.push(Conjunct {
                env: r_env,
                source: ConjunctSource::Struct(sid),
                close_mode: r_cm,
                span: r_span,
                caller_env: caller_envs.get(idx).copied().flatten(),
            });
        }
        for &ev_id in extra_struct_vals {
            let ev_span = state.arena.vertex(ev_id).span;
            let ev_env = state
                .arena
                .vertex(ev_id)
                .conjuncts
                .first()
                .map_or(recipes[0].1, |c| c.env);
            init_conjs.push(Conjunct {
                env: ev_env,
                source: ConjunctSource::Vertex(ev_id),
                close_mode: CloseMode::Open,
                span: ev_span,
                caller_env: None,
            });
        }
        state.arena.vertex_mut(target_vid).conjuncts = init_conjs;
    }

    let mut origin_ids: SmallVec<[HirStructId; 2]> = SmallVec::new();
    for &(sid, _, _, _, _, _) in recipes {
        if !origin_ids.contains(&sid) {
            origin_ids.push(sid);
        }
    }
    if let VertexValue::Struct(ref mut st_arc) = state.arena.vertex_mut(target_vid).value {
        Arc::make_mut(st_arc).origin_structs.clone_from(&origin_ids);
    }
    state.arena.vertex_mut(target_vid).origin_structs = origin_ids;

    let mut pending_embs: Vec<PendingEmb> = Vec::new();
    let mut pending_comps: Vec<PendingComp> = Vec::new();

    let target_ref_span = state.arena.vertex(target_vid).ref_span;
    let target_is_explicit = state.arena.vertex(target_vid).is_explicit_unify;
    let open_children = if target_is_explicit && unifies_definition_with_literal(recipes) {
        AfterEval::Open
    } else {
        AfterEval::Keep
    };
    for (idx, &(sid, parent_env, cm, r_span, is_emb, force_ref)) in recipes.iter().enumerate() {
        let prev_cs = match &state.arena.vertex(target_vid).value {
            VertexValue::Struct(s) => s.closed_sets.len(),
            _ => 0,
        };
        let caller_ce = caller_envs.get(idx).copied().flatten();
        let cg = caller_ce
            .and_then(|ce| state.arena.env(ce).closed_group.or(Some(ce)))
            .or_else(|| state.arena.env(parent_env).closed_group);
        let embedding_host = caller_ce.and_then(|ce| state.embedding_hosts.get(&ce).copied());
        let st_span = state.hir.hir_struct(sid).span;
        let eff_ref_span = if r_span != Span::dummy()
            && (r_span.file != st_span.file || (force_ref && r_span != st_span))
        {
            Some(r_span)
        } else {
            None
        };
        let chain_span = if recipes.len() > 1 {
            eff_ref_span.unwrap_or(st_span)
        } else {
            st_span
        };
        install_hir_struct(InstallHirStructArgs {
            target_vid,
            sid,
            parent_env,
            cm,
            is_embedding: is_emb,
            inherited_owner_cs: None,
            override_closed_group: cg,
            embedding_host,
            chain_span,
            is_explicit: target_is_explicit && !is_emb,
            is_comp: false,
            child_ref_span: eff_ref_span,
            open_after_eval: if is_emb {
                AfterEval::Keep
            } else {
                open_children
            },
            embs_out: &mut pending_embs,
            comps_out: &mut pending_comps,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        });
        if let Some(ce) = caller_ce
            && let VertexValue::Struct(ref mut st_arc) = state.arena.vertex_mut(target_vid).value
        {
            let st = Arc::make_mut(st_arc);
            for cs in st.closed_sets.iter_mut().skip(prev_cs) {
                cs.conjunct_env = Some(ce);
                if cs.closed_group.is_none() {
                    cs.closed_group = cg;
                }
            }
        }
    }

    for &ev_id in extra_struct_vals {
        let ev_val = state.arena.vertex(ev_id).value.clone();
        if let VertexValue::Struct(extra_st) = ev_val {
            merge_struct_data_into_vertex(MergeStructDataIntoVertexArgs {
                target_vid,
                other: &extra_st,
                mark_chains_explicit: target_is_explicit,
                mark_chains_comp: false,
                allow_sib_fields: None,
                span,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
        }
    }

    let mut embedded_scalars: Vec<VertexValue> = Vec::new();
    let mut disjunction_splits: Vec<DisjunctionSplit> = Vec::new();
    let init_cs_len = match &state.arena.vertex(target_vid).value {
        VertexValue::Struct(s) => s.closed_sets.len(),
        _ => 0,
    };
    let mut cs_parent: Vec<Option<usize>> = vec![None; init_cs_len];

    let mut installed_sids: SmallVec<[InstalledStruct; 8]> = SmallVec::new();
    for &(sid, penv, ..) in recipes {
        installed_sids.push((sid, penv, None));
    }
    let mut seen_embs: SmallVec<[SeenEmb; 8]> = SmallVec::new();
    let mut closed_cycles = SmallVec::<[(usize, usize); 2]>::new();

    // Each successful pass completes at least one pending item. Allow
    // deep acyclic chains while retaining a guard against recursive expansion.
    let max_passes = state.hir.expr_count().max(32);
    for pass in 0..max_passes {
        // 2. Resolve labels and guards together. Either can depend on
        // fields introduced by the other.
        use comprehension_order::Step;

        let mut progress = false;

        // 1. Expand pending embeddings
        while emb_idx < pending_embs.len() {
            let emb = PendingEmb {
                expr: pending_embs[emb_idx].expr,
                env: pending_embs[emb_idx].env,
                close_mode: pending_embs[emb_idx].close_mode,
                owner_cs: pending_embs[emb_idx].owner_cs,
                sibling_fields: pending_embs[emb_idx].sibling_fields.clone(),
                span: pending_embs[emb_idx].span,
            };
            emb_idx += 1;
            // A comprehension reuses the same embedding expression with different bindings.
            let iteration = state
                .arena
                .env(emb.env)
                .parent
                .filter(|&env| state.arena.env(env).kind == ScopeKind::ComprehensionClause);
            let embedding_key = (emb.expr, iteration, emb.owner_cs);
            if seen_embs.contains(&embedding_key) {
                continue;
            }
            // Each closed embedding gets a fresh owner. Revisiting the same
            // expression down this chain closes a cycle, while a sibling
            // embedding must still install its own constraints.
            if let Some(owner) = emb.owner_cs {
                let mut parent = cs_parent[owner];
                while let Some(index) = parent {
                    if seen_embs.contains(&(emb.expr, iteration, Some(index))) {
                        closed_cycles.push((owner, index));
                        break;
                    }
                    parent = cs_parent[index];
                }
                if parent.is_some() {
                    continue;
                }
            }
            seen_embs.push(embedding_key);
            progress = true;

            let emb_is_and = matches!(
                state.hir.expr(emb.expr),
                HirExpr::Binary {
                    op: HirBinaryOp::And,
                    ..
                }
            );
            let mut sub_recipes = Vec::new();
            let mut sub_extra = Vec::new();
            // Keep selected fields bound to the iteration's source instead of
            // reinstalling their recipes into the shared comprehension result.
            let selected_iteration_value = iteration.is_some()
                && matches!(state.hir.expr(emb.expr), HirExpr::Selector { label, .. } if !label.is_definition());
            if !selected_iteration_value
                && try_collect_struct_recipes(TryCollectStructRecipesArgs {
                    expr_id: emb.expr,
                    env: emb.env,
                    close_mode: emb.close_mode,
                    recipes: &mut sub_recipes,
                    extra_vals: &mut sub_extra,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                })
            {
                let allow_sib = match emb.close_mode {
                    CloseMode::RecursiveClosed {
                        allow_embedding_siblings,
                    } => allow_embedding_siblings,
                    _ => current_allow_siblings(emb.env, state),
                };
                for (sid, s_env, s_cm, sr_span, _, force_ref) in sub_recipes {
                    if installed_sids.contains(&(sid, s_env, emb.owner_cs)) {
                        continue;
                    }
                    installed_sids.push((sid, s_env, emb.owner_cs));
                    let prev_cs_len = match &state.arena.vertex(target_vid).value {
                        VertexValue::Struct(s) => s.closed_sets.len(),
                        _ => 0,
                    };
                    let mut added_fields: SmallVec<[LabelId; 8]> = SmallVec::new();
                    let mut added_pats: SmallVec<[VertexId; 2]> = SmallVec::new();
                    let prev_pat_len = match &state.arena.vertex(target_vid).value {
                        VertexValue::Struct(s) => s.patterns.len(),
                        _ => 0,
                    };
                    for &fid in state.hir.field_list(state.hir.hir_struct(sid).fields) {
                        let lbl = state.hir.field(fid).label;
                        if lbl.is_regular() {
                            added_fields.push(lbl);
                        }
                    }
                    let (eff_s_cm, emb_cg) = match (emb.close_mode.is_closed(), s_cm) {
                        (
                            true,
                            CloseMode::PostfixOpened {
                                allow_embedding_siblings,
                            },
                        ) => (
                            CloseMode::InheritedChildren {
                                allow_embedding_siblings,
                            },
                            state.arena.env(emb.env).closed_group.or(Some(emb.env)),
                        ),
                        _ => (s_cm, None),
                    };
                    let st_span = state.hir.hir_struct(sid).span;
                    let eff_ref_span = target_ref_span.or_else(|| {
                        (sr_span != Span::dummy()
                            && (sr_span.file != st_span.file || (force_ref && sr_span != st_span)))
                            .then_some(sr_span)
                    });
                    install_hir_struct(InstallHirStructArgs {
                        target_vid,
                        sid,
                        parent_env: s_env,
                        cm: eff_s_cm,
                        is_embedding: true,
                        inherited_owner_cs: emb.owner_cs,
                        override_closed_group: emb_cg,
                        embedding_host: Some(emb.env),
                        chain_span: eff_ref_span.unwrap_or(st_span),
                        is_explicit: emb_is_and,
                        is_comp: false,
                        child_ref_span: eff_ref_span,
                        open_after_eval: AfterEval::Keep,
                        embs_out: &mut pending_embs,
                        comps_out: &mut pending_comps,
                        state,
                        unifier,
                        bound_checker,
                        closedness,
                        cycle_detector,
                        default_resolver,
                    });
                    if let VertexValue::Struct(ref mut s_arc) =
                        state.arena.vertex_mut(target_vid).value
                    {
                        let s = Arc::make_mut(s_arc);
                        if s.closed_sets.len() > cs_parent.len() {
                            cs_parent.resize(s.closed_sets.len(), emb.owner_cs);
                        }
                        for pat in s.patterns.iter().skip(prev_pat_len) {
                            added_pats.push(pat.pattern);
                        }
                        let mut cur_ocs = emb.owner_cs;
                        while let Some(ocs) = cur_ocs {
                            if let Some(owner) = s.closed_sets.get_mut(ocs) {
                                for &lbl in &added_fields {
                                    if !owner.allowed_fields.contains(&lbl) {
                                        owner.allowed_fields.push(lbl);
                                    }
                                }
                                for &pv in &added_pats {
                                    if !owner.patterns.contains(&pv) {
                                        owner.patterns.push(pv);
                                    }
                                }
                            }
                            cur_ocs = cs_parent.get(ocs).copied().flatten();
                        }
                        if allow_sib {
                            for cs in s.closed_sets.iter_mut().skip(prev_cs_len) {
                                for &lbl in &emb.sibling_fields {
                                    if !cs.allowed_fields.contains(&lbl) {
                                        cs.allowed_fields.push(lbl);
                                    }
                                }
                            }
                        }
                    }
                }
                for sv in sub_extra {
                    let sval = state.arena.vertex(sv).value.clone();
                    if let VertexValue::Struct(sdata) = sval {
                        let added_fields: SmallVec<[LabelId; 8]> = sdata
                            .fields
                            .iter()
                            .filter(|f| f.label.is_regular())
                            .map(|f| f.label)
                            .collect();
                        let added_pats: SmallVec<[VertexId; 2]> =
                            sdata.patterns.iter().map(|p| p.pattern).collect();
                        merge_struct_data_into_vertex(MergeStructDataIntoVertexArgs {
                            target_vid,
                            other: &sdata,
                            mark_chains_explicit: false,
                            mark_chains_comp: false,
                            allow_sib_fields: None,
                            span: emb.span,
                            state,
                            unifier,
                            bound_checker,
                            closedness,
                            cycle_detector,
                            default_resolver,
                        });
                        if let VertexValue::Struct(ref mut s_arc) =
                            state.arena.vertex_mut(target_vid).value
                        {
                            let s = Arc::make_mut(s_arc);
                            if s.closed_sets.len() > cs_parent.len() {
                                cs_parent.resize(s.closed_sets.len(), emb.owner_cs);
                            }
                            let mut cur_ocs = emb.owner_cs;
                            while let Some(ocs) = cur_ocs {
                                if let Some(owner) = s.closed_sets.get_mut(ocs) {
                                    for &lbl in &added_fields {
                                        if !owner.allowed_fields.contains(&lbl) {
                                            owner.allowed_fields.push(lbl);
                                        }
                                    }
                                    for &pv in &added_pats {
                                        if !owner.patterns.contains(&pv) {
                                            owner.patterns.push(pv);
                                        }
                                    }
                                }
                                cur_ocs = cs_parent.get(ocs).copied().flatten();
                            }
                        }
                    }
                }
                continue;
            }

            // An embedded union of structs will be checked after unifying
            // each arm with the enclosing fields. Descending into every arm
            // now may re-enter the same unconstrained recursive definition.
            if matches!(&state.arena.vertex(target_vid).value, VertexValue::Struct(st) if !st.fields.is_empty())
                && let Some((branches, has_defaults)) = literal_struct_arms(LiteralStructArmsArgs {
                    expr: emb.expr,
                    env: emb.env,
                    close_mode: emb.close_mode,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                })
            {
                // A cyclic input to a required discriminator is still a
                // cycle. Unifying the placeholder with each possible tag
                // would re-enter the same unconstrained alternatives.
                if let VertexValue::Struct(st) = &state.arena.vertex(target_vid).value {
                    let fields = Arc::clone(st);
                    for f in &fields.fields {
                        let required = |&(_, branch): &(bool, VertexId)| {
                            let VertexValue::Struct(arm) = &state.arena.vertex(branch).value else {
                                return false;
                            };
                            arm.get_field(f.label)
                                .is_some_and(|slot| slot.constraint == FieldConstraint::Required)
                        };
                        if f.constraint == FieldConstraint::Optional
                            || !branches.iter().all(required)
                        {
                            continue;
                        }
                        eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
                            id: f.value,
                            state,
                            unifier,
                            bound_checker,
                            closedness,
                            cycle_detector,
                            default_resolver,
                        });
                        if let VertexValue::Bottom(b) = &state.arena.vertex(f.value).value
                            && b.kind == BottomKind::Cycle
                        {
                            let cycle = b.clone();
                            let vm = state.arena.vertex_mut(target_vid);
                            vm.value = VertexValue::Bottom(cycle);
                            vm.state = EvalState::Evaluated;
                            return;
                        }
                    }
                }
                disjunction_splits.push((branches, has_defaults, emb.owner_cs, emb.sibling_fields));
                continue;
            }

            let emb_vid = eval_expr_with_policies(EvalExprWithPoliciesArgs {
                expr_id: emb.expr,
                env: emb.env,
                close_mode: emb.close_mode,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            let emb_val = state.arena.vertex(emb_vid).value.clone();
            match emb_val {
                VertexValue::Struct(sdata) => {
                    let allow_sib = current_allow_siblings(emb.env, state);
                    let added_fields: SmallVec<[LabelId; 8]> = sdata
                        .fields
                        .iter()
                        .filter(|f| f.label.is_regular())
                        .map(|f| f.label)
                        .collect();
                    let added_pats: SmallVec<[VertexId; 2]> =
                        sdata.patterns.iter().map(|p| p.pattern).collect();
                    merge_struct_data_into_vertex(MergeStructDataIntoVertexArgs {
                        target_vid,
                        other: &sdata,
                        mark_chains_explicit: false,
                        mark_chains_comp: false,
                        allow_sib_fields: allow_sib.then_some(emb.sibling_fields.as_slice()),
                        span: emb.span,
                        state,
                        unifier,
                        bound_checker,
                        closedness,
                        cycle_detector,
                        default_resolver,
                    });
                    if let VertexValue::Struct(ref mut s_arc) =
                        state.arena.vertex_mut(target_vid).value
                    {
                        let s = Arc::make_mut(s_arc);
                        if s.closed_sets.len() > cs_parent.len() {
                            cs_parent.resize(s.closed_sets.len(), emb.owner_cs);
                        }
                        let mut cur_ocs = emb.owner_cs;
                        while let Some(ocs) = cur_ocs {
                            if let Some(owner) = s.closed_sets.get_mut(ocs) {
                                for &lbl in &added_fields {
                                    if !owner.allowed_fields.contains(&lbl) {
                                        owner.allowed_fields.push(lbl);
                                    }
                                }
                                for &pv in &added_pats {
                                    if !owner.patterns.contains(&pv) {
                                        owner.patterns.push(pv);
                                    }
                                }
                            }
                            cur_ocs = cs_parent.get(ocs).copied().flatten();
                        }
                    }
                }
                VertexValue::Disjunction(disj) => {
                    let branch_ids: Vec<(bool, VertexId)> = disj
                        .variants
                        .iter()
                        .map(|b| (b.is_default, b.vertex))
                        .collect();
                    disjunction_splits.push((
                        branch_ids,
                        disj.has_marked_default,
                        emb.owner_cs,
                        emb.sibling_fields,
                    ));
                }
                VertexValue::Bottom(b) => {
                    if b.is_hard_error() {
                        let vm = state.arena.vertex_mut(target_vid);
                        vm.value = VertexValue::Bottom(b);
                        vm.state = EvalState::Evaluated;
                        vm.mat_flags = 0;
                        return;
                    }
                    // An incomplete embedded value makes the struct incomplete; dropping
                    // it would leave a plain struct that a later string or list use rejects.
                    if b.kind.is_incomplete() {
                        embedded_scalars.push(VertexValue::Bottom(b));
                    }
                }
                other => {
                    embedded_scalars.push(other);
                }
            }
        }

        let mut deferred_cycle = None;
        let mut incomplete = false;
        let order = comprehension_order::pending(PendingArgs {
            comps: &pending_comps,
            target: target_vid,
            hir: state.hir,
            arena: &state.arena,
        });
        let mut ran_ordinary = false;
        let mut expanded_by = None;
        for (step, reads_field) in order {
            // Work emitted by this pass may affect later readers. Independent
            // yields can still be installed together, even for a large loop.
            if let Some(producer) = expanded_by
                && reads_field
                && !matches!(step, Step::Comp(i) if pending_comps[i].comp_id == producer)
            {
                continue;
            }
            let idx = match step {
                Step::Comp(i) => i,
                Step::Key(i) => {
                    let VertexValue::Struct(st) = &state.arena.vertex(target_vid).value else {
                        break;
                    };
                    let field = st.dynamic_fields[i].clone();
                    let key = eval_expr_with_policies(EvalExprWithPoliciesArgs {
                        expr_id: field.key_expr,
                        env: field.env,
                        close_mode: CloseMode::Open,
                        state,
                        unifier,
                        bound_checker,
                        closedness,
                        cycle_detector,
                        default_resolver,
                    });
                    match unwrap_default_val(&state.arena.vertex(key).value, &state.arena) {
                        VertexValue::String {
                            concrete: Some(key),
                            ..
                        } => {
                            install_resolved_dynamic_field(InstallResolvedDynamicFieldArgs {
                                target_vid,
                                index: i,
                                key: key.clone(),
                                field,
                                cs_parent: &cs_parent,
                                state,
                            });
                            progress = true;
                        }
                        // A still-missing label on this struct can appear
                        // cyclic until the next key has been installed.
                        VertexValue::Bottom(b) if b.kind == BottomKind::Cycle => {
                            deferred_cycle.get_or_insert_with(|| b.clone());
                        }
                        VertexValue::Bottom(b) if b.is_hard_error() => {
                            state.arena.vertex_mut(target_vid).value =
                                VertexValue::Bottom(b.clone());
                            state.arena.vertex_mut(target_vid).state = EvalState::Evaluated;
                            return;
                        }
                        _ => incomplete = true,
                    }
                    continue;
                }
            };
            let pc = pending_comps[idx];
            if pc.has_bottom_test && ran_ordinary {
                break;
            }
            let yields = match expand_comprehension_raw(ExpandComprehensionRawArgs {
                comp_id: pc.comp_id,
                env: pc.env,
                close_mode: pc.close_mode,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            }) {
                Ok(yields) => yields,
                // Siblings can still contribute fields. Revisit incomplete
                // guards only after progress, never replay a completed yield.
                Err(b) if !b.is_hard_error() => {
                    incomplete = true;
                    continue;
                }
                Err(b) => {
                    let nested_cycle = pc.has_bottom_test
                        && b.kind == BottomKind::Cycle
                        && state.eval_depth > 1
                        && matches!(&state.arena.vertex(target_vid).value,
                            VertexValue::Struct(s) if !s.fields.is_empty());
                    if nested_cycle
                        || struct_has_evaluated_field_hard_bottom(target_vid, &state.arena)
                    {
                        pending_comps[idx].done = true;
                        continue;
                    }
                    state.arena.vertex_mut(target_vid).value = VertexValue::Bottom(b);
                    state.arena.vertex_mut(target_vid).state = EvalState::Evaluated;
                    return;
                }
            };
            if pc.has_bottom_test && yields.is_empty() {
                continue;
            }
            pending_comps[idx].done = true;
            ran_ordinary |= !pc.has_bottom_test;
            progress = true;
            let root_span = pc
                .root_span
                .unwrap_or_else(|| state.hir.comprehension(pc.comp_id).span);
            let VertexValue::Struct(st) = &state.arena.vertex(target_vid).value else {
                break;
            };
            let dyn_mark = st.dynamic_fields.len();
            let comp_mark = pending_comps.len();
            absorb_comprehension_yields(AbsorbComprehensionYieldsArgs {
                target_vid,
                yields,
                owner_cs: pc.owner_cs,
                cs_parent: &mut cs_parent,
                pending_embs: &mut pending_embs,
                pending_comps: &mut pending_comps,
                embedded_scalars: &mut embedded_scalars,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            let VertexValue::Struct(st) = &mut state.arena.vertex_mut(target_vid).value else {
                break;
            };
            if st.dynamic_fields.len() > dyn_mark {
                for field in &mut Arc::make_mut(st).dynamic_fields[dyn_mark..] {
                    field.comp_root_span = Some(root_span);
                }
            }
            for nested in &mut pending_comps[comp_mark..] {
                nested.root_span = Some(root_span);
            }
            if pending_embs.len() > emb_idx
                || pending_comps.len() > comp_mark
                || st.dynamic_fields.len() > dyn_mark
            {
                expanded_by.get_or_insert(pc.comp_id);
            }
        }

        if !progress || pass + 1 == max_passes {
            if let Some(b) = deferred_cycle {
                state.arena.vertex_mut(target_vid).value = VertexValue::Bottom(b);
                state.arena.vertex_mut(target_vid).state = EvalState::Evaluated;
                return;
            }
            // Missing inputs are different from a false guard. Keep known
            // fields selectable, but do not export a silently partial object.
            if (incomplete || progress)
                && let VertexValue::Struct(st) = &mut state.arena.vertex_mut(target_vid).value
            {
                Arc::make_mut(st).has_pending_fields = true;
            }
            break;
        }
    }

    // Embedding propagates admitted fields up to all enclosing sets.
    // In a cycle the innermost set also admits its ancestor's fields.
    if !closed_cycles.is_empty()
        && let VertexValue::Struct(st) = &mut state.arena.vertex_mut(target_vid).value
    {
        let sets = &mut Arc::make_mut(st).closed_sets;
        for (mut owner, ancestor) in closed_cycles {
            while owner != ancestor {
                let (parents, children) = sets.split_at_mut(owner);
                children[0]
                    .allowed_fields
                    .clone_from(&parents[ancestor].allowed_fields);
                children[0].patterns.clone_from(&parents[ancestor].patterns);
                owner = cs_parent[owner].expect("cycle reaches ancestor");
            }
        }
    }

    // Eagerly resolve unstarted optional fields carrying literal `_|_` conjuncts so O(1)
    // disjointness checks (`type?: _|_` vs `type: "group"`) observe the permanent hard bottom.
    if let VertexValue::Struct(st_arc) = &state.arena.vertex(target_vid).value {
        let mut opt_bottoms: SmallVec<[(VertexId, BottomPayload); 2]> = SmallVec::new();
        for f in &st_arc.fields {
            if f.constraint != FieldConstraint::Optional {
                continue;
            }
            let fv = state.arena.vertex(f.value);
            if fv.state != EvalState::Unstarted {
                continue;
            }
            for c in &fv.conjuncts {
                match &c.source {
                    ConjunctSource::Expr(eid) => {
                        if let HirExpr::Bottom(bspan) = state.hir.expr(*eid) {
                            opt_bottoms.push((
                                f.value,
                                BottomPayload::new(
                                    BottomKind::UserError,
                                    "explicit error (_|_ literal) in source",
                                    *bspan,
                                ),
                            ));
                            break;
                        }
                    }
                    ConjunctSource::Value(v) => {
                        if let VertexValue::Bottom(b) = &**v
                            && b.is_hard_error()
                            && b.kind != BottomKind::Cycle
                        {
                            opt_bottoms.push((f.value, b.clone()));
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
        for (fvid, bot) in opt_bottoms {
            let fvm = state.arena.vertex_mut(fvid);
            fvm.value = VertexValue::Bottom(bot);
            fvm.state = EvalState::Evaluated;
        }
    }

    // Disjunction splits from embedded disjunctions
    if !disjunction_splits.is_empty() {
        let mut base_st = match &state.arena.vertex(target_vid).value {
            VertexValue::Struct(s) => (**s).clone(),
            _ => StructData::default(),
        };
        let mut saved_open_flags: SmallVec<[(usize, bool); 4]> = SmallVec::new();
        for &(_, _, ocs_opt, _) in &disjunction_splits {
            let mut cur_ocs = ocs_opt;
            while let Some(ocs) = cur_ocs {
                if let Some(cs) = base_st.closed_sets.get_mut(ocs)
                    && !saved_open_flags.iter().any(|&(idx, _)| idx == ocs)
                {
                    saved_open_flags.push((ocs, cs.is_open));
                    cs.is_open = true;
                }
                cur_ocs = cs_parent.get(ocs).copied().flatten();
            }
        }
        let any_marked_default = disjunction_splits.iter().any(|s| s.1);
        let mut current_branches: Vec<Branch> =
            vec![(base_st, any_marked_default, SmallVec::new())];
        let mut failed_u_vids: SmallVec<[VertexId; 4]> = SmallVec::new();

        for (split_idx, (split, split_has_marked, split_owner_cs, split_siblings)) in
            disjunction_splits.iter().enumerate()
        {
            let mut next_branches: Vec<Branch> = Vec::new();
            let mut split_failed: SmallVec<[VertexId; 4]> = SmallVec::new();
            for (cur_base, cur_def, cur_chosen) in &current_branches {
                for &(b_def, b_vid) in split {
                    let mut branch_base = cur_base.clone();
                    let mut eff_b_vid = b_vid;
                    if let VertexValue::Struct(b_st_arc) = state.arena.vertex(b_vid).value.clone() {
                        let added_fields: SmallVec<[LabelId; 8]> = b_st_arc
                            .fields
                            .iter()
                            .filter(|f| f.label.is_regular())
                            .map(|f| f.label)
                            .collect();
                        let added_pats: SmallVec<[VertexId; 2]> =
                            b_st_arc.patterns.iter().map(|p| p.pattern).collect();
                        let mut cur_ocs = *split_owner_cs;
                        while let Some(ocs) = cur_ocs {
                            if let Some(owner) = branch_base.closed_sets.get_mut(ocs) {
                                for &lbl in &added_fields {
                                    if !owner.allowed_fields.contains(&lbl) {
                                        owner.allowed_fields.push(lbl);
                                    }
                                }
                                for &pv in &added_pats {
                                    if !owner.patterns.contains(&pv) {
                                        owner.patterns.push(pv);
                                    }
                                }
                                // Re-enable closedness on `ocs` once all later splits sharing `ocs` have also run.
                                let used_later = disjunction_splits[split_idx + 1..].iter().any(
                                    |&(_, _, o2, _)| {
                                        let mut c2 = o2;
                                        while let Some(x) = c2 {
                                            if x == ocs {
                                                return true;
                                            }
                                            c2 = cs_parent.get(x).copied().flatten();
                                        }
                                        false
                                    },
                                );
                                if !used_later
                                    && let Some(&(_, orig_open)) =
                                        saved_open_flags.iter().find(|&&(idx, _)| idx == ocs)
                                {
                                    owner.is_open = orig_open;
                                }
                            }
                            cur_ocs = cs_parent.get(ocs).copied().flatten();
                        }
                        let need_b_change = b_st_arc.closed_sets.iter().any(|cs| {
                            cs.from_enclosing_def
                                && split_siblings
                                    .iter()
                                    .any(|lbl| !cs.allowed_fields.contains(lbl))
                        });
                        if need_b_change {
                            let mut b_st = (*b_st_arc).clone();
                            for cs in &mut b_st.closed_sets {
                                if cs.from_enclosing_def {
                                    for &lbl in split_siblings {
                                        if !cs.allowed_fields.contains(&lbl) {
                                            cs.allowed_fields.push(lbl);
                                        }
                                    }
                                }
                            }
                            let b_span = state.arena.vertex(b_vid).span;
                            let b_conjs = state.arena.vertex(b_vid).conjuncts.clone();
                            let b_origins = state.arena.vertex(b_vid).origin_structs.clone();
                            eff_b_vid =
                                state.arena.alloc_val(VertexValue::struct_val(b_st), b_span);
                            state.arena.vertex_mut(eff_b_vid).conjuncts = b_conjs;
                            state.arena.vertex_mut(eff_b_vid).origin_structs = b_origins;
                        }
                    }
                    let copy_vid = state
                        .arena
                        .alloc_val(VertexValue::struct_val(branch_base), span);
                    let u_vid = unify_vertices_with_policies(UnifyVerticesWithPoliciesArgs {
                        lhs: copy_vid,
                        rhs: eff_b_vid,
                        span,
                        state,
                        unifier,
                        bound_checker,
                        closedness,
                        cycle_detector,
                        default_resolver,
                    });
                    materialize_regular_for_disjunction(MaterializeRegularForDisjunctionArgs {
                        id: u_vid,
                        depth: 0,
                        state,
                        unifier,
                        bound_checker,
                        closedness,
                        cycle_detector,
                        default_resolver,
                    });
                    let u_val = state.arena.vertex(u_vid).value.clone();
                    if crate::lattice::has_hard_bottom_recursive(&u_val, &state.arena) {
                        split_failed.push(u_vid);
                    } else if let VertexValue::Struct(ust) = u_val {
                        let mut chosen = cur_chosen.clone();
                        chosen.push(eff_b_vid);
                        let next_def = *cur_def && (!*split_has_marked || b_def);
                        next_branches.push((VertexValue::into_struct_owned(ust), next_def, chosen));
                    }
                }
            }
            if next_branches.is_empty() {
                failed_u_vids = split_failed;
                let mut best_bot: Option<(usize, BottomPayload)> = None;
                for &fvid in &failed_u_vids {
                    let fval = &state.arena.vertex(fvid).value;
                    if let Some((depth, err)) = crate::lattice::extract_deepest_hard_bottom(
                        fval,
                        &state.arena,
                        Some(state.hir.interner()),
                    ) && best_bot.as_ref().is_none_or(|(bd, _)| depth > *bd)
                    {
                        best_bot = Some((depth, err));
                    }
                }
                let vm = state.arena.vertex_mut(target_vid);
                vm.value = VertexValue::Bottom(best_bot.map_or_else(
                    || {
                        BottomPayload::new(
                            BottomKind::Conflict,
                            "empty disjunction (all branches failed)",
                            span,
                        )
                    },
                    |(_, b)| b,
                ));
                vm.state = EvalState::Evaluated;
                vm.mat_flags = 0;
                return;
            }
            let _ = &failed_u_vids;
            current_branches = next_branches;
        }

        let orig_conjs = state.arena.vertex(target_vid).conjuncts.clone();
        let orig_origins = state.arena.vertex(target_vid).origin_structs.clone();
        let branch_vertices: Vec<(bool, VertexId)> = current_branches
            .into_iter()
            .map(|(mut st, is_def, chosen)| {
                let mut origins = st.origin_structs.clone();
                for &os in &orig_origins {
                    if !origins.contains(&os) {
                        origins.push(os);
                    }
                }
                for &b_vid in &chosen {
                    for &os in &state.arena.vertex(b_vid).origin_structs {
                        if !origins.contains(&os) {
                            origins.push(os);
                        }
                    }
                }
                st.origin_structs.clone_from(&origins);
                let vid = state.arena.alloc_val(VertexValue::struct_val(st), span);
                let mut conjs = orig_conjs.clone();
                for b_vid in chosen {
                    let b_conjs = state.arena.vertex(b_vid).conjuncts.clone();
                    if b_conjs.is_empty() {
                        let env_guess = conjs.first().map_or_else(|| EnvId::from_raw(0), |c| c.env);
                        conjs.push(Conjunct {
                            env: env_guess,
                            source: ConjunctSource::Vertex(b_vid),
                            close_mode: CloseMode::Open,
                            span: state.arena.vertex(b_vid).span,
                            caller_env: None,
                        });
                    } else {
                        conjs.extend(b_conjs);
                    }
                }
                state.arena.vertex_mut(vid).conjuncts = conjs;
                state.arena.vertex_mut(vid).origin_structs = origins;
                (is_def, vid)
            })
            .collect();
        let norm = default_resolver.normalize_disjunction_with_interner(
            DefaultResolverNormalizeDisjunctionWithInternerArgs {
                branches: branch_vertices,
                is_marked_disjunction: any_marked_default,
                arena: &mut state.arena,
                interner: state.hir.interner(),
                span,
            },
        );
        let synced = match &norm {
            VertexValue::Struct(st) => Some(st.origin_structs.clone()),
            _ => None,
        };
        let vm = state.arena.vertex_mut(target_vid);
        if let Some(origins) = synced {
            vm.origin_structs = origins;
        }
        vm.value = norm;
        vm.state = EvalState::Evaluated;
        vm.mat_flags = 0;
        return;
    }

    // Apply pattern constraints & scalar embedding & closedness
    let needs_reentrant_target = match &state.arena.vertex(target_vid).value {
        VertexValue::Struct(s) => {
            !s.patterns.is_empty()
                || !embedded_scalars.is_empty()
                || s.closed_sets.iter().any(|cs| !cs.patterns.is_empty())
        }
        _ => false,
    };
    let taken_val = if needs_reentrant_target {
        state.arena.vertex(target_vid).value.clone()
    } else {
        std::mem::replace(
            &mut state.arena.vertex_mut(target_vid).value,
            VertexValue::Top,
        )
    };
    if let VertexValue::Struct(st_arc) = taken_val {
        let mut st = VertexValue::into_struct_owned(st_arc);
        let patterns = st.patterns.clone();
        if !patterns.is_empty() {
            apply_patterns_with_policies(ApplyPatternsWithPoliciesArgs {
                patterns: &patterns,
                fields: &mut st.fields,
                span,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
        }
        if !embedded_scalars.is_empty() {
            let mut scalar_acc = if let Some(existing) = st.embedded_scalar.take() {
                *existing
            } else {
                embedded_scalars.remove(0)
            };
            for sc in embedded_scalars {
                scalar_acc = call_unifier(CallUnifierArgs {
                    lhs: &scalar_acc,
                    rhs: &sc,
                    lhs_vid: None,
                    rhs_vid: None,
                    span,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                });
            }
            if scalar_acc.is_bottom() {
                let vm = state.arena.vertex_mut(target_vid);
                vm.value = scalar_acc;
                vm.state = EvalState::Evaluated;
                vm.mat_flags = 0;
                return;
            }
            // The top value imposes no restriction on regular fields.
            if !matches!(scalar_acc, VertexValue::Top)
                || !st.fields.iter().any(|f| f.label.is_regular())
            {
                st.embedded_scalar = Some(Box::new(scalar_acc));
            }
        }
        if st.embedded_scalar.is_some() && st.fields.iter().any(|f| f.label.is_regular()) {
            let vm = state.arena.vertex_mut(target_vid);
            vm.value = VertexValue::bottom(
                BottomKind::Conflict,
                "cannot embed scalar/non-struct value alongside regular fields",
                span,
            );
            vm.state = EvalState::Evaluated;
            vm.mat_flags = 0;
            return;
        }
        if !target_is_explicit
            && target_ref_span.is_none()
            && extra_struct_vals.is_empty()
            && st.closed_sets.len() > 1
            && st.closed_sets.iter().any(|cs| !cs.patterns.is_empty())
        {
            let mut merged: SmallVec<[ClosedSet; 1]> = SmallVec::new();
            for cs in st.closed_sets.drain(..) {
                if !cs.from_enclosing_def
                    && !cs.is_open
                    && let Some(first) = merged
                        .iter_mut()
                        .find(|m| !m.from_enclosing_def && !m.is_open)
                {
                    for &lbl in &cs.allowed_fields {
                        if !first.allowed_fields.contains(&lbl) {
                            first.allowed_fields.push(lbl);
                        }
                    }
                    for &pv in &cs.patterns {
                        if !first.patterns.contains(&pv) {
                            first.patterns.push(pv);
                        }
                    }
                } else {
                    merged.push(cs);
                }
            }
            st.closed_sets = merged;
        }
        check_struct_closedness_with_policies(CheckStructClosednessWithPoliciesArgs {
            st: &mut st,
            span,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        });
        // Collect resolved dynamic-field chains grouped by declaration span in st.fields order.
        let mut has_for_dyn = false;
        if !st.dynamic_fields.is_empty() {
            type DynGroupEntry = (Span, bool, Vec<(usize, LabelId)>);
            let mut dyn_groups: Vec<DynGroupEntry> = Vec::new();
            for df in &st.dynamic_fields {
                let Some(key_str) = df.resolved_key.as_deref() else {
                    continue;
                };
                let is_for = df.comp_root_span.is_some();
                if is_for {
                    has_for_dyn = true;
                }
                let gspan = df.comp_root_span.unwrap_or(df.span);
                if let Some((fidx, lbl)) = st.fields.iter().enumerate().find_map(|(i, f)| {
                    (f.label.is_regular() && state.hir.label(f.label) == key_str)
                        .then_some((i, f.label))
                }) {
                    if let Some(g) = dyn_groups.iter_mut().find(|(s, f, _)| {
                        s.file == gspan.file && s.start == gspan.start && *f == is_for
                    }) {
                        if !g.2.iter().any(|&(_, l)| l == lbl) {
                            g.2.push((fidx, lbl));
                        }
                    } else {
                        dyn_groups.push((gspan, is_for, vec![(fidx, lbl)]));
                    }
                }
            }
            for (dspan, is_for, mut items) in dyn_groups {
                items.sort_by_key(|&(idx, _)| idx);
                let labels: SmallVec<[LabelId; 8]> = items.into_iter().map(|(_, l)| l).collect();
                if !labels.is_empty() {
                    st.field_chains.push(crate::graph::FieldChain {
                        file: dspan.file,
                        pos: dspan.start,
                        is_explicit: false,
                        is_comp: false,
                        is_for,
                        labels,
                    });
                }
            }
        }
        let _ = has_for_dyn;
        for &os in &state.arena.vertex(target_vid).origin_structs {
            if !st.origin_structs.contains(&os) {
                st.origin_structs.push(os);
            }
        }
        let synced_origins = st.origin_structs.clone();
        state.arena.vertex_mut(target_vid).origin_structs = synced_origins;
        if let Some(sc) = st.embedded_scalar.as_deref()
            && st.fields.is_empty()
            && st.patterns.is_empty()
            && st.dynamic_fields.is_empty()
        {
            // The struct is only its scalar. Closedness it inherited from a definition
            // restricts fields, and there are none, so it must not keep the scalar boxed.
            state.arena.vertex_mut(target_vid).value = sc.clone();
        } else {
            state.arena.vertex_mut(target_vid).value = VertexValue::struct_val(st);
        }
    }

    state.arena.vertex_mut(target_vid).state = EvalState::Evaluated;
}

struct InstallHirStructArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    target_vid: VertexId,
    sid: HirStructId,
    parent_env: EnvId,
    cm: CloseMode,
    is_embedding: bool,
    inherited_owner_cs: Option<usize>,
    override_closed_group: Option<EnvId>,
    embedding_host: Option<EnvId>,
    chain_span: Span,
    is_explicit: bool,
    is_comp: bool,
    child_ref_span: Option<Span>,
    /// The fields of this struct drop their closedness once evaluated; set when
    /// `#Def & {…}` unifies a definition with a struct literal. See [`unifies_definition_with_literal`].
    open_after_eval: AfterEval,
    embs_out: &'a0 mut Vec<PendingEmb>,
    comps_out: &'a1 mut Vec<PendingComp>,
    state: &'a2 mut EngineState<'a3, R>,
    unifier: &'a4 dyn Unifier,
    bound_checker: &'a5 B,
    closedness: &'a6 C,
    cycle_detector: &'a7 mut CD,
    default_resolver: &'a8 DR,
}

/// Whether a struct drops the closedness of its fields once evaluated.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AfterEval {
    /// The fields keep the closedness their conjuncts give them.
    Keep,
    /// The fields drop it; see [`unifies_definition_with_literal`].
    Open,
}

/// Whether `recipes` unify a closed definition with a struct literal, as `#Def & {…}` does.
///
/// CUE checks the literal against the definition while it evaluates the result, then
/// stops enforcing the definition on the nested structs: `(#A & {}).t & #G` and
/// `(#A & {}).t & {extra: 1}` both evaluate, while `#A.t & #G` does not. cuenv's schema
/// relies on it: a service built as `gen.#PlatformService & {…}` has task groups that
/// unify with `#TaskGroup`.
fn unifies_definition_with_literal(recipes: &[Recipe]) -> bool {
    recipes
        .iter()
        .any(|&(_, _, cm, _, is_emb, _)| matches!(cm, CloseMode::RecursiveClosed { .. }) && !is_emb)
        && recipes
            .iter()
            .any(|&(_, _, cm, _, is_emb, _)| matches!(cm, CloseMode::Open) && !is_emb)
}

#[allow(clippy::too_many_arguments)]
fn install_hir_struct<R, B, C, CD, DR>(
    InstallHirStructArgs {
        target_vid,
        sid,
        parent_env,
        cm,
        is_embedding,
        inherited_owner_cs,
        override_closed_group,
        embedding_host,
        chain_span,
        is_explicit,
        is_comp,
        child_ref_span,
        open_after_eval,
        embs_out,
        comps_out,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: InstallHirStructArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    let st_hir = state.hir.hir_struct(sid).clone();
    let eff_cg = override_closed_group.or_else(|| state.arena.env(parent_env).closed_group);
    let struct_env = if state.arena.env(parent_env).hir_struct == Some(sid)
        && state.arena.env(parent_env).vertex == Some(target_vid)
    {
        if state.arena.env(parent_env).lets.is_empty() && !st_hir.lets.is_empty() {
            let mut new_lets = SmallVec::new();
            for &lid in state.hir.let_list(st_hir.lets) {
                let hl = *state.hir.hir_let(lid);
                new_lets.push((
                    hl.binding.slot,
                    SlotSource::LetExpr {
                        expr: hl.value,
                        cached: None,
                        evaluating: false,
                    },
                ));
            }
            state.arena.env_mut(parent_env).lets = new_lets;
        }
        if state.arena.env(parent_env).aliases.is_empty() && !st_hir.aliases.is_empty() {
            let mut new_aliases = SmallVec::new();
            for &aid in state.hir.alias_list(st_hir.aliases) {
                let ha = *state.hir.alias(aid);
                let src = match ha.target {
                    rscue_hir::HirAliasTarget::FieldValue { label } => SlotSource::FieldValue {
                        struct_vertex: target_vid,
                        label,
                    },
                    rscue_hir::HirAliasTarget::FieldLabel { label } => {
                        SlotSource::FieldLabel(state.hir.label(label).to_string())
                    }
                    rscue_hir::HirAliasTarget::DynamicValue { .. }
                    | rscue_hir::HirAliasTarget::DynamicLabel { .. } => {
                        SlotSource::FieldLabel(String::new())
                    }
                };
                new_aliases.push((ha.binding.slot, src));
            }
            state.arena.env_mut(parent_env).aliases = new_aliases;
        }
        parent_env
    } else {
        let mut frame = EnvFrame {
            kind: ScopeKind::Struct,
            parent: Some(parent_env),
            vertex: Some(target_vid),
            pkg_id: state.arena.env(parent_env).pkg_id,
            eval_pkg: state.arena.env(parent_env).eval_pkg,
            hir_struct: Some(sid),
            lets: SmallVec::new(),
            aliases: SmallVec::new(),
            close_mode: cm,
            closed_group: eff_cg,
        };
        for &lid in state.hir.let_list(st_hir.lets) {
            let hl = *state.hir.hir_let(lid);
            frame.lets.push((
                hl.binding.slot,
                SlotSource::LetExpr {
                    expr: hl.value,
                    cached: None,
                    evaluating: false,
                },
            ));
        }
        for &aid in state.hir.alias_list(st_hir.aliases) {
            let ha = *state.hir.alias(aid);
            let src = match ha.target {
                rscue_hir::HirAliasTarget::FieldValue { label } => SlotSource::FieldValue {
                    struct_vertex: target_vid,
                    label,
                },
                rscue_hir::HirAliasTarget::FieldLabel { label } => {
                    SlotSource::FieldLabel(state.hir.label(label).to_string())
                }
                rscue_hir::HirAliasTarget::DynamicValue { .. }
                | rscue_hir::HirAliasTarget::DynamicLabel { .. } => {
                    SlotSource::FieldLabel(String::new())
                }
            };
            frame.aliases.push((ha.binding.slot, src));
        }
        let new_env = state.arena.alloc_env(frame);
        let has_postfix_open_emb = !st_hir.embeddings.is_empty()
            && state
                .hir
                .expr_list(st_hir.embeddings)
                .iter()
                .any(|&e| matches!(state.hir.expr(e), HirExpr::PostfixOpen { .. }));
        if eff_cg.is_none() && (st_hir.closed_hash || cm.is_closed()) && has_postfix_open_emb {
            state.arena.env_mut(new_env).closed_group = Some(new_env);
        }
        if let Some(host) = embedding_host {
            state.embedding_hosts.insert(new_env, host);
        }
        new_env
    };

    let target_open_after_eval = state.arena.vertex(target_vid).open_after_eval;
    let mut st_data = match std::mem::replace(
        &mut state.arena.vertex_mut(target_vid).value,
        VertexValue::Top,
    ) {
        VertexValue::Struct(s) => VertexValue::into_struct_owned(s),
        _ => StructData::default(),
    };
    if st_hir.has_ellipsis {
        st_data.has_ellipsis = true;
    }
    if st_hir.closed_hash || cm.is_closed() {
        st_data.is_closed = true;
    }

    for &attr_id in state.hir.attr_list(st_hir.attrs) {
        let ha = state.hir.attr(attr_id);
        st_data.push_attr(ha.to_core_attr(state.hir));
    }

    let child_cm = if st_hir.closed_hash {
        let allow_sib = current_allow_siblings(struct_env, state);
        CloseMode::RecursiveClosed {
            allow_embedding_siblings: allow_sib,
        }
    } else {
        cm.child_mode()
    };

    let mut local_regular_labels: SmallVec<[LabelId; 8]> = SmallVec::new();
    let mut last_reg_pos: Option<u32> = None;
    let field_count = state.hir.field_list(st_hir.fields).len();
    for f_idx in 0..field_count {
        let fid = state.hir.field_list(st_hir.fields)[f_idx];
        let (hf_label, hf_span, hf_conjuncts, hf_attrs) = {
            let hf = state.hir.field(fid);
            (hf.label, hf.span, hf.conjuncts, hf.attrs)
        };
        if hf_label.is_regular() {
            local_regular_labels.push(hf_label);
            last_reg_pos = Some(hf_span.start);
        }
        let mut has_none = false;
        let mut has_req = false;
        let conj_slice = state.hir.field_conjuncts(hf_conjuncts);
        let conj_count = conj_slice.len();
        for fc in conj_slice {
            match fc.constraint {
                FieldConstraint::None => has_none = true,
                FieldConstraint::Required => has_req = true,
                FieldConstraint::Optional => {}
            }
        }
        let eff_constraint = if has_none {
            FieldConstraint::None
        } else if has_req {
            FieldConstraint::Required
        } else {
            FieldConstraint::Optional
        };

        let field_span = hf_span;
        let arena_ref = &mut state.arena;
        let slot_idx = st_data.ensure_field(hf_label, eff_constraint, || {
            arena_ref.alloc_vertex(Vertex::new(field_span))
        });
        let child_vid = st_data.fields[slot_idx].value;
        st_data.fields[slot_idx].from_embedding |= is_embedding;
        {
            let cv = state.arena.vertex_mut(child_vid);
            cv.is_definition = hf_label.is_definition();
            cv.open_after_eval |= open_after_eval == AfterEval::Open || target_open_after_eval;
            cv.is_optional_field = st_data.fields[slot_idx].constraint == FieldConstraint::Optional;
            cv.is_required_field = st_data.fields[slot_idx].constraint == FieldConstraint::Required;
            if conj_count > 0 && cv.state == EvalState::Evaluated {
                cv.reset_unstarted();
            }
        }
        for c_idx in 0..conj_count {
            let fc = state.hir.field_conjuncts(hf_conjuncts)[c_idx];
            let c_span = child_ref_span
                .filter(|&rs| rs != fc.span)
                .unwrap_or(fc.span);
            state.arena.vertex_mut(child_vid).push_conjunct(Conjunct {
                env: struct_env,
                source: ConjunctSource::Expr(fc.value),
                close_mode: child_cm,
                span: c_span,
                caller_env: None,
            });
        }

        let attr_count = state.hir.attr_list(hf_attrs).len();
        for a_idx in 0..attr_count {
            let aid = state.hir.attr_list(hf_attrs)[a_idx];
            let core_attr = Arc::new(state.hir.attr(aid).to_core_attr(state.hir));
            if core_attr.name == "tag"
                && eff_constraint != FieldConstraint::Optional
                && let Some(tag_val) = resolve_tag_attr_value(ResolveTagAttrValueArgs {
                    body: &core_attr.body,
                    tags: &state.tags,
                    inject_vars: state.inject_vars,
                    span: core_attr.span,
                })
            {
                state.arena.vertex_mut(child_vid).push_conjunct(Conjunct {
                    env: struct_env,
                    source: ConjunctSource::Value(Arc::new(tag_val)),
                    close_mode: CloseMode::Open,
                    span: core_attr.span,
                    caller_env: None,
                });
            }
            st_data.push_field_attr(slot_idx, core_attr);
        }
    }

    // Patterns `[pat]: val`
    let mut local_pat_vids: SmallVec<[VertexId; 2]> = SmallVec::new();
    let pat_ids: SmallVec<[_; 4]> = state
        .hir
        .pattern_list(st_hir.patterns)
        .iter()
        .copied()
        .collect();
    if !pat_ids.is_empty() {
        state.arena.vertex_mut(target_vid).value = VertexValue::struct_val(st_data);
        for pid in pat_ids {
            let hp = state.hir.pattern(pid).clone();
            let pat_vid = eval_expr_with_policies(EvalExprWithPoliciesArgs {
                expr_id: hp.pattern,
                env: struct_env,
                close_mode: CloseMode::Open,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            local_pat_vids.push(pat_vid);
            if let VertexValue::Struct(ref mut s_arc) = state.arena.vertex_mut(target_vid).value {
                Arc::make_mut(s_arc).patterns.push(PatternEntry {
                    pattern: pat_vid,
                    template_expr: hp.value,
                    env: struct_env,
                    key_alias: hp.key_alias.map(|b| (b.slot, b.label, b.span)),
                    value_alias: hp.value_alias.map(|b| (b.slot, b.label, b.span)),
                    close_mode: child_cm,
                    span: hp.span,
                });
            }
        }
        st_data = match std::mem::replace(
            &mut state.arena.vertex_mut(target_vid).value,
            VertexValue::Top,
        ) {
            VertexValue::Struct(s) => VertexValue::into_struct_owned(s),
            _ => StructData::default(),
        };
    }

    // Dynamic fields
    let dyn_start = st_data.dynamic_fields.len();
    let df_count = state.hir.dynamic_field_list(st_hir.dynamic_fields).len();
    for d_idx in 0..df_count {
        let dfid = state.hir.dynamic_field_list(st_hir.dynamic_fields)[d_idx];
        let df = state.hir.dynamic_field(dfid).clone();
        let mut df_attrs = SmallVec::new();
        for &aid in state.hir.attr_list(df.attrs) {
            df_attrs.push(Arc::new(state.hir.attr(aid).to_core_attr(state.hir)));
        }
        let dyn_idx = st_data.dynamic_fields.len();
        if let Some(ka) = df.key_alias
            && let Some(slot_src) = state.arena.env_mut(struct_env).find_alias_mut(ka.slot)
        {
            *slot_src = SlotSource::DynamicAlias {
                struct_vertex: target_vid,
                dyn_idx,
                is_label: true,
            };
        }
        if let Some(va) = df.value_alias
            && let Some(slot_src) = state.arena.env_mut(struct_env).find_alias_mut(va.slot)
        {
            *slot_src = SlotSource::DynamicAlias {
                struct_vertex: target_vid,
                dyn_idx,
                is_label: false,
            };
        }
        st_data.dynamic_fields.push(DynamicFieldEntry {
            key_expr: df.key,
            value_expr: df.value,
            constraint: df.constraint,
            env: struct_env,
            attrs: df_attrs,
            key_alias: df.key_alias.map(|b| (b.slot, b.label, b.span)),
            value_alias: df.value_alias.map(|b| (b.slot, b.label, b.span)),
            close_mode: child_cm,
            span: df.span,
            comp_root_span: None,
            owner_cs: None,
            resolved_key: None,
            resolved_vertex: None,
        });
    }

    let sibling_labels = local_regular_labels.clone();
    if !local_regular_labels.is_empty() {
        let chain_pos = if child_ref_span.is_some() {
            chain_span.start
        } else {
            last_reg_pos.unwrap_or(chain_span.start)
        };
        st_data.field_chains.push(crate::graph::FieldChain {
            file: chain_span.file,
            pos: chain_pos,
            is_explicit,
            is_comp,
            is_for: false,
            labels: local_regular_labels.clone(),
        });
    }
    let is_inh = cm.is_inherited_closed() && !st_hir.closed_hash;
    let definition = match cm {
        CloseMode::DefinitionPart { definition, .. } if !st_hir.closed_hash => Some(definition),
        _ => None,
    };
    let close_call = match cm {
        CloseMode::CloseCall { call, env } => Some((call, env)),
        _ => None,
    };
    let my_owner_cs = if (st_hir.closed_hash || cm.is_closed())
        && (!st_hir.has_ellipsis || definition.is_some() || close_call.is_some())
    {
        let idx = st_data.closed_sets.len();
        let mut pgs: SmallVec<[EnvId; 2]> = SmallVec::new();
        for &g in &state.active_parent_groups {
            if Some(g) != eff_cg && !pgs.contains(&g) {
                pgs.push(g);
            }
        }
        st_data.closed_sets.push(ClosedSet {
            allowed_fields: local_regular_labels,
            patterns: local_pat_vids,
            is_open: st_hir.has_ellipsis,
            definition,
            close_call,
            from_enclosing_def: is_inh,
            def_env: is_inh.then_some(parent_env),
            conjunct_env: if inherited_owner_cs.is_none() {
                Some(parent_env)
            } else {
                None
            },
            closed_group: eff_cg,
            parent_groups: pgs,
            span: st_hir.span,
        });
        Some(idx)
    } else {
        inherited_owner_cs
    };
    for df in &mut st_data.dynamic_fields[dyn_start..] {
        df.owner_cs = my_owner_cs;
    }

    state.arena.vertex_mut(target_vid).value = VertexValue::struct_val(st_data);

    for &emb_expr in state.hir.expr_list(st_hir.embeddings) {
        embs_out.push(PendingEmb {
            expr: emb_expr,
            env: struct_env,
            close_mode: child_cm,
            owner_cs: my_owner_cs,
            sibling_fields: sibling_labels.clone(),
            span: state.hir.expr(emb_expr).span(),
        });
    }
    for &comp_id in state.hir.comprehension_list(st_hir.comprehensions) {
        let has_bt = comprehension_tests_bottom(comp_id, state.hir);
        comps_out.push(PendingComp {
            done: false,
            comp_id,
            env: struct_env,
            close_mode: child_cm,
            owner_cs: my_owner_cs,
            has_bottom_test: has_bt,
            root_span: None,
        });
    }
}

struct InstallResolvedDynamicFieldArgs<'a0, 'a1, 'a2, R> {
    target_vid: VertexId,
    index: usize,
    key: String,
    field: DynamicFieldEntry,
    cs_parent: &'a0 [Option<usize>],
    state: &'a1 mut EngineState<'a2, R>,
}

fn install_resolved_dynamic_field<R>(
    InstallResolvedDynamicFieldArgs {
        target_vid,
        index,
        key,
        field,
        cs_parent,
        state,
    }: InstallResolvedDynamicFieldArgs<'_, '_, '_, R>,
) {
    let label = state
        .hir
        .interner_mut()
        .intern_label(&key, LabelKind::Regular, None);
    let fresh_vid = state.arena.alloc_vertex(Vertex::new(field.span));
    let VertexValue::Struct(ref mut data) = state.arena.vertex_mut(target_vid).value else {
        return;
    };
    let data = Arc::make_mut(data);
    let slot_index = data.ensure_field(label, field.constraint, || fresh_vid);
    let slot = &data.fields[slot_index];
    let child_vid = slot.value;
    let constraint = slot.constraint;
    data.dynamic_fields[index].resolved_key = Some(key);
    data.dynamic_fields[index].resolved_vertex = Some(child_vid);
    for attr in field.attrs {
        data.push_field_attr(slot_index, attr);
    }
    let mut owner_index = field.owner_cs;
    while let Some(index) = owner_index {
        if let Some(owner) = data.closed_sets.get_mut(index)
            && !owner.allowed_fields.contains(&label)
        {
            owner.allowed_fields.push(label);
        }
        owner_index = cs_parent.get(index).copied().flatten();
    }

    let child = state.arena.vertex_mut(child_vid);
    child.push_conjunct(Conjunct {
        env: field.env,
        source: ConjunctSource::Expr(field.value_expr),
        close_mode: field.close_mode,
        span: field.span,
        caller_env: None,
    });
    child.is_optional_field = constraint == FieldConstraint::Optional;
    child.is_required_field = constraint == FieldConstraint::Required;
}

struct AbsorbComprehensionYieldsArgs<
    'a0,
    'a1,
    'a2,
    'a3,
    'a4,
    'a5,
    'a6,
    'a7,
    'a8,
    'a9,
    'a10,
    R,
    B,
    C,
    CD,
    DR,
> where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    target_vid: VertexId,
    yields: Vec<CompYield>,
    owner_cs: Option<usize>,
    cs_parent: &'a0 mut Vec<Option<usize>>,
    pending_embs: &'a1 mut Vec<PendingEmb>,
    pending_comps: &'a2 mut Vec<PendingComp>,
    embedded_scalars: &'a3 mut Vec<VertexValue>,
    state: &'a4 mut EngineState<'a5, R>,
    unifier: &'a6 dyn Unifier,
    bound_checker: &'a7 B,
    closedness: &'a8 C,
    cycle_detector: &'a9 mut CD,
    default_resolver: &'a10 DR,
}

#[allow(clippy::too_many_arguments)]
fn absorb_comprehension_yields<R, B, C, CD, DR>(
    AbsorbComprehensionYieldsArgs {
        target_vid,
        yields,
        owner_cs,
        cs_parent,
        pending_embs,
        pending_comps,
        embedded_scalars,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: AbsorbComprehensionYieldsArgs<
        '_,
        '_,
        '_,
        '_,
        '_,
        '_,
        '_,
        '_,
        '_,
        '_,
        '_,
        R,
        B,
        C,
        CD,
        DR,
    >,
) where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    for y in yields {
        match y {
            CompYield::HirStruct {
                struct_id,
                env,
                close_mode,
            } => {
                let added_fields: SmallVec<[LabelId; 8]> = state
                    .hir
                    .field_list(state.hir.hir_struct(struct_id).fields)
                    .iter()
                    .map(|&fid| state.hir.field(fid).label)
                    .filter(|l| l.is_regular())
                    .collect();
                let prev_pat_len = match &state.arena.vertex(target_vid).value {
                    VertexValue::Struct(s) => s.patterns.len(),
                    _ => 0,
                };
                let comp_cm = match close_mode {
                    CloseMode::RecursiveClosed {
                        allow_embedding_siblings,
                    }
                    | CloseMode::DefinitionPart {
                        allow_embedding_siblings,
                        ..
                    }
                    | CloseMode::InheritedClosed {
                        allow_embedding_siblings,
                    } => CloseMode::InheritedChildren {
                        allow_embedding_siblings,
                    },
                    other => other,
                };
                let comp_st_span = state.hir.hir_struct(struct_id).span;
                // The yielded literal is part of the struct that holds the comprehension.
                let mut host = env;
                while state.arena.env(host).kind == ScopeKind::ComprehensionClause
                    && let Some(parent) = state.arena.env(host).parent
                {
                    host = parent;
                }
                install_hir_struct(InstallHirStructArgs {
                    target_vid,
                    sid: struct_id,
                    parent_env: env,
                    cm: comp_cm,
                    is_embedding: true,
                    inherited_owner_cs: owner_cs,
                    override_closed_group: None,
                    embedding_host: Some(host),
                    chain_span: comp_st_span,
                    is_explicit: false,
                    is_comp: true,
                    child_ref_span: None,
                    open_after_eval: AfterEval::Keep,
                    embs_out: pending_embs,
                    comps_out: pending_comps,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                });
                if let VertexValue::Struct(ref mut s_arc) = state.arena.vertex_mut(target_vid).value
                {
                    let s = Arc::make_mut(s_arc);
                    if s.closed_sets.len() > cs_parent.len() {
                        cs_parent.resize(s.closed_sets.len(), owner_cs);
                    }
                    let added_pats: SmallVec<[VertexId; 2]> = s
                        .patterns
                        .iter()
                        .skip(prev_pat_len)
                        .map(|p| p.pattern)
                        .collect();
                    let mut cur_ocs = owner_cs;
                    while let Some(ocs) = cur_ocs {
                        if let Some(owner) = s.closed_sets.get_mut(ocs) {
                            for &lbl in &added_fields {
                                if !owner.allowed_fields.contains(&lbl) {
                                    owner.allowed_fields.push(lbl);
                                }
                            }
                            for &pv in &added_pats {
                                if !owner.patterns.contains(&pv) {
                                    owner.patterns.push(pv);
                                }
                            }
                        }
                        cur_ocs = cs_parent.get(ocs).copied().flatten();
                    }
                }
            }
            CompYield::Vertex(y_vid) => {
                eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
                    id: y_vid,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                });
                let y_val = state.arena.vertex(y_vid).value.clone();
                match y_val {
                    VertexValue::Struct(st) => {
                        let added_fields: SmallVec<[LabelId; 8]> = st
                            .fields
                            .iter()
                            .filter(|f| f.label.is_regular())
                            .map(|f| f.label)
                            .collect();
                        let added_pats: SmallVec<[VertexId; 2]> =
                            st.patterns.iter().map(|p| p.pattern).collect();
                        let span = state.arena.vertex(y_vid).span;
                        merge_struct_data_into_vertex(MergeStructDataIntoVertexArgs {
                            target_vid,
                            other: &st,
                            mark_chains_explicit: false,
                            mark_chains_comp: true,
                            allow_sib_fields: None,
                            span,
                            state,
                            unifier,
                            bound_checker,
                            closedness,
                            cycle_detector,
                            default_resolver,
                        });
                        if let VertexValue::Struct(ref mut s_arc) =
                            state.arena.vertex_mut(target_vid).value
                        {
                            let s = Arc::make_mut(s_arc);
                            if s.closed_sets.len() > cs_parent.len() {
                                cs_parent.resize(s.closed_sets.len(), owner_cs);
                            }
                            let mut cur_ocs = owner_cs;
                            while let Some(ocs) = cur_ocs {
                                if let Some(owner) = s.closed_sets.get_mut(ocs) {
                                    for &lbl in &added_fields {
                                        if !owner.allowed_fields.contains(&lbl) {
                                            owner.allowed_fields.push(lbl);
                                        }
                                    }
                                    for &pv in &added_pats {
                                        if !owner.patterns.contains(&pv) {
                                            owner.patterns.push(pv);
                                        }
                                    }
                                }
                                cur_ocs = cs_parent.get(ocs).copied().flatten();
                            }
                        }
                    }
                    VertexValue::Bottom(b) => {
                        if b.is_hard_error() {
                            let vm = state.arena.vertex_mut(target_vid);
                            vm.value = VertexValue::Bottom(b);
                            vm.mat_flags = 0;
                        } else if b.kind.is_incomplete() {
                            embedded_scalars.push(VertexValue::Bottom(b));
                        }
                    }
                    other => {
                        embedded_scalars.push(other);
                    }
                }
            }
        }
    }
}

struct MergeStructDataIntoVertexArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    target_vid: VertexId,
    other: &'a0 StructData,
    mark_chains_explicit: bool,
    mark_chains_comp: bool,
    allow_sib_fields: Option<&'a1 [LabelId]>,
    span: Span,
    state: &'a2 mut EngineState<'a3, R>,
    unifier: &'a4 dyn Unifier,
    bound_checker: &'a5 B,
    closedness: &'a6 C,
    cycle_detector: &'a7 mut CD,
    default_resolver: &'a8 DR,
}

#[allow(clippy::too_many_arguments)]
fn merge_struct_data_into_vertex<R, B, C, CD, DR>(
    MergeStructDataIntoVertexArgs {
        target_vid,
        other,
        mark_chains_explicit,
        mark_chains_comp,
        allow_sib_fields,
        span,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: MergeStructDataIntoVertexArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    let mut st = match std::mem::replace(
        &mut state.arena.vertex_mut(target_vid).value,
        VertexValue::Top,
    ) {
        VertexValue::Struct(s) => VertexValue::into_struct_owned(s),
        _ => StructData::default(),
    };
    st.has_pending_fields |= other.has_pending_fields;
    st.has_ellipsis |= other.has_ellipsis;
    st.is_closed |= other.is_closed;
    for attr in &other.attrs {
        st.push_attr(attr.clone());
    }
    let cs_start = st.closed_sets.len();
    st.closed_sets.extend(other.closed_sets.iter().cloned());
    if let Some(sibs) = allow_sib_fields {
        for cs in &mut st.closed_sets[cs_start..] {
            for &lbl in sibs {
                if !cs.allowed_fields.contains(&lbl) {
                    cs.allowed_fields.push(lbl);
                }
            }
        }
    }
    st.patterns.extend(other.patterns.iter().cloned());
    st.validators.extend(other.validators.iter().cloned());
    for &os in &other.origin_structs {
        if !st.origin_structs.contains(&os) {
            st.origin_structs.push(os);
        }
    }
    if other.field_chains.is_empty() {
        let labels: SmallVec<[LabelId; 8]> = other
            .fields
            .iter()
            .filter(|f| f.label.is_regular())
            .map(|f| f.label)
            .collect();
        if !labels.is_empty() {
            st.field_chains.push(crate::graph::FieldChain {
                file: span.file,
                pos: span.start,
                is_explicit: false,
                is_comp: mark_chains_comp,
                is_for: false,
                labels,
            });
        }
    } else {
        let chain_start = st.field_chains.len();
        st.field_chains.extend(other.field_chains.iter().cloned());
        if mark_chains_explicit || mark_chains_comp {
            for c in &mut st.field_chains[chain_start..] {
                if mark_chains_explicit && !c.is_comp {
                    c.is_explicit = true;
                }
                if mark_chains_comp {
                    c.is_comp = true;
                }
            }
        }
    }

    let mut st_groups: SmallVec<[EnvId; 2]> = SmallVec::new();
    for cs in &st.closed_sets {
        for &g in &cs.parent_groups {
            if !st_groups.contains(&g) {
                st_groups.push(g);
            }
        }
    }
    let mut other_groups: SmallVec<[EnvId; 2]> = SmallVec::new();
    for cs in &other.closed_sets {
        for &g in &cs.parent_groups {
            if !other_groups.contains(&g) {
                other_groups.push(g);
            }
        }
    }
    for f in &other.fields {
        if let Some(existing) = st.get_field_mut(f.label) {
            existing.constraint = merge_field_constraint(existing.constraint, f.constraint);
            for a in &f.attrs {
                if !existing.attrs.iter().any(|ea| ea.raw == a.raw) {
                    existing.attrs.push(Arc::clone(a));
                }
            }
            let old_val = if st_groups.is_empty() {
                existing.value
            } else {
                attach_parent_groups_to_vertex(AttachParentGroupsToVertexArgs {
                    vid: existing.value,
                    groups: &st_groups,
                    state,
                    span,
                })
            };
            let other_val = if other_groups.is_empty() {
                f.value
            } else {
                attach_parent_groups_to_vertex(AttachParentGroupsToVertexArgs {
                    vid: f.value,
                    groups: &other_groups,
                    state,
                    span,
                })
            };
            let combined_vid = if old_val == other_val {
                old_val
            } else {
                let cv = state.arena.alloc_vertex(Vertex::new(span));
                let lhs_conjs = state.arena.vertex(old_val).conjuncts.clone();
                let rhs_conjs = state.arena.vertex(other_val).conjuncts.clone();
                let fallback_env = lhs_conjs
                    .first()
                    .or_else(|| rhs_conjs.first())
                    .map_or_else(|| EnvId::from_raw(0), |c| c.env);
                if lhs_conjs.is_empty() || !st_groups.is_empty() {
                    state.arena.vertex_mut(cv).conjuncts.push(Conjunct {
                        env: fallback_env,
                        source: ConjunctSource::Vertex(old_val),
                        close_mode: CloseMode::Open,
                        span,
                        caller_env: None,
                    });
                } else {
                    state.arena.vertex_mut(cv).conjuncts.extend(lhs_conjs);
                }
                if rhs_conjs.is_empty() || !other_groups.is_empty() {
                    state.arena.vertex_mut(cv).conjuncts.push(Conjunct {
                        env: fallback_env,
                        source: ConjunctSource::Vertex(other_val),
                        close_mode: CloseMode::Open,
                        span,
                        caller_env: None,
                    });
                } else {
                    state.arena.vertex_mut(cv).conjuncts.extend(rhs_conjs);
                }
                cv
            };
            existing.value = combined_vid;
            state.arena.vertex_mut(combined_vid).is_optional_field =
                existing.constraint == FieldConstraint::Optional;
            state.arena.vertex_mut(combined_vid).is_required_field =
                existing.constraint == FieldConstraint::Required;
        } else {
            let isolated_vid = if other_groups.is_empty() {
                let isolated_v = state.arena.vertex(f.value).clone();
                state.arena.alloc_vertex(isolated_v)
            } else {
                attach_parent_groups_to_vertex(AttachParentGroupsToVertexArgs {
                    vid: f.value,
                    groups: &other_groups,
                    state,
                    span,
                })
            };
            let idx = st.ensure_field(f.label, f.constraint, || isolated_vid);
            for a in &f.attrs {
                st.push_field_attr(idx, Arc::clone(a));
            }
        }
    }
    if let Some(sc) = &other.embedded_scalar {
        if let Some(existing_sc) = st.embedded_scalar {
            let u = call_unifier(CallUnifierArgs {
                lhs: &existing_sc,
                rhs: sc,
                lhs_vid: None,
                rhs_vid: None,
                span,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            st.embedded_scalar = Some(Box::new(u));
        } else {
            st.embedded_scalar = Some(sc.clone());
        }
    }
    if st.embedded_scalar.is_some() && st.fields.iter().any(|f| f.label.is_regular()) {
        let vm = state.arena.vertex_mut(target_vid);
        vm.value = VertexValue::bottom(
            BottomKind::Conflict,
            "cannot embed scalar/non-struct value alongside regular fields",
            span,
        );
        vm.mat_flags = 0;
        return;
    }
    let vm = state.arena.vertex_mut(target_vid);
    vm.value = VertexValue::struct_val(st);
    vm.mat_flags = 0;
}

struct ApplyPatternsWithPoliciesArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    patterns: &'a0 [PatternEntry],
    fields: &'a1 mut [FieldSlot],
    span: Span,
    state: &'a2 mut EngineState<'a3, R>,
    unifier: &'a4 dyn Unifier,
    bound_checker: &'a5 B,
    closedness: &'a6 C,
    cycle_detector: &'a7 mut CD,
    default_resolver: &'a8 DR,
}

#[allow(clippy::too_many_arguments)]
fn apply_patterns_with_policies<R, B, C, CD, DR>(
    ApplyPatternsWithPoliciesArgs {
        patterns,
        fields,
        span,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: ApplyPatternsWithPoliciesArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    for field in fields.iter_mut() {
        if !field.label.is_regular() || field.constraint == FieldConstraint::Optional {
            continue;
        }
        let label_str = state.hir.label(field.label).to_string();
        let label_val = VertexValue::string(label_str.clone());
        for pat in patterns {
            eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
                id: pat.pattern,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            let pat_val = state.arena.vertex(pat.pattern).value.clone();
            let test = call_unifier(CallUnifierArgs {
                lhs: &pat_val,
                rhs: &label_val,
                lhs_vid: Some(pat.pattern),
                rhs_vid: None,
                span: pat.span,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            if test.is_bottom() {
                // A pattern that is itself an error (a regular expression that
                // does not compile) is not a pattern the label fails to match:
                // every field it is tried against is that error.
                if let VertexValue::Bottom(error) = &pat_val
                    && error.kind == BottomKind::EvalError
                    && error.message.starts_with(crate::graph::INVALID_REGEX)
                {
                    field.value = state
                        .arena
                        .alloc_val(VertexValue::Bottom(error.clone()), pat.span);
                    break;
                }
                continue;
            }
            // A selector on an import resolves independently of the pattern's
            // iteration bindings. Avoid multiplying identical schema conjuncts.
            if pat.key_alias.is_none()
                && pat.value_alias.is_none()
                && matches!(
                    state.hir.expr(pat.template_expr),
                    HirExpr::Selector { base, label, .. }
                        if label.is_definition()
                            && matches!(
                                state.hir.expr(*base),
                                HirExpr::Ref { reference: ResolvedRef::Import { .. }, .. }
                            )
                )
                && state.arena.vertex(field.value).conjuncts.iter().any(|conjunct| {
                    matches!(conjunct.source, ConjunctSource::Expr(expr) if expr == pat.template_expr)
                        && conjunct.close_mode == pat.close_mode
                        && state.arena.env(conjunct.env).eval_pkg == state.arena.env(pat.env).eval_pkg
                })
            {
                continue;
            }
            let pat_env = if pat.key_alias.is_some() || pat.value_alias.is_some() {
                let mut aliases = SmallVec::new();
                if let Some((slot, _, _)) = pat.key_alias {
                    aliases.push((slot, SlotSource::String(label_str.clone())));
                }
                if let Some((slot, _, _)) = pat.value_alias {
                    aliases.push((slot, SlotSource::Vertex(field.value)));
                }
                state.arena.alloc_env(EnvFrame {
                    kind: ScopeKind::Pattern,
                    parent: Some(pat.env),
                    vertex: None,
                    pkg_id: state.arena.env(pat.env).pkg_id,
                    eval_pkg: state.arena.env(pat.env).eval_pkg,
                    hir_struct: None,
                    lets: SmallVec::new(),
                    aliases,
                    close_mode: pat.close_mode,
                    closed_group: state.arena.env(pat.env).closed_group,
                })
            } else {
                pat.env
            };
            state.arena.vertex_mut(field.value).push_conjunct(Conjunct {
                env: pat_env,
                source: ConjunctSource::Expr(pat.template_expr),
                close_mode: pat.close_mode,
                span: pat.span,
                caller_env: None,
            });
        }
        let _ = span;
    }
}

struct CheckStructClosednessWithPoliciesArgs<
    'a0,
    'a1,
    'a2,
    'a3,
    'a4,
    'a5,
    'a6,
    'a7,
    R,
    B,
    C,
    CD,
    DR,
> where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    st: &'a0 mut StructData,
    span: Span,
    state: &'a1 mut EngineState<'a2, R>,
    unifier: &'a3 dyn Unifier,
    bound_checker: &'a4 B,
    closedness: &'a5 C,
    cycle_detector: &'a6 mut CD,
    default_resolver: &'a7 DR,
}

#[allow(clippy::too_many_arguments)]
fn check_struct_closedness_with_policies<R, B, C, CD, DR>(
    CheckStructClosednessWithPoliciesArgs {
        st,
        span,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: CheckStructClosednessWithPoliciesArgs<'_, '_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    if st.closed_sets.is_empty() {
        return;
    }
    let mut coalesced: SmallVec<[ClosedSet; 1]> = SmallVec::new();
    for cs in &st.closed_sets {
        if let Some(existing) = coalesced.iter_mut().find(|other| {
            (cs.close_call.is_some() && cs.close_call == other.close_call)
                || (cs.definition.is_some()
                    && cs.definition == other.definition
                    && cs.from_enclosing_def == other.from_enclosing_def)
                || (cs.from_enclosing_def
                    && other.from_enclosing_def
                    && cs.def_env.is_some()
                    && cs.def_env == other.def_env)
        }) {
            for &lbl in &cs.allowed_fields {
                if !existing.allowed_fields.contains(&lbl) {
                    existing.allowed_fields.push(lbl);
                }
            }
            existing.patterns.extend(cs.patterns.iter().copied());
            if cs.definition.is_some() || cs.close_call.is_some() {
                existing.is_open |= cs.is_open;
            }
            continue;
        }
        coalesced.push(cs.clone());
    }
    let snapshot = coalesced.clone();
    for cs in &mut coalesced {
        if cs.from_enclosing_def
            && let Some(de) = cs.def_env
        {
            for sib in &snapshot {
                if sib.conjunct_env == Some(de)
                    || (cs.conjunct_env.is_some() && sib.conjunct_env == cs.conjunct_env)
                    || cs.closed_group.is_some_and(|cg| {
                        sib.closed_group == Some(cg) || sib.parent_groups.contains(&cg)
                    })
                    || sib.conjunct_env.is_some_and(|mut env| {
                        // A refinement admits fields declared by its embedded base.
                        // The base's own closed set still restricts the refinement.
                        while let Some(&host) = state.embedding_hosts.get(&env) {
                            let mut scope = Some(de);
                            while let Some(local) = scope {
                                if local == host {
                                    return true;
                                }
                                scope = state.arena.env(local).parent;
                            }
                            env = host;
                        }
                        false
                    })
                    || sib
                        .conjunct_env
                        .is_some_and(|env| embedded_together(de, env, state))
                {
                    for &lbl in &sib.allowed_fields {
                        if !cs.allowed_fields.contains(&lbl) {
                            cs.allowed_fields.push(lbl);
                        }
                    }
                    cs.patterns.extend(sib.patterns.iter().copied());
                }
            }
        }
    }
    st.closed_sets.clone_from(&coalesced);
    let closed_sets = coalesced;
    for field in &mut st.fields {
        if !field.label.is_regular() || field.constraint == FieldConstraint::Optional {
            continue;
        }
        let label = field.label;
        let allowed = closedness.is_field_allowed(label, &closed_sets, &mut |pat_vid, lbl| {
            eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
                id: pat_vid,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            let pat_val = state.arena.vertex(pat_vid).value.clone();
            let lbl_str = state.hir.label(lbl).to_string();
            let lbl_val = VertexValue::string(lbl_str);
            let u = call_unifier(CallUnifierArgs {
                lhs: &pat_val,
                rhs: &lbl_val,
                lhs_vid: Some(pat_vid),
                rhs_vid: None,
                span,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            !u.is_bottom()
        });
        if !allowed {
            field.value = state.arena.alloc_val(
                VertexValue::bottom(
                    BottomKind::NotAllowedField,
                    "field not allowed".to_owned(),
                    span,
                ),
                span,
            );
        }
    }
}
/// Whether the literal `sibling` belongs to a struct that embeds the value `member` comes from.
///
/// A value embedded in a definition is part of that definition, so its declarations, the
/// other embeddings and the enclosing literal admit each other's nested fields:
/// `v: s: {a: 1}, v: s: {b: 2}, #P: {v, s: c: 3}`. An embedded definition is not
/// `InheritedClosed` and keeps its own restrictions, so the walk from `member` stops there.
fn embedded_together<R: StdlibRegistry>(
    member: EnvId,
    sibling: EnvId,
    state: &EngineState<'_, R>,
) -> bool {
    let mut hosts: SmallVec<[EnvId; 4]> = SmallVec::new();
    let mut scope = Some(member);
    while let Some(env) = scope {
        let frame = state.arena.env(env);
        scope = match state.embedding_hosts.get(&env) {
            Some(&host)
                if (frame.close_mode.is_inherited_closed()
                    || matches!(frame.close_mode, CloseMode::InheritedChildren { .. }))
                    && !hosts.contains(&host) =>
            {
                hosts.push(host);
                Some(host)
            }
            Some(_) => None,
            None => frame.parent,
        };
    }
    if hosts.is_empty() {
        return false;
    }
    let mut visited: SmallVec<[EnvId; 8]> = SmallVec::new();
    let mut scope = Some(sibling);
    while let Some(env) = scope {
        if hosts.contains(&env) {
            return true;
        }
        if visited.contains(&env) {
            return false;
        }
        visited.push(env);
        scope = state
            .embedding_hosts
            .get(&env)
            .copied()
            .or(state.arena.env(env).parent);
    }
    false
}

#[cfg(test)]
mod closed_def_cache_tests {
    use super::*;

    #[test]
    fn closed_definition_cache_checks_source_epoch_and_mode() {
        let mut hir = HirArena::new();
        let stdlib = DefaultStdlibRegistry::empty();
        let mut engine = CueEvalEngine::new(CueEvalEngineNewArgs {
            hir: &mut hir,
            stdlib: &stdlib,
            tags: Vec::new(),
            inject_vars: false,
            promote_float_bounds: false,
        });
        let state = &mut engine.state;
        let source = state.arena.alloc_vertex(Vertex::new(Span::dummy()));
        let closed = state.arena.alloc_vertex(Vertex::new(Span::dummy()));
        let epoch = state.arena.vertex(source).epoch;

        state.cache_closed_def(EngineStateCacheClosedDefArgs {
            source,
            allow_siblings: false,
            epoch,
            value: closed,
        });
        assert_eq!(
            state.cached_closed_def(source, AllowSiblings::No),
            Some(closed)
        );
        assert_eq!(state.cached_closed_def(source, AllowSiblings::Yes), None);

        state.arena.vertex_mut(source).reset_unstarted();
        assert_eq!(state.cached_closed_def(source, AllowSiblings::No), None);
        let new_epoch = state.arena.vertex(source).epoch;
        state.cache_closed_def(EngineStateCacheClosedDefArgs {
            source,
            allow_siblings: false,
            epoch: new_epoch,
            value: closed,
        });
        assert_eq!(
            state.cached_closed_def(source, AllowSiblings::No),
            Some(closed)
        );
    }
}
