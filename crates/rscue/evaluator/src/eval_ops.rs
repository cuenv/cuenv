//! Expression evaluation, operators, stdlib/universe calls, comprehensions,
//! and demand-driven deep materialization for `CueEvalEngine`.

use std::fmt::Write as _;
use std::sync::Arc;

use rscue_core::{
    BottomKind, BoundOp, CueFloat, CueInt, CueNumber, CueNumericOps, Interner, LabelId, LabelKind,
    NumericOps, Span, Spanned, parse_cue_float, parse_cue_int, parse_cue_number,
};
use rscue_hir::{
    HirArena, HirBinaryOp, HirClause, HirComprehensionId, HirExpr, HirExprId, HirInterpPart,
    HirStructId, HirUnaryOp, ResolvedRef, ScopeKind, UniverseSymbol,
};
use rscue_parser::FieldConstraint;
use rscue_stdlib::{
    BuiltinMode, StdlibMember, StdlibRegistry, is_sorted_with_comparator, sort_with_comparator,
};
use smallvec::SmallVec;

use crate::engine::{
    AllowSiblings, AttachParentGroupsToVertexArgs, CallUnifierArgs, EngineState,
    EngineStateCacheClosedDefArgs, EvalStructRecipesWithCallerEnvArgs,
    EvalStructRecipesWithPoliciesArgs, EvalVertexWithPoliciesArgs, TagBinding,
    TryCollectStructRecipesArgs, TryFastReusePureDefArgs, TryUnwrapVertexRecipesArgs,
    UnifyVerticesWithPoliciesArgs, call_unifier, compute_conjunct_key,
    compute_recipes_conjunct_key, eval_struct_recipes_with_policies, eval_vertex_with_policies,
    try_fast_reuse_pure_def, try_unwrap_vertex_recipes, unify_vertices_with_policies,
};
use crate::error::BottomPayload;
use crate::graph::{
    BoundConstraint, BoundData, BoundRhs, BuiltinTarget, CloseMode, Conjunct, ConjunctSource,
    EnvFrame, EnvId, EvalArena, EvalState, ListData, SlotSource, StructData, Vertex, VertexId,
    VertexValue,
};
use crate::lattice::{
    VertexValuesStructurallyEqualArgs, has_hard_bottom_recursive, is_incomplete_value, kind_label,
    ord_matches, unwrap_default_val, vertex_values_structurally_equal,
};
use crate::match_n::ConstraintArgs;
use crate::traits::{
    BoundChecker, ClosednessPolicy, CycleDetector, CycleDetectorEnterStructPathWithKeyArgs,
    DefaultResolver, DefaultResolverNormalizeDisjunctionWithInternerArgs, Unifier,
};
use crate::value_view::{ArenaView, MaterializedToVertexValueArgs, materialized_to_vertex_value};

pub enum CompYield {
    HirStruct {
        struct_id: HirStructId,
        env: EnvId,
        close_mode: CloseMode,
    },
    Vertex(VertexId),
}

// ============================================================================
// Expression Evaluation
// ============================================================================

/// Arguments for [`eval_expr_with_policies`].
pub struct EvalExprWithPoliciesArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    /// The `expr_id` argument.
    pub expr_id: HirExprId,
    /// The `env` argument.
    pub env: EnvId,
    /// The `close_mode` argument.
    pub close_mode: CloseMode,
    /// The `state` argument.
    pub state: &'a0 mut EngineState<'a1, R>,
    /// The `unifier` argument.
    pub unifier: &'a2 dyn Unifier,
    /// The `bound_checker` argument.
    pub bound_checker: &'a3 B,
    /// The `closedness` argument.
    pub closedness: &'a4 C,
    /// The `cycle_detector` argument.
    pub cycle_detector: &'a5 mut CD,
    /// The `default_resolver` argument.
    pub default_resolver: &'a6 DR,
}

#[allow(clippy::too_many_arguments)]
pub fn eval_expr_with_policies<R, B, C, CD, DR>(
    EvalExprWithPoliciesArgs {
        expr_id,
        env,
        close_mode,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: EvalExprWithPoliciesArgs<'_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) -> VertexId
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    if state.cancel.is_cancelled() {
        let span = state.hir.expr(expr_id).span();
        return state.arena.alloc_val(
            VertexValue::bottom(BottomKind::EvalError, "evaluation cancelled", span),
            span,
        );
    }
    if state.expr_depth > 1536 {
        let span = state.hir.expr(expr_id).span();
        return state.arena.alloc_val(
            VertexValue::bottom(
                BottomKind::StructuralCycle,
                "expression recursion depth exceeded",
                span,
            ),
            span,
        );
    }
    state.expr_depth += 1;
    let out = eval_expr_with_policies_inner(EvalExprWithPoliciesInnerArgs {
        expr_id,
        env,
        close_mode,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    });
    state.expr_depth -= 1;
    out
}

struct EvalExprWithPoliciesInnerArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    expr_id: HirExprId,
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
fn eval_expr_with_policies_inner<R, B, C, CD, DR>(
    EvalExprWithPoliciesInnerArgs {
        expr_id,
        env,
        close_mode,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: EvalExprWithPoliciesInnerArgs<'_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) -> VertexId
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    let expr = state.hir.expr(expr_id).clone();
    match expr {
        HirExpr::Ref { reference, span } => eval_ref(EvalRefArgs {
            reference,
            env,
            close_mode,
            span,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        }),
        HirExpr::Unresolved { name, span } => {
            let s = state.hir.str(name);
            state.arena.alloc_val(
                VertexValue::bottom(
                    BottomKind::EvalError,
                    format!("reference '{s}' not found"),
                    span,
                ),
                span,
            )
        }
        HirExpr::Bottom(span) => state.arena.alloc_val(
            VertexValue::bottom(
                BottomKind::UserError,
                "explicit error (_|_ literal) in source",
                span,
            ),
            span,
        ),
        HirExpr::Null(span) => state.arena.alloc_val(VertexValue::Null, span),
        HirExpr::Bool { value, span } => {
            state.arena.alloc_val(VertexValue::Bool(Some(value)), span)
        }
        HirExpr::Int { value, span } => state.arena.alloc_val(VertexValue::int(value), span),
        HirExpr::Float { value, span } => state.arena.alloc_val(VertexValue::float(value), span),
        HirExpr::String { value, span } => {
            let s = state.hir.str(value).to_string();
            state.arena.alloc_val(VertexValue::string(s), span)
        }
        HirExpr::Bytes { value, span } => {
            let b = state.hir.bytes(value).to_vec();
            state.arena.alloc_val(VertexValue::bytes(b), span)
        }
        HirExpr::Interpolate {
            is_bytes,
            parts,
            span,
        } => eval_interpolate(EvalInterpolateArgs {
            is_bytes,
            parts,
            env,
            span,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        }),
        HirExpr::List {
            elems,
            ellipsis,
            closed_hash: _,
            span,
        } => eval_list(EvalListArgs {
            elems,
            ellipsis,
            env,
            close_mode,
            span,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        }),
        HirExpr::Struct { struct_id, span } => {
            let vid = state.arena.alloc_conjunct(Conjunct {
                env,
                source: ConjunctSource::Struct(struct_id),
                close_mode,
                span,
                caller_env: None,
            });
            eval_struct_recipes_with_policies(EvalStructRecipesWithPoliciesArgs {
                target_vid: vid,
                recipes: &[(struct_id, env, close_mode, span, false, false)],
                extra_struct_vals: &[],
                span,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            vid
        }
        HirExpr::Comprehension { comp_id, span } => {
            match expand_comprehension_with_policies(ExpandComprehensionWithPoliciesArgs {
                comp_id,
                env,
                close_mode,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            }) {
                Ok(yields) => {
                    if yields.is_empty() {
                        state
                            .arena
                            .alloc_val(VertexValue::struct_val(StructData::default()), span)
                    } else if yields.len() == 1 {
                        yields[0]
                    } else {
                        let mut acc = yields[0];
                        for &yv in &yields[1..] {
                            acc = unify_vertices_with_policies(UnifyVerticesWithPoliciesArgs {
                                lhs: acc,
                                rhs: yv,
                                span,
                                state,
                                unifier,
                                bound_checker,
                                closedness,
                                cycle_detector,
                                default_resolver,
                            });
                        }
                        acc
                    }
                }
                Err(b) => state.arena.alloc_val(VertexValue::Bottom(b), span),
            }
        }
        HirExpr::Selector { base, label, span } => {
            let base_vid = if let HirExpr::Ref {
                reference: ResolvedRef::Import { import_id },
                span,
            } = *state.hir.expr(base)
            {
                // Keep direct import selectors on the package lookup path for
                // lazy field access and closed-definition caching.
                let package = eval_import(EvalImportArgs {
                    import_id,
                    env,
                    span,
                    state,
                });
                state.arena.alloc_val(package, span)
            } else {
                eval_expr_with_policies(EvalExprWithPoliciesArgs {
                    expr_id: base,
                    env,
                    close_mode: CloseMode::Open,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                })
            };
            let res = eval_struct_field_lookup(EvalStructFieldLookupArgs {
                struct_vertex: base_vid,
                label,
                as_selector: true,
                span,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            if label.is_definition()
                && matches!(state.arena.vertex(res).value, VertexValue::Struct(_))
            {
                let is_pkg_base = matches!(
                    state.arena.vertex(base_vid).value,
                    VertexValue::Builtin(BuiltinTarget::CuePackage { .. })
                );
                let allow_sib = current_allow_siblings(env, state);
                let can_cache_def = is_pkg_base
                    && state.arena.vertex(res).state == EvalState::Evaluated
                    && state.eval_delegations.is_empty()
                    && state.speculative_redirects.is_empty()
                    && state.transient_cycles.is_empty()
                    && state.pending_cycle_checks.is_empty()
                    && state.active_parent_groups.is_empty()
                    && !cycle_detector.is_visiting_struct(res)
                    && !cycle_detector.is_evaluating(res)
                    && !state.active_expand.contains(&res);
                let res_epoch = state.arena.vertex(res).epoch;
                if can_cache_def
                    && let Some(cached) = state.cached_closed_def(
                        res,
                        if allow_sib {
                            AllowSiblings::Yes
                        } else {
                            AllowSiblings::No
                        },
                    )
                    && !cycle_detector.is_visiting_struct(cached)
                    && !cycle_detector.is_evaluating(cached)
                {
                    let pgroups = crate::engine::collect_parent_groups(env, state);
                    return crate::engine::attach_parent_groups_to_vertex(
                        AttachParentGroupsToVertexArgs {
                            vid: cached,
                            groups: &pgroups,
                            state,
                            span,
                        },
                    );
                }
                let mut recipes = Vec::new();
                let mut extra = Vec::new();
                let cm = CloseMode::RecursiveClosed {
                    allow_embedding_siblings: allow_sib,
                };
                if try_unwrap_vertex_recipes(TryUnwrapVertexRecipesArgs {
                    vid: res,
                    close_mode: cm,
                    span,
                    recipes: &mut recipes,
                    extra_vals: &mut extra,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                }) {
                    let closed_v = state.arena.alloc_vertex(Vertex::new(span));
                    let caller_env = state.arena.vertex(res).conjuncts.first().map(|c| c.env);
                    crate::engine::eval_struct_recipes_with_caller_env(
                        EvalStructRecipesWithCallerEnvArgs {
                            target_vid: closed_v,
                            recipes: &recipes,
                            extra_struct_vals: &extra,
                            caller_env,
                            span,
                            state,
                            unifier,
                            bound_checker,
                            closedness,
                            cycle_detector,
                            default_resolver,
                        },
                    );
                    if can_cache_def
                        && state.eval_delegations.is_empty()
                        && state.speculative_redirects.is_empty()
                        && state.transient_cycles.is_empty()
                        && state.pending_cycle_checks.is_empty()
                        && state.arena.vertex(closed_v).state == EvalState::Evaluated
                        && !matches!(state.arena.vertex(closed_v).value, VertexValue::Bottom(_))
                        && !has_hard_bottom_recursive(
                            &state.arena.vertex(closed_v).value,
                            &state.arena,
                        )
                    {
                        state.cache_closed_def(EngineStateCacheClosedDefArgs {
                            source: res,
                            allow_siblings: allow_sib,
                            epoch: res_epoch,
                            value: closed_v,
                        });
                    }
                    let pgroups = crate::engine::collect_parent_groups(env, state);
                    return crate::engine::attach_parent_groups_to_vertex(
                        AttachParentGroupsToVertexArgs {
                            vid: closed_v,
                            groups: &pgroups,
                            state,
                            span,
                        },
                    );
                }
            }
            res
        }
        HirExpr::Index { base, index, span } => eval_index(EvalIndexArgs {
            base,
            index,
            env,
            span,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        }),
        HirExpr::Slice {
            base,
            low,
            high,
            span,
        } => eval_slice(EvalSliceArgs {
            base,
            low,
            high,
            env,
            span,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        }),
        HirExpr::Call {
            func,
            args,
            ellipsis: _,
            span,
        } => eval_call(EvalCallArgs {
            func,
            args,
            env,
            span,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        }),
        HirExpr::Unary { op, expr, span } => eval_unary(EvalUnaryArgs {
            op,
            expr,
            env,
            span,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        }),
        HirExpr::Bound { op, expr, span } => eval_bound(EvalBoundArgs {
            op,
            expr,
            env,
            span,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        }),
        HirExpr::Binary { op, lhs, rhs, span } => eval_binary(EvalBinaryArgs {
            expr_id,
            op,
            lhs,
            rhs,
            env,
            close_mode,
            span,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        }),
        HirExpr::Disjunction {
            arms,
            has_defaults,
            span,
        } => {
            let arm_list: Vec<_> = state.hir.disjunction_arms(arms).to_vec();
            let mut branches = Vec::with_capacity(arm_list.len());
            for arm in arm_list {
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
                if cycle_detector.is_visiting_struct(vid) {
                    let bot = state.arena.alloc_val(
                        VertexValue::bottom(BottomKind::StructuralCycle, "structural cycle", span),
                        span,
                    );
                    branches.push((arm.is_default, bot));
                    continue;
                }
                materialize_regular_for_disjunction(MaterializeRegularForDisjunctionArgs {
                    id: vid,
                    depth: 0,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                });
                branches.push((arm.is_default, vid));
            }
            let norm = normalize_checked_disjunction(NormalizeCheckedDisjunctionArgs {
                branches,
                has_defaults,
                span,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            state.arena.alloc_val(norm, span)
        }
        HirExpr::PostfixOpen { expr, span } => {
            let inner = eval_expr_with_policies(EvalExprWithPoliciesArgs {
                expr_id: expr,
                env,
                close_mode: CloseMode::Open,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            let mut val = state.arena.vertex(inner).value.clone();
            closedness.apply_postfix_open(&mut val, &mut state.arena);
            let out_vid = state.arena.alloc_val(val, span);
            state.arena.vertex_mut(out_vid).postfix_opened = true;
            out_vid
        }
        HirExpr::PostfixOptional { expr, span } => {
            let inner = eval_expr_with_policies(EvalExprWithPoliciesArgs {
                expr_id: expr,
                env,
                close_mode,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            let mut val = state.arena.vertex(inner).value.clone();
            if let VertexValue::Bottom(ref mut b) = val
                && b.kind.is_incomplete()
            {
                b.optional_miss = true;
            }
            state.arena.alloc_val(val, span)
        }
        HirExpr::ValueAlias { alias, expr, span } => {
            let target_vid = state.arena.alloc_vertex(Vertex::new(span));
            let alias_env = state.arena.alloc_env(EnvFrame {
                kind: ScopeKind::ValueAlias,
                parent: Some(env),
                vertex: None,
                pkg_id: state.arena.env(env).pkg_id,
                eval_pkg: state.arena.env(env).eval_pkg,
                hir_struct: None,
                lets: SmallVec::new(),
                aliases: smallvec::smallvec![(alias.slot, SlotSource::Vertex(target_vid))],
                close_mode,
                closed_group: state.arena.env(env).closed_group,
            });
            state.arena.vertex_mut(target_vid).conjuncts.push(Conjunct {
                env: alias_env,
                source: ConjunctSource::Expr(expr),
                close_mode,
                span,
                caller_env: None,
            });
            eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
                id: target_vid,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            target_vid
        }
        HirExpr::Error(span) => state.arena.alloc_val(
            VertexValue::bottom(
                BottomKind::EvalError,
                "syntax/compile error expression",
                span,
            ),
            span,
        ),
    }
}

struct EvalRefArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, R, B, C, CD, DR>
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
    state: &'a0 mut EngineState<'a1, R>,
    unifier: &'a2 dyn Unifier,
    bound_checker: &'a3 B,
    closedness: &'a4 C,
    cycle_detector: &'a5 mut CD,
    default_resolver: &'a6 DR,
}

#[allow(clippy::too_many_arguments)]
fn eval_ref<R, B, C, CD, DR>(
    EvalRefArgs {
        reference,
        env,
        close_mode,
        span,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: EvalRefArgs<'_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) -> VertexId
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    match reference {
        ResolvedRef::Universe(UniverseSymbol::SelfValue) => {
            if let Some(v) = enclosing_value(env, &state.arena) {
                state.resolve_speculative(v)
            } else {
                state
                    .arena
                    .alloc_val(eval_universe(UniverseSymbol::SelfValue), span)
            }
        }
        ResolvedRef::Universe(sym) => {
            let vv = eval_universe(sym);
            state.arena.alloc_val(vv, span)
        }
        ResolvedRef::Import { import_id } => {
            let package = eval_import(EvalImportArgs {
                import_id,
                env,
                span,
                state,
            });
            if let VertexValue::Builtin(BuiltinTarget::CuePackage { root_vertex, .. }) = package {
                eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
                    id: root_vertex,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                });
                root_vertex
            } else {
                state.arena.alloc_val(package, span)
            }
        }
        ResolvedRef::Field { depth, label } => {
            let Some(target_env) = walk_env_depth(env, depth, &state.arena) else {
                return state.arena.alloc_val(
                    VertexValue::bottom(BottomKind::EvalError, "invalid scope depth", span),
                    span,
                );
            };
            let Some(struct_vid) = state.arena.env(target_env).vertex else {
                return state.arena.alloc_val(
                    VertexValue::bottom(
                        BottomKind::EvalError,
                        "missing struct vertex in scope",
                        span,
                    ),
                    span,
                );
            };
            let res = eval_struct_field_lookup(EvalStructFieldLookupArgs {
                struct_vertex: struct_vid,
                label,
                as_selector: false,
                span,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            let has_evaluating_field = match &state.arena.vertex(res).value {
                VertexValue::Struct(st) => st.fields.iter().any(|f| {
                    state.arena.vertex(f.value).state == EvalState::Evaluating
                        || state
                            .speculative_redirects
                            .iter()
                            .any(|&(from, _)| from == f.value)
                }),
                _ => false,
            };
            if label.is_definition()
                && state.arena.vertex(res).state == EvalState::Evaluated
                && !has_evaluating_field
                && matches!(state.arena.vertex(res).value, VertexValue::Struct(_))
            {
                if state.eval_depth > 1024
                    || state
                        .active_def_lookups
                        .iter()
                        .filter(|&&r| r == res)
                        .count()
                        >= 14
                {
                    return state.arena.alloc_val(
                        VertexValue::bottom(
                            BottomKind::StructuralCycle,
                            "structural evaluation depth exceeded",
                            span,
                        ),
                        span,
                    );
                }
                // Nested definitions are cached per source vertex too, once their enclosing
                // struct is fully evaluated (its fields can no longer change).
                let is_pkg_root = state.arena.env(target_env).kind == ScopeKind::PackageRoot
                    || state.arena.vertex(struct_vid).state == EvalState::Evaluated;
                let allow_sib = current_allow_siblings(target_env, state);
                let can_read_def = is_pkg_root
                    && (state.speculative_redirects.is_empty() || state.speculative_hits == 0)
                    && state.transient_cycles.is_empty()
                    && state.pending_cycle_checks.is_empty()
                    && !cycle_detector.is_visiting_struct(res)
                    && !cycle_detector.is_evaluating(res)
                    && !state.active_expand.contains(&res);
                let can_cache_def = can_read_def
                    && state.eval_delegations.is_empty()
                    && state.active_parent_groups.is_empty();
                let res_epoch = state.arena.vertex(res).epoch;
                if can_read_def
                    && let Some(cached) = state.cached_closed_def(
                        res,
                        if allow_sib {
                            AllowSiblings::Yes
                        } else {
                            AllowSiblings::No
                        },
                    )
                    && !cycle_detector.is_visiting_struct(cached)
                    && !cycle_detector.is_evaluating(cached)
                {
                    let pgroups = crate::engine::collect_parent_groups(env, state);
                    return crate::engine::attach_parent_groups_to_vertex(
                        AttachParentGroupsToVertexArgs {
                            vid: cached,
                            groups: &pgroups,
                            state,
                            span,
                        },
                    );
                }
                if !cycle_detector.is_visiting_struct(res) && !state.active_expand.contains(&res) {
                    materialize_vertex_with_policies(MaterializeVertexWithPoliciesArgs {
                        id: res,
                        depth: 1,
                        state,
                        unifier,
                        bound_checker,
                        closedness,
                        cycle_detector,
                        default_resolver,
                    });
                }
                let res_origins = state.arena.vertex(res).origin_structs.clone();
                let mut recipes = Vec::new();
                let mut extra = Vec::new();
                let cm = CloseMode::RecursiveClosed {
                    allow_embedding_siblings: allow_sib,
                };
                if try_unwrap_vertex_recipes(TryUnwrapVertexRecipesArgs {
                    vid: res,
                    close_mode: cm,
                    span,
                    recipes: &mut recipes,
                    extra_vals: &mut extra,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                }) {
                    let key = compute_recipes_conjunct_key(&recipes, &extra, state);
                    let conj_count = recipes.len() + extra.len();
                    let closed_v = state.arena.alloc_vertex(Vertex::new(span));
                    if let Err(cyc) = cycle_detector.enter_struct_path_with_key(
                        CycleDetectorEnterStructPathWithKeyArgs {
                            struct_vertex: closed_v,
                            origin_structs: &res_origins,
                            conjunct_count: conj_count,
                            conjunct_key: key,
                            span,
                        },
                    ) {
                        return state.arena.alloc_val(VertexValue::Bottom(cyc), span);
                    }
                    state.closed_def_origins.insert(closed_v, res);
                    state.active_def_lookups.push(res);
                    let caller_env = state.arena.vertex(res).conjuncts.first().map(|c| c.env);
                    state.eval_depth += 1;
                    crate::engine::eval_struct_recipes_with_caller_env(
                        EvalStructRecipesWithCallerEnvArgs {
                            target_vid: closed_v,
                            recipes: &recipes,
                            extra_struct_vals: &extra,
                            caller_env,
                            span,
                            state,
                            unifier,
                            bound_checker,
                            closedness,
                            cycle_detector,
                            default_resolver,
                        },
                    );
                    state.eval_depth -= 1;
                    state.active_def_lookups.pop();
                    cycle_detector.exit_struct_path();
                    if can_cache_def
                        && state.eval_delegations.is_empty()
                        && state.speculative_redirects.is_empty()
                        && state.transient_cycles.is_empty()
                        && state.pending_cycle_checks.is_empty()
                        && state.arena.vertex(closed_v).state == EvalState::Evaluated
                        && !matches!(state.arena.vertex(closed_v).value, VertexValue::Bottom(_))
                        && !has_hard_bottom_recursive(
                            &state.arena.vertex(closed_v).value,
                            &state.arena,
                        )
                    {
                        state.cache_closed_def(EngineStateCacheClosedDefArgs {
                            source: res,
                            allow_siblings: allow_sib,
                            epoch: res_epoch,
                            value: closed_v,
                        });
                    }
                    let pgroups = crate::engine::collect_parent_groups(env, state);
                    return crate::engine::attach_parent_groups_to_vertex(
                        AttachParentGroupsToVertexArgs {
                            vid: closed_v,
                            groups: &pgroups,
                            state,
                            span,
                        },
                    );
                }
            } else if label.is_definition()
                && state.arena.vertex(res).state == EvalState::Evaluated
                && let VertexValue::Disjunction(d) = state.arena.vertex(res).value.clone()
            {
                // Nested definitions are cached per source vertex too, once their enclosing
                // struct is fully evaluated (its fields can no longer change).
                let is_pkg_root = state.arena.env(target_env).kind == ScopeKind::PackageRoot
                    || state.arena.vertex(struct_vid).state == EvalState::Evaluated;
                let allow_sib = current_allow_siblings(target_env, state);
                let can_read_def = is_pkg_root
                    && (state.speculative_redirects.is_empty() || state.speculative_hits == 0)
                    && state.transient_cycles.is_empty()
                    && state.pending_cycle_checks.is_empty()
                    && !cycle_detector.is_visiting_struct(res)
                    && !cycle_detector.is_evaluating(res)
                    && !state.active_expand.contains(&res);
                let can_cache_def = can_read_def
                    && state.eval_delegations.is_empty()
                    && state.active_parent_groups.is_empty();
                let res_epoch = state.arena.vertex(res).epoch;
                if can_read_def
                    && let Some(cached) = state.cached_closed_def(
                        res,
                        if allow_sib {
                            AllowSiblings::Yes
                        } else {
                            AllowSiblings::No
                        },
                    )
                    && !cycle_detector.is_visiting_struct(cached)
                    && !cycle_detector.is_evaluating(cached)
                {
                    let pgroups = crate::engine::collect_parent_groups(env, state);
                    return crate::engine::attach_parent_groups_to_vertex(
                        AttachParentGroupsToVertexArgs {
                            vid: cached,
                            groups: &pgroups,
                            state,
                            span,
                        },
                    );
                }
                let cm = CloseMode::RecursiveClosed {
                    allow_embedding_siblings: allow_sib,
                };
                let mut closed_branches = Vec::with_capacity(d.variants.len());
                let mut changed = false;
                for b in &d.variants {
                    let b_v = state.arena.vertex(b.vertex);
                    if let VertexValue::Struct(st) = &b_v.value
                        && !st.has_ellipsis
                        && st.closed_sets.is_empty()
                        && b_v.is_explicit_unify
                    {
                        let mut value = b_v.value.clone();
                        closedness.apply_close(&mut value, &state.arena, span);
                        let cv = state.arena.alloc_val(value, span);
                        closed_branches.push((b.is_default, cv));
                        changed = true;
                        continue;
                    }
                    let is_plain_open_lit = matches!(
                        &b_v.value,
                        VertexValue::Struct(b_st)
                            if !b_st.is_closed
                                && b_st.closed_sets.is_empty()
                                && b_st.fields.iter().all(|f| !f.label.is_hidden())
                    ) && b_v.conjuncts.len() == 1
                        && matches!(
                            b_v.conjuncts[0].source,
                            ConjunctSource::Struct(_)
                                | ConjunctSource::Expr(_) if {
                                    let opt_sid = match b_v.conjuncts[0].source {
                                        ConjunctSource::Struct(sid) => Some(sid),
                                        ConjunctSource::Expr(eid) => match state.hir.expr(eid) {
                                            HirExpr::Struct { struct_id, .. } => Some(*struct_id),
                                            _ => None,
                                        },
                                        _ => None,
                                    };
                                    opt_sid.is_some_and(|sid| {
                                        let hs = state.hir.hir_struct(sid);
                                        hs.embeddings.is_empty()
                                            && hs.comprehensions.is_empty()
                                            && hs.patterns.is_empty()
                                            && !hs.has_ellipsis
                                    })
                                }
                        );
                    if is_plain_open_lit {
                        let mut recipes = Vec::new();
                        let mut extra = Vec::new();
                        if try_unwrap_vertex_recipes(TryUnwrapVertexRecipesArgs {
                            vid: b.vertex,
                            close_mode: cm,
                            span,
                            recipes: &mut recipes,
                            extra_vals: &mut extra,
                            state,
                            unifier,
                            bound_checker,
                            closedness,
                            cycle_detector,
                            default_resolver,
                        }) {
                            let cv = state.arena.alloc_vertex(Vertex::new(span));
                            let caller_env = state
                                .arena
                                .vertex(b.vertex)
                                .conjuncts
                                .first()
                                .map(|c| c.env);
                            crate::engine::eval_struct_recipes_with_caller_env(
                                EvalStructRecipesWithCallerEnvArgs {
                                    target_vid: cv,
                                    recipes: &recipes,
                                    extra_struct_vals: &extra,
                                    caller_env,
                                    span,
                                    state,
                                    unifier,
                                    bound_checker,
                                    closedness,
                                    cycle_detector,
                                    default_resolver,
                                },
                            );
                            closed_branches.push((b.is_default, cv));
                            changed = true;
                            continue;
                        }
                    }
                    closed_branches.push((b.is_default, b.vertex));
                }
                if changed {
                    let norm = default_resolver.normalize_disjunction_with_interner(
                        DefaultResolverNormalizeDisjunctionWithInternerArgs {
                            branches: closed_branches,
                            is_marked_disjunction: d.has_marked_default,
                            arena: &mut state.arena,
                            interner: state.hir.interner(),
                            span,
                        },
                    );
                    let out_vid = state.arena.alloc_val(norm, span);
                    if can_cache_def
                        && state.eval_delegations.is_empty()
                        && state.speculative_redirects.is_empty()
                        && state.transient_cycles.is_empty()
                        && state.pending_cycle_checks.is_empty()
                        && !matches!(state.arena.vertex(out_vid).value, VertexValue::Bottom(_))
                    {
                        state.cache_closed_def(EngineStateCacheClosedDefArgs {
                            source: res,
                            allow_siblings: allow_sib,
                            epoch: res_epoch,
                            value: out_vid,
                        });
                    }
                    let pgroups = crate::engine::collect_parent_groups(env, state);
                    return crate::engine::attach_parent_groups_to_vertex(
                        AttachParentGroupsToVertexArgs {
                            vid: out_vid,
                            groups: &pgroups,
                            state,
                            span,
                        },
                    );
                }
            }
            let _ = close_mode;
            res
        }
        ResolvedRef::Let { depth, slot } => {
            let Some(target_env) = walk_env_depth(env, depth, &state.arena) else {
                return state.arena.alloc_val(
                    VertexValue::bottom(BottomKind::EvalError, "invalid let scope depth", span),
                    span,
                );
            };
            lookup_let_slot(LookupLetSlotArgs {
                env: target_env,
                slot,
                span,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            })
        }
        ResolvedRef::Alias { depth, slot } => {
            let Some(target_env) = walk_env_depth(env, depth, &state.arena) else {
                return state.arena.alloc_val(
                    VertexValue::bottom(BottomKind::EvalError, "invalid alias scope depth", span),
                    span,
                );
            };
            lookup_alias_slot(LookupAliasSlotArgs {
                env: target_env,
                slot,
                span,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            })
        }
    }
}

struct EvalStructFieldLookupArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    struct_vertex: VertexId,
    label: LabelId,
    as_selector: bool,
    span: Span,
    state: &'a0 mut EngineState<'a1, R>,
    unifier: &'a2 dyn Unifier,
    bound_checker: &'a3 B,
    closedness: &'a4 C,
    cycle_detector: &'a5 mut CD,
    default_resolver: &'a6 DR,
}

#[allow(clippy::too_many_arguments)]
fn eval_struct_field_lookup<R, B, C, CD, DR>(
    EvalStructFieldLookupArgs {
        struct_vertex,
        label,
        as_selector,
        span,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: EvalStructFieldLookupArgs<'_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) -> VertexId
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    enum FieldLookupPlan {
        Bottom(BottomPayload),
        StructHit { is_optional: bool, value: VertexId },
        StructMiss { is_eval_err: bool },
        DisjunctionDefault(VertexId),
        DisjunctionAmbig,
        StdlibPkg(String),
        CuePkg(VertexId),
        IncompleteOther,
        ConflictOther(&'static str),
    }

    let struct_vertex = state.resolve_speculative(struct_vertex);
    if state.arena.vertex(struct_vertex).state == EvalState::Unstarted {
        eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
            id: struct_vertex,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        });
    } else if state.arena.vertex(struct_vertex).state == EvalState::Evaluating {
        return state.arena.alloc_val(
            VertexValue::bottom(BottomKind::Cycle, "reference cycle detected", span),
            span,
        );
    }

    let plan = match &state.arena.vertex(struct_vertex).value {
        VertexValue::Bottom(b) => FieldLookupPlan::Bottom(b.clone()),
        VertexValue::Struct(st) => {
            if let Some(slot) = st.get_field(label) {
                FieldLookupPlan::StructHit {
                    is_optional: slot.constraint == FieldConstraint::Optional,
                    value: slot.value,
                }
            } else {
                // A package has all its members once it is evaluated, so a
                // definition it does not declare is as wrong as a field.
                let is_package = state
                    .packages
                    .iter()
                    .any(|package| package.root_vertex == struct_vertex);
                let is_eval_err = as_selector
                    && (!label.is_definition() || st.is_closed || is_package)
                    && !st.has_ellipsis
                    && st.patterns.is_empty()
                    && state.arena.vertex(struct_vertex).state == EvalState::Evaluated;
                FieldLookupPlan::StructMiss { is_eval_err }
            }
        }
        VertexValue::Disjunction(disj) => {
            if let Some(dv) = default_resolver.default_vertex(disj) {
                FieldLookupPlan::DisjunctionDefault(dv)
            } else {
                FieldLookupPlan::DisjunctionAmbig
            }
        }
        VertexValue::Builtin(BuiltinTarget::StdlibPkg { import_path }) => {
            FieldLookupPlan::StdlibPkg(import_path.clone())
        }
        VertexValue::Builtin(BuiltinTarget::CuePackage { root_vertex, .. }) => {
            FieldLookupPlan::CuePkg(*root_vertex)
        }
        other if is_incomplete_value(other) => FieldLookupPlan::IncompleteOther,
        other => FieldLookupPlan::ConflictOther(kind_label(other)),
    };

    match plan {
        FieldLookupPlan::Bottom(b) => state.arena.alloc_val(VertexValue::Bottom(b), span),
        FieldLookupPlan::StructHit { is_optional, value } => {
            if is_optional {
                let name = state.hir.label(label);
                return state.arena.alloc_val(
                    VertexValue::Bottom(BottomPayload::optional_miss(
                        format!("optional field '{name}' is not present"),
                        span,
                    )),
                    span,
                );
            }
            let child = state.resolve_speculative(value);
            let def_origin = state.closed_def_origins.get(&struct_vertex).copied();
            if let Some(res_def) = def_origin {
                state.active_def_lookups.push(res_def);
            }
            eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
                id: child,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            if def_origin.is_some() {
                state.active_def_lookups.pop();
            }
            child
        }
        FieldLookupPlan::StructMiss { is_eval_err } => {
            if state.arena.vertex(struct_vertex).state == EvalState::StructExpanding
                && cycle_detector.is_evaluating(struct_vertex)
            {
                return state.arena.alloc_val(
                    VertexValue::bottom(BottomKind::Cycle, "reference cycle detected", span),
                    span,
                );
            }
            let name = state.hir.label(label);
            let msg = if as_selector {
                format!("undefined field '{name}'")
            } else {
                format!("reference '{name}' not found")
            };
            let mut payload = BottomPayload::optional_miss(msg, span);
            if is_eval_err {
                payload.kind = BottomKind::EvalError;
            }
            state.arena.alloc_val(VertexValue::Bottom(payload), span)
        }
        FieldLookupPlan::DisjunctionDefault(dv) => {
            eval_struct_field_lookup(EvalStructFieldLookupArgs {
                struct_vertex: dv,
                label,
                as_selector,
                span,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            })
        }
        FieldLookupPlan::DisjunctionAmbig => {
            let name = state.hir.label(label);
            state.arena.alloc_val(
                VertexValue::bottom(
                    BottomKind::Incomplete,
                    format!("cannot select '{name}' on ambiguous disjunction"),
                    span,
                ),
                span,
            )
        }
        FieldLookupPlan::StdlibPkg(import_path) => {
            let sym_name = state.hir.label(label).to_string();
            match state.stdlib.lookup(&import_path, &sym_name) {
                Some(StdlibMember::Constant(mv)) => {
                    let vv = materialized_to_vertex_value(MaterializedToVertexValueArgs {
                        mv: mv.clone(),
                        arena: &mut state.arena,
                        interner: state.hir.interner_mut(),
                        span,
                    });
                    state.arena.alloc_val(vv, span)
                }
                Some(StdlibMember::Builtin(b)) => {
                    let b_arc = Arc::clone(b);
                    state
                        .arena
                        .alloc_val(VertexValue::Builtin(BuiltinTarget::StdlibFn(b_arc)), span)
                }
                None => state.arena.alloc_val(
                    VertexValue::bottom(
                        BottomKind::EvalError,
                        format!("undefined symbol '{sym_name}' in package '{import_path}'"),
                        span,
                    ),
                    span,
                ),
            }
        }
        FieldLookupPlan::CuePkg(root_vertex) => {
            eval_struct_field_lookup(EvalStructFieldLookupArgs {
                struct_vertex: root_vertex,
                label,
                as_selector: true,
                span,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            })
        }
        FieldLookupPlan::IncompleteOther => {
            let name = state.hir.label(label);
            state.arena.alloc_val(
                VertexValue::Bottom(BottomPayload::optional_miss(
                    format!("cannot select '{name}' on incomplete value"),
                    span,
                )),
                span,
            )
        }
        FieldLookupPlan::ConflictOther(kind_str) => {
            let name = state.hir.label(label);
            state.arena.alloc_val(
                VertexValue::bottom(
                    BottomKind::Conflict,
                    format!("cannot select '{name}' on {kind_str}"),
                    span,
                ),
                span,
            )
        }
    }
}

struct EvalInterpolateArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    is_bytes: bool,
    parts: rscue_core::IdxRange<rscue_hir::HirInterpPartId>,
    env: EnvId,
    span: Span,
    state: &'a0 mut EngineState<'a1, R>,
    unifier: &'a2 dyn Unifier,
    bound_checker: &'a3 B,
    closedness: &'a4 C,
    cycle_detector: &'a5 mut CD,
    default_resolver: &'a6 DR,
}

#[allow(clippy::too_many_arguments)]
fn eval_interpolate<R, B, C, CD, DR>(
    EvalInterpolateArgs {
        is_bytes,
        parts,
        env,
        span,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: EvalInterpolateArgs<'_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) -> VertexId
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    let part_list: SmallVec<[_; 8]> = state.hir.interp_parts(parts).iter().copied().collect();
    if is_bytes {
        let mut buf: Vec<u8> = Vec::new();
        for p in part_list {
            match p {
                HirInterpPart::Bytes { value, .. } => {
                    buf.extend_from_slice(state.hir.bytes(value));
                }
                HirInterpPart::Str { value, .. } => {
                    buf.extend_from_slice(state.hir.str(value).as_bytes());
                }
                HirInterpPart::Expr { expr, span: pspan } => {
                    let vid = eval_expr_with_policies(EvalExprWithPoliciesArgs {
                        expr_id: expr,
                        env,
                        close_mode: CloseMode::Open,
                        state,
                        unifier,
                        bound_checker,
                        closedness,
                        cycle_detector,
                        default_resolver,
                    });
                    let val = unwrap_default_val(&state.arena.vertex(vid).value, &state.arena);
                    match val {
                        VertexValue::Bottom(b) => {
                            return state.arena.alloc_val(VertexValue::Bottom(b.clone()), pspan);
                        }
                        VertexValue::Bytes {
                            concrete: Some(b), ..
                        } => buf.extend_from_slice(b),
                        VertexValue::String {
                            concrete: Some(s), ..
                        } => buf.extend_from_slice(s.as_bytes()),
                        VertexValue::Int {
                            concrete: Some(i), ..
                        } => buf.extend_from_slice(i.to_string().as_bytes()),
                        VertexValue::Float {
                            concrete: Some(f), ..
                        } => buf.extend_from_slice(f.to_string().as_bytes()),
                        VertexValue::Bool(Some(b)) => {
                            buf.extend_from_slice(if *b { b"true" } else { b"false" });
                        }
                        other if is_incomplete_value(other) => {
                            return state.arena.alloc_val(
                                VertexValue::bottom(
                                    BottomKind::Incomplete,
                                    "incomplete interpolation argument",
                                    pspan,
                                ),
                                pspan,
                            );
                        }
                        other => {
                            return state.arena.alloc_val(
                                VertexValue::bottom(
                                    BottomKind::EvalError,
                                    format!(
                                        "invalid interpolation: cannot use {} as (bool|string|bytes|number)",
                                        kind_label(other)
                                    ),
                                    pspan,
                                ),
                                pspan,
                            );
                        }
                    }
                }
            }
        }
        state.arena.alloc_val(VertexValue::bytes(buf), span)
    } else {
        let mut buf = String::new();
        let mut first_incomplete: Option<(BottomPayload, Span)> = None;
        for p in part_list {
            match p {
                HirInterpPart::Str { value, .. } => buf.push_str(state.hir.str(value)),
                HirInterpPart::Bytes { value, .. } => {
                    push_valid_utf8_or_replacement(&mut buf, state.hir.bytes(value));
                }
                HirInterpPart::Expr { expr, span: pspan } => {
                    let vid = eval_expr_with_policies(EvalExprWithPoliciesArgs {
                        expr_id: expr,
                        env,
                        close_mode: CloseMode::Open,
                        state,
                        unifier,
                        bound_checker,
                        closedness,
                        cycle_detector,
                        default_resolver,
                    });
                    let mut val = unwrap_default_val(&state.arena.vertex(vid).value, &state.arena);
                    while let VertexValue::Struct(st) = val {
                        if let Some(sc) = &st.embedded_scalar {
                            val = unwrap_default_val(sc, &state.arena);
                        } else {
                            break;
                        }
                    }
                    match val {
                        VertexValue::Bottom(b) if !b.kind.is_incomplete() => {
                            return state.arena.alloc_val(VertexValue::Bottom(b.clone()), pspan);
                        }
                        VertexValue::Bottom(b) => {
                            if first_incomplete.is_none() {
                                first_incomplete = Some((b.clone(), pspan));
                            }
                        }
                        VertexValue::String {
                            concrete: Some(s), ..
                        } => buf.push_str(s),
                        VertexValue::Bytes {
                            concrete: Some(b), ..
                        } => push_valid_utf8_or_replacement(&mut buf, b),
                        VertexValue::Int {
                            concrete: Some(i), ..
                        } => buf.push_str(&i.to_string()),
                        VertexValue::Float {
                            concrete: Some(f), ..
                        } => buf.push_str(&format_cue_float_interp(f)),
                        VertexValue::Bool(Some(b)) => {
                            buf.push_str(if *b { "true" } else { "false" });
                        }
                        other if is_incomplete_value(other) => {
                            if first_incomplete.is_none() {
                                first_incomplete = Some((
                                    BottomPayload::new(
                                        BottomKind::Incomplete,
                                        "incomplete interpolation argument",
                                        pspan,
                                    ),
                                    pspan,
                                ));
                            }
                        }
                        other => {
                            return state.arena.alloc_val(
                                VertexValue::bottom(
                                    BottomKind::EvalError,
                                    format!(
                                        "invalid interpolation: cannot use {} as (bool|string|bytes|number)",
                                        kind_label(other)
                                    ),
                                    pspan,
                                ),
                                pspan,
                            );
                        }
                    }
                }
            }
        }
        if let Some((b, pspan)) = first_incomplete {
            return state.arena.alloc_val(VertexValue::Bottom(b), pspan);
        }
        state.arena.alloc_val(VertexValue::string(buf), span)
    }
}

fn push_valid_utf8_or_replacement(out: &mut String, bytes: &[u8]) {
    let mut prev_invalid = false;
    for chunk in bytes.utf8_chunks() {
        if !chunk.valid().is_empty() {
            out.push_str(chunk.valid());
            prev_invalid = false;
        }
        if !chunk.invalid().is_empty() && !prev_invalid {
            out.push('\u{FFFD}');
            prev_invalid = true;
        }
    }
}

fn format_cue_float_interp(f: &rscue_core::CueFloat) -> String {
    let (mant, scale) = f.as_bigdecimal().as_bigint_and_exponent();
    if scale < 0 {
        let neg = mant.sign() == num_bigint::Sign::Minus;
        let digits = mant.magnitude().to_string();
        let exp = (-scale) + i64::try_from(digits.len()).unwrap_or(i64::MAX) - 1;
        let mut s = if neg { "-".to_string() } else { String::new() };
        let mut chars = digits.chars();
        if let Some(first) = chars.next() {
            s.push(first);
        }
        let rest: String = chars.collect();
        if !rest.is_empty() {
            s.push('.');
            s.push_str(&rest);
        }
        let _ = write!(s, "E+{exp}");
        s
    } else {
        f.to_string()
    }
}

struct EvalListArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    elems: rscue_core::IdxRange<rscue_hir::HirExprItemId>,
    ellipsis: Option<rscue_hir::HirListEllipsis>,
    env: EnvId,
    close_mode: CloseMode,
    span: Span,
    state: &'a0 mut EngineState<'a1, R>,
    unifier: &'a2 dyn Unifier,
    bound_checker: &'a3 B,
    closedness: &'a4 C,
    cycle_detector: &'a5 mut CD,
    default_resolver: &'a6 DR,
}

#[allow(clippy::too_many_arguments)]
fn eval_list<R, B, C, CD, DR>(
    EvalListArgs {
        elems,
        ellipsis,
        env,
        close_mode,
        span,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: EvalListArgs<'_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) -> VertexId
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    // Only self needs a list frame. Ordinary references still count
    // lexical scopes as they did during name resolution.
    let env = if state.hir.uses_self() {
        let parent = state.arena.env(env);
        state.arena.alloc_env(EnvFrame {
            kind: ScopeKind::List,
            parent: Some(env),
            vertex: None,
            pkg_id: parent.pkg_id,
            eval_pkg: parent.eval_pkg,
            hir_struct: None,
            lets: SmallVec::new(),
            aliases: SmallVec::new(),
            close_mode,
            closed_group: parent.closed_group,
        })
    } else {
        env
    };
    let elem_exprs: Vec<_> = state.hir.expr_list(elems).to_vec();
    let mut out_elems: Vec<VertexId> = Vec::with_capacity(elem_exprs.len());
    for eid in elem_exprs {
        if let HirExpr::Comprehension { comp_id, .. } = state.hir.expr(eid).clone() {
            match expand_comprehension_raw(ExpandComprehensionRawArgs {
                comp_id,
                env,
                close_mode,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            }) {
                // Install every element before reading its children. A guard
                // in one iteration can refer back to the previous element.
                Ok(yields) => {
                    for item in yields {
                        let vid = match item {
                            CompYield::HirStruct {
                                struct_id,
                                env,
                                close_mode,
                            } => state.arena.alloc_conjunct(Conjunct {
                                env,
                                source: ConjunctSource::Struct(struct_id),
                                close_mode,
                                span: state.hir.hir_struct(struct_id).span,
                                caller_env: None,
                            }),
                            CompYield::Vertex(v) => v,
                        };
                        out_elems.push(vid);
                    }
                }
                Err(b) => return state.arena.alloc_val(VertexValue::Bottom(b), span),
            }
        } else {
            let item_vid = state.arena.alloc_conjunct(Conjunct {
                env,
                source: ConjunctSource::Expr(eid),
                close_mode: close_mode.child_mode(),
                span: state.hir.expr(eid).span(),
                caller_env: None,
            });
            out_elems.push(item_vid);
        }
    }

    let (is_open, open_elem) = if let Some(ell) = ellipsis {
        let oe = match ell.ty {
            Some(ty_expr) => state.arena.alloc_conjunct(Conjunct {
                env,
                source: ConjunctSource::Expr(ty_expr),
                close_mode: close_mode.child_mode(),
                span: ell.span,
                caller_env: None,
            }),
            None => state.arena.alloc_val(VertexValue::Top, ell.span),
        };
        (true, Some(oe))
    } else {
        (false, None)
    };

    let list = state.arena.alloc_val(
        VertexValue::list_val(ListData {
            elems: out_elems,
            is_open,
            open_elem,
            validators: SmallVec::new(),
        }),
        span,
    );
    if state.arena.env(env).kind == ScopeKind::List {
        state.arena.env_mut(env).vertex = Some(list);
    }
    list
}

struct EvalIndexArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    base: HirExprId,
    index: HirExprId,
    env: EnvId,
    span: Span,
    state: &'a0 mut EngineState<'a1, R>,
    unifier: &'a2 dyn Unifier,
    bound_checker: &'a3 B,
    closedness: &'a4 C,
    cycle_detector: &'a5 mut CD,
    default_resolver: &'a6 DR,
}

#[allow(clippy::too_many_arguments)]
fn eval_index<R, B, C, CD, DR>(
    EvalIndexArgs {
        base,
        index,
        env,
        span,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: EvalIndexArgs<'_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) -> VertexId
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    let base_raw = eval_expr_with_policies(EvalExprWithPoliciesArgs {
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
    let base_vid = state.resolve_speculative(base_raw);
    let idx_vid = eval_expr_with_policies(EvalExprWithPoliciesArgs {
        expr_id: index,
        env,
        close_mode: CloseMode::Open,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    });

    let bval = unwrap_default_val(&state.arena.vertex(base_vid).value, &state.arena).clone();
    let ival = unwrap_default_val(&state.arena.vertex(idx_vid).value, &state.arena).clone();

    if let VertexValue::Bottom(b) = bval {
        return state.arena.alloc_val(VertexValue::Bottom(b), span);
    }
    if let VertexValue::Bottom(b) = ival {
        return state.arena.alloc_val(VertexValue::Bottom(b), span);
    }

    match bval {
        VertexValue::Struct(st) => {
            let VertexValue::String {
                concrete: Some(key),
                ..
            } = ival
            else {
                return if is_incomplete_value(&ival) {
                    state.arena.alloc_val(
                        VertexValue::bottom(
                            BottomKind::Incomplete,
                            "incomplete struct index",
                            span,
                        ),
                        span,
                    )
                } else {
                    state.arena.alloc_val(
                        VertexValue::bottom(
                            BottomKind::EvalError,
                            format!("invalid struct index of type {}", kind_label(&ival)),
                            span,
                        ),
                        span,
                    )
                };
            };
            let label = state
                .hir
                .interner_mut()
                .intern_label(&key, LabelKind::Regular, None);
            if let Some(slot) = st.get_field(label) {
                if slot.constraint == FieldConstraint::Optional {
                    return state.arena.alloc_val(
                        VertexValue::Bottom(BottomPayload::optional_miss(
                            format!("optional field '{key}' is not present"),
                            span,
                        )),
                        span,
                    );
                }
                let child = state.resolve_speculative(slot.value);
                let def_origin = state.closed_def_origins.get(&base_vid).copied();
                if let Some(res_def) = def_origin {
                    state.active_def_lookups.push(res_def);
                }
                eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
                    id: child,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                });
                if def_origin.is_some() {
                    state.active_def_lookups.pop();
                }
                return child;
            }
            state.arena.alloc_val(
                VertexValue::Bottom(BottomPayload::optional_miss(
                    format!("undefined field '{key}'"),
                    span,
                )),
                span,
            )
        }
        VertexValue::List(list) => {
            let VertexValue::Int {
                concrete: Some(idx_int),
                ..
            } = ival
            else {
                return if is_incomplete_value(&ival) {
                    state.arena.alloc_val(
                        VertexValue::bottom(BottomKind::Incomplete, "incomplete list index", span),
                        span,
                    )
                } else {
                    state.arena.alloc_val(
                        VertexValue::bottom(
                            BottomKind::EvalError,
                            format!("invalid list index of type {}", kind_label(&ival)),
                            span,
                        ),
                        span,
                    )
                };
            };
            let Some(i) = idx_int.to_i64() else {
                return state.arena.alloc_val(
                    VertexValue::bottom(BottomKind::EvalError, "list index overflow", span),
                    span,
                );
            };
            if i < 0 {
                return state.arena.alloc_val(
                    VertexValue::bottom(
                        BottomKind::EvalError,
                        format!("invalid negative index {i}"),
                        span,
                    ),
                    span,
                );
            }
            let uidx = usize::try_from(i).unwrap_or(0);
            if let Some(&elem) = list.elems.get(uidx) {
                let elem = state.resolve_speculative(elem);
                eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
                    id: elem,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                });
                return elem;
            }
            if list.is_open {
                return state.arena.alloc_val(
                    VertexValue::bottom(
                        BottomKind::Incomplete,
                        format!("index {uidx} out of open list fixed prefix"),
                        span,
                    ),
                    span,
                );
            }
            state.arena.alloc_val(
                VertexValue::bottom(
                    BottomKind::EvalError,
                    format!("index {uidx} out of range [0..{})", list.elems.len()),
                    span,
                ),
                span,
            )
        }
        other if is_incomplete_value(&other) => state.arena.alloc_val(
            VertexValue::bottom(BottomKind::Incomplete, "incomplete index base", span),
            span,
        ),
        other => state.arena.alloc_val(
            VertexValue::bottom(
                BottomKind::EvalError,
                format!("cannot index value of type {}", kind_label(&other)),
                span,
            ),
            span,
        ),
    }
}

struct EvalSliceArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    base: HirExprId,
    low: Option<HirExprId>,
    high: Option<HirExprId>,
    env: EnvId,
    span: Span,
    state: &'a0 mut EngineState<'a1, R>,
    unifier: &'a2 dyn Unifier,
    bound_checker: &'a3 B,
    closedness: &'a4 C,
    cycle_detector: &'a5 mut CD,
    default_resolver: &'a6 DR,
}

#[allow(clippy::too_many_arguments)]
fn eval_slice<R, B, C, CD, DR>(
    EvalSliceArgs {
        base,
        low,
        high,
        env,
        span,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: EvalSliceArgs<'_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) -> VertexId
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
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
    let bval = unwrap_default_val(&state.arena.vertex(base_vid).value, &state.arena).clone();
    let VertexValue::List(list) = bval else {
        return state.arena.alloc_val(
            VertexValue::bottom(BottomKind::EvalError, "slice requires list operand", span),
            span,
        );
    };

    let lo = match low {
        Some(le) => {
            let lv = eval_expr_with_policies(EvalExprWithPoliciesArgs {
                expr_id: le,
                env,
                close_mode: CloseMode::Open,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            match unwrap_default_val(&state.arena.vertex(lv).value, &state.arena) {
                VertexValue::Int {
                    concrete: Some(i), ..
                } => i.to_i64().unwrap_or(-1),
                VertexValue::Bottom(b)
                    if matches!(
                        b.kind,
                        BottomKind::Cycle | BottomKind::Incomplete | BottomKind::StructuralCycle
                    ) =>
                {
                    return state.arena.alloc_val(VertexValue::Bottom(b.clone()), span);
                }
                _ => {
                    return state.arena.alloc_val(
                        VertexValue::bottom(BottomKind::EvalError, "invalid slice low bound", span),
                        span,
                    );
                }
            }
        }
        None => 0,
    };

    let hi = if let Some(he) = high {
        let hv = eval_expr_with_policies(EvalExprWithPoliciesArgs {
            expr_id: he,
            env,
            close_mode: CloseMode::Open,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        });
        match unwrap_default_val(&state.arena.vertex(hv).value, &state.arena) {
            VertexValue::Int {
                concrete: Some(i), ..
            } => i.to_i64().unwrap_or(-1),
            VertexValue::Bottom(b)
                if matches!(
                    b.kind,
                    BottomKind::Cycle | BottomKind::Incomplete | BottomKind::StructuralCycle
                ) =>
            {
                return state.arena.alloc_val(VertexValue::Bottom(b.clone()), span);
            }
            _ => {
                return state.arena.alloc_val(
                    VertexValue::bottom(BottomKind::EvalError, "invalid slice high bound", span),
                    span,
                );
            }
        }
    } else {
        if list.is_open {
            return state.arena.alloc_val(
                VertexValue::bottom(
                    BottomKind::Incomplete,
                    "cannot omit high bound on open list",
                    span,
                ),
                span,
            );
        }
        i64::try_from(list.elems.len()).unwrap_or(i64::MAX)
    };

    if lo < 0 || hi < lo || usize::try_from(hi).unwrap_or(0) > list.elems.len() {
        return state.arena.alloc_val(
            VertexValue::bottom(
                BottomKind::EvalError,
                format!("slice bounds [{lo}:{hi}] out of range"),
                span,
            ),
            span,
        );
    }

    let sliced =
        list.elems[usize::try_from(lo).unwrap_or(0)..usize::try_from(hi).unwrap_or(0)].to_vec();
    state.arena.alloc_val(
        VertexValue::list_val(ListData {
            elems: sliced,
            is_open: false,
            open_elem: None,
            validators: SmallVec::new(),
        }),
        span,
    )
}

struct EvalCallArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    func: HirExprId,
    args: rscue_core::IdxRange<rscue_hir::HirExprItemId>,
    env: EnvId,
    span: Span,
    state: &'a0 mut EngineState<'a1, R>,
    unifier: &'a2 dyn Unifier,
    bound_checker: &'a3 B,
    closedness: &'a4 C,
    cycle_detector: &'a5 mut CD,
    default_resolver: &'a6 DR,
}

#[allow(clippy::too_many_arguments)]
fn eval_call<R, B, C, CD, DR>(
    EvalCallArgs {
        func,
        args,
        env,
        span,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: EvalCallArgs<'_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) -> VertexId
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    let func_vid = eval_expr_with_policies(EvalExprWithPoliciesArgs {
        expr_id: func,
        env,
        close_mode: CloseMode::Open,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    });
    let func_val = state.arena.vertex(func_vid).value.clone();
    let arg_exprs: SmallVec<[HirExprId; 4]> = state.hir.expr_list(args).iter().copied().collect();
    let mut arg_vids: SmallVec<[VertexId; 4]> = SmallVec::with_capacity(arg_exprs.len());
    for ae in arg_exprs {
        let av = eval_expr_with_policies(EvalExprWithPoliciesArgs {
            expr_id: ae,
            env,
            close_mode: CloseMode::Open,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        });
        arg_vids.push(av);
    }

    match func_val {
        VertexValue::Bottom(b) => state.arena.alloc_val(VertexValue::Bottom(b), span),
        VertexValue::Builtin(BuiltinTarget::UniverseFn(sym)) => {
            eval_universe_call(EvalUniverseCallArgs {
                sym,
                arg_vids: &arg_vids,
                span,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            })
        }
        VertexValue::Builtin(BuiltinTarget::StdlibFn(builtin)) => {
            let qname = builtin.name();
            if matches!(qname, "list.Sort" | "list.SortStable" | "list.IsSorted")
                && arg_vids.len() == 2
                && !has_builtin_cmp_attr(&state.arena.vertex(arg_vids[1]).value)
            {
                return eval_custom_list_sort(EvalCustomListSortArgs {
                    is_check_only: qname == "list.IsSorted",
                    list_vid: arg_vids[0],
                    cmp_vid: arg_vids[1],
                    span,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                });
            }

            // Only a builtin that reads its argument as a schema looks at the
            // optional fields; any other receives them unevaluated, as a list
            // of definitions with `x?: int & >0` is passed on by `list.Concat`.
            let reads_a_schema = matches!(
                qname,
                "encoding/json.Validate"
                    | "encoding/json.ValidatePartial"
                    | "encoding/yaml.Validate"
                    | "encoding/yaml.ValidatePartial"
                    | "list.MatchN"
            );
            for &av in &arg_vids {
                let args = MaterializeVertexWithPoliciesArgs {
                    id: av,
                    depth: 0,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                };
                if reads_a_schema {
                    materialize_with_optional_fields(args);
                } else {
                    materialize_vertex_with_policies(args);
                }
            }

            let call_res = {
                let views: SmallVec<[ArenaView<'_>; 4]> = arg_vids
                    .iter()
                    .map(|&av| ArenaView::from_vertex(av, &state.arena, state.hir.interner()))
                    .collect();
                let refs: SmallVec<[&dyn rscue_core::ValueView; 4]> = views
                    .iter()
                    .map(|v| v as &dyn rscue_core::ValueView)
                    .collect();
                builtin.call(&refs)
            };

            match call_res {
                Ok(mv) => {
                    let vv = materialized_to_vertex_value(MaterializedToVertexValueArgs {
                        mv,
                        arena: &mut state.arena,
                        interner: state.hir.interner_mut(),
                        span,
                    });
                    state.arena.alloc_val(vv, span)
                }
                Err(e) => {
                    let _ = builtin.mode() == BuiltinMode::Validator;
                    state
                        .arena
                        .alloc_val(VertexValue::bottom(e.kind, e.message, span), span)
                }
            }
        }
        other => state.arena.alloc_val(
            VertexValue::bottom(
                BottomKind::EvalError,
                format!("cannot call non-function of type {}", kind_label(&other)),
                span,
            ),
            span,
        ),
    }
}

fn has_builtin_cmp_attr(val: &VertexValue) -> bool {
    if let VertexValue::Struct(st) = val {
        st.attrs.iter().any(|a| a.name == "rscue_cmp")
    } else {
        false
    }
}

struct EvalCustomListSortArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    is_check_only: bool,
    list_vid: VertexId,
    cmp_vid: VertexId,
    span: Span,
    state: &'a0 mut EngineState<'a1, R>,
    unifier: &'a2 dyn Unifier,
    bound_checker: &'a3 B,
    closedness: &'a4 C,
    cycle_detector: &'a5 mut CD,
    default_resolver: &'a6 DR,
}

#[allow(clippy::too_many_arguments)]
fn eval_custom_list_sort<R, B, C, CD, DR>(
    EvalCustomListSortArgs {
        is_check_only,
        list_vid,
        cmp_vid,
        span,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: EvalCustomListSortArgs<'_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) -> VertexId
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    materialize_vertex_with_policies(MaterializeVertexWithPoliciesArgs {
        id: list_vid,
        depth: 0,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    });

    let list_mat_res = {
        let list_view = ArenaView::from_vertex(list_vid, &state.arena, state.hir.interner());
        rscue_stdlib::helpers::materialize_view(&list_view)
    };
    let list_mat = match list_mat_res {
        Ok(m) => m,
        Err(e) => {
            return state
                .arena
                .alloc_val(VertexValue::bottom(e.kind, e.message, span), span);
        }
    };

    let less_fn = |a: &dyn rscue_core::ValueView, b: &dyn rscue_core::ValueView| {
        let ma = rscue_stdlib::helpers::materialize_view(a)?;
        let mb = rscue_stdlib::helpers::materialize_view(b)?;
        let va = materialized_to_vertex_value(MaterializedToVertexValueArgs {
            mv: ma,
            arena: &mut state.arena,
            interner: state.hir.interner_mut(),
            span,
        });
        let vb = materialized_to_vertex_value(MaterializedToVertexValueArgs {
            mv: mb,
            arena: &mut state.arena,
            interner: state.hir.interner_mut(),
            span,
        });
        let lx = state
            .hir
            .interner_mut()
            .intern_label("x", LabelKind::Regular, None);
        let ly = state
            .hir
            .interner_mut()
            .intern_label("y", LabelKind::Regular, None);
        let mut pair_st = StructData::default();
        let vx = state.arena.alloc_val(va, span);
        let vy = state.arena.alloc_val(vb, span);
        pair_st.ensure_field(lx, FieldConstraint::None, || vx);
        pair_st.ensure_field(ly, FieldConstraint::None, || vy);
        let pair_vid = state
            .arena
            .alloc_val(VertexValue::struct_val(pair_st), span);
        let unified = unify_vertices_with_policies(UnifyVerticesWithPoliciesArgs {
            lhs: cmp_vid,
            rhs: pair_vid,
            span,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        });
        let less_lbl = state
            .hir
            .interner_mut()
            .intern_label("less", LabelKind::Regular, None);
        let res_vid = eval_struct_field_lookup(EvalStructFieldLookupArgs {
            struct_vertex: unified,
            label: less_lbl,
            as_selector: true,
            span,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        });
        match unwrap_default_val(&state.arena.vertex(res_vid).value, &state.arena) {
            VertexValue::Bool(Some(res)) => Ok(*res),
            VertexValue::Bottom(e) => {
                Err(rscue_core::ValidatorError::new(e.kind, e.message.clone()))
            }
            _ => Err(rscue_core::ValidatorError::incomplete(
                "comparator 'less' must evaluate to concrete bool",
            )),
        }
    };

    if is_check_only {
        match is_sorted_with_comparator(&list_mat, less_fn) {
            Ok(sorted) => state.arena.alloc_val(VertexValue::Bool(Some(sorted)), span),
            Err(e) => state
                .arena
                .alloc_val(VertexValue::bottom(e.kind, e.message, span), span),
        }
    } else {
        match sort_with_comparator(&list_mat, less_fn) {
            Ok(sorted_mv) => {
                let vv = materialized_to_vertex_value(MaterializedToVertexValueArgs {
                    mv: sorted_mv,
                    arena: &mut state.arena,
                    interner: state.hir.interner_mut(),
                    span,
                });
                state.arena.alloc_val(vv, span)
            }
            Err(e) => state
                .arena
                .alloc_val(VertexValue::bottom(e.kind, e.message, span), span),
        }
    }
}

struct EvalUniverseCallArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    sym: UniverseSymbol,
    arg_vids: &'a0 [VertexId],
    span: Span,
    state: &'a1 mut EngineState<'a2, R>,
    unifier: &'a3 dyn Unifier,
    bound_checker: &'a4 B,
    closedness: &'a5 C,
    cycle_detector: &'a6 mut CD,
    default_resolver: &'a7 DR,
}

#[allow(clippy::too_many_arguments)]
fn eval_universe_call<R, B, C, CD, DR>(
    EvalUniverseCallArgs {
        sym,
        arg_vids,
        span,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: EvalUniverseCallArgs<'_, '_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) -> VertexId
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    match sym {
        UniverseSymbol::MatchN => {
            let source = state.sources.and_then(|map| map.dyn_slice(span));
            let val = crate::match_n::constraint(ConstraintArgs {
                args: arg_vids,
                arena: &state.arena,
                span,
                source,
            });
            state.arena.alloc_val(val, span)
        }
        UniverseSymbol::Close => {
            if arg_vids.len() != 1 {
                return state.arena.alloc_val(
                    VertexValue::bottom(BottomKind::EvalError, "close expects 1 argument", span),
                    span,
                );
            }
            let target = arg_vids[0];
            eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
                id: target,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            let val = state.arena.vertex(target).value.clone();
            if let VertexValue::Bottom(b) = val {
                return state.arena.alloc_val(VertexValue::Bottom(b), span);
            }
            if val.is_top() {
                return state.arena.alloc_val(
                    VertexValue::bottom(
                        BottomKind::Incomplete,
                        "incomplete argument to close",
                        span,
                    ),
                    span,
                );
            }
            let val = Closer {
                state: &mut *state,
                closedness,
                span,
            }
            .close(val);
            state.arena.alloc_val(val, span)
        }
        UniverseSymbol::And => {
            if arg_vids.len() != 1 {
                return state.arena.alloc_val(
                    VertexValue::bottom(BottomKind::EvalError, "and expects 1 list argument", span),
                    span,
                );
            }
            let list_val =
                unwrap_default_val(&state.arena.vertex(arg_vids[0]).value, &state.arena).clone();
            if let VertexValue::Bottom(b) = list_val {
                return state.arena.alloc_val(VertexValue::Bottom(b), span);
            }
            let VertexValue::List(list) = list_val else {
                return state.arena.alloc_val(
                    VertexValue::bottom(
                        BottomKind::EvalError,
                        "and expects a closed list argument",
                        span,
                    ),
                    span,
                );
            };
            if list.is_open {
                return state.arena.alloc_val(
                    VertexValue::bottom(BottomKind::Incomplete, "and requires a closed list", span),
                    span,
                );
            }
            if list.elems.is_empty() {
                return state.arena.alloc_val(VertexValue::Top, span);
            }
            let mut acc = list.elems[0];
            eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
                id: acc,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            for &eid in &list.elems[1..] {
                acc = unify_vertices_with_policies(UnifyVerticesWithPoliciesArgs {
                    lhs: acc,
                    rhs: eid,
                    span,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                });
            }
            materialize_vertex_with_policies(MaterializeVertexWithPoliciesArgs {
                id: acc,
                depth: 0,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            acc
        }
        UniverseSymbol::Or => {
            if arg_vids.len() != 1 {
                return state.arena.alloc_val(
                    VertexValue::bottom(BottomKind::EvalError, "or expects 1 list argument", span),
                    span,
                );
            }
            let list_val =
                unwrap_default_val(&state.arena.vertex(arg_vids[0]).value, &state.arena).clone();
            if let VertexValue::Bottom(b) = list_val {
                return state.arena.alloc_val(VertexValue::Bottom(b), span);
            }
            let VertexValue::List(list) = list_val else {
                return state.arena.alloc_val(
                    VertexValue::bottom(
                        BottomKind::EvalError,
                        "or expects a closed list argument",
                        span,
                    ),
                    span,
                );
            };
            if list.is_open {
                return state.arena.alloc_val(
                    VertexValue::bottom(BottomKind::Incomplete, "or requires a closed list", span),
                    span,
                );
            }
            if list.elems.is_empty() {
                return state.arena.alloc_val(
                    VertexValue::bottom(BottomKind::Incomplete, "empty list in call to or", span),
                    span,
                );
            }
            for &v in &list.elems {
                materialize_regular_for_disjunction(MaterializeRegularForDisjunctionArgs {
                    id: v,
                    depth: 0,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                });
            }
            let branches: Vec<(bool, VertexId)> =
                list.elems.iter().copied().map(|v| (false, v)).collect();
            let norm = default_resolver.normalize_disjunction_with_interner(
                DefaultResolverNormalizeDisjunctionWithInternerArgs {
                    branches,
                    is_marked_disjunction: false,
                    arena: &mut state.arena,
                    interner: state.hir.interner(),
                    span,
                },
            );
            state.arena.alloc_val(norm, span)
        }
        UniverseSymbol::Error => {
            if arg_vids.len() != 1 {
                return state.arena.alloc_val(
                    VertexValue::bottom(BottomKind::EvalError, "error expects 1 argument", span),
                    span,
                );
            }
            let msg_val = unwrap_default_val(&state.arena.vertex(arg_vids[0]).value, &state.arena);
            match msg_val {
                VertexValue::String {
                    concrete: Some(msg),
                    ..
                } => state.arena.alloc_val(
                    VertexValue::Bottom(BottomPayload::custom(msg.clone(), span)),
                    span,
                ),
                VertexValue::Bottom(b) => {
                    state.arena.alloc_val(VertexValue::Bottom(b.clone()), span)
                }
                other if is_incomplete_value(other) => state.arena.alloc_val(
                    VertexValue::bottom(
                        BottomKind::Incomplete,
                        "incomplete message in call to error",
                        span,
                    ),
                    span,
                ),
                other => state.arena.alloc_val(
                    VertexValue::bottom(
                        BottomKind::EvalError,
                        format!("error argument must be string, got {}", kind_label(other)),
                        span,
                    ),
                    span,
                ),
            }
        }
        _ => {
            let Some(builtin) = state.stdlib.lookup_builtin("", sym.canonical_name()) else {
                return state.arena.alloc_val(
                    VertexValue::bottom(
                        BottomKind::EvalError,
                        format!("missing universe builtin '{}'", sym.canonical_name()),
                        span,
                    ),
                    span,
                );
            };
            let call_res = {
                let views: Vec<ArenaView<'_>> = arg_vids
                    .iter()
                    .map(|&av| ArenaView::from_vertex(av, &state.arena, state.hir.interner()))
                    .collect();
                let refs: Vec<&dyn rscue_core::ValueView> = views
                    .iter()
                    .map(|v| v as &dyn rscue_core::ValueView)
                    .collect();
                builtin.call(&refs)
            };
            match call_res {
                Ok(mv) => {
                    let vv = materialized_to_vertex_value(MaterializedToVertexValueArgs {
                        mv,
                        arena: &mut state.arena,
                        interner: state.hir.interner_mut(),
                        span,
                    });
                    state.arena.alloc_val(vv, span)
                }
                Err(e) => state
                    .arena
                    .alloc_val(VertexValue::bottom(e.kind, e.message, span), span),
            }
        }
    }
}

struct EvalUnaryArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    op: HirUnaryOp,
    expr: HirExprId,
    env: EnvId,
    span: Span,
    state: &'a0 mut EngineState<'a1, R>,
    unifier: &'a2 dyn Unifier,
    bound_checker: &'a3 B,
    closedness: &'a4 C,
    cycle_detector: &'a5 mut CD,
    default_resolver: &'a6 DR,
}

#[allow(clippy::too_many_arguments)]
fn eval_unary<R, B, C, CD, DR>(
    EvalUnaryArgs {
        op,
        expr,
        env,
        span,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: EvalUnaryArgs<'_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) -> VertexId
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    let inner_vid = eval_expr_with_policies(EvalExprWithPoliciesArgs {
        expr_id: expr,
        env,
        close_mode: CloseMode::Open,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    });
    let inner = unwrap_default_val(&state.arena.vertex(inner_vid).value, &state.arena).clone();
    if let VertexValue::Bottom(b) = inner {
        return state.arena.alloc_val(VertexValue::Bottom(b), span);
    }

    let res = match op {
        HirUnaryOp::Plus => match inner {
            VertexValue::Int {
                concrete: Some(i), ..
            } => VertexValue::int(i),
            VertexValue::Float {
                concrete: Some(f), ..
            } => VertexValue::float(f),
            other if is_incomplete_value(&other) => VertexValue::bottom(
                BottomKind::Incomplete,
                "incomplete operand for unary +",
                span,
            ),
            other => VertexValue::bottom(
                BottomKind::EvalError,
                format!("cannot apply unary '+' to {}", kind_label(&other)),
                span,
            ),
        },
        HirUnaryOp::Neg => match inner {
            VertexValue::Int {
                concrete: Some(i), ..
            } => VertexValue::int(i.checked_neg()),
            VertexValue::Float {
                concrete: Some(f), ..
            } => VertexValue::float(f.neg_float()),
            other if is_incomplete_value(&other) => VertexValue::bottom(
                BottomKind::Incomplete,
                "incomplete operand for unary -",
                span,
            ),
            other => VertexValue::bottom(
                BottomKind::EvalError,
                format!("cannot apply unary '-' to {}", kind_label(&other)),
                span,
            ),
        },
        HirUnaryOp::Not => match inner {
            VertexValue::Bool(Some(b)) => VertexValue::Bool(Some(!b)),
            other if is_incomplete_value(&other) => {
                VertexValue::bottom(BottomKind::Incomplete, "incomplete operand for '!'", span)
            }
            other => VertexValue::bottom(
                BottomKind::EvalError,
                format!("cannot apply '!' to {}", kind_label(&other)),
                span,
            ),
        },
    };
    state.arena.alloc_val(res, span)
}

struct EvalBoundArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    op: BoundOp,
    expr: HirExprId,
    env: EnvId,
    span: Span,
    state: &'a0 mut EngineState<'a1, R>,
    unifier: &'a2 dyn Unifier,
    bound_checker: &'a3 B,
    closedness: &'a4 C,
    cycle_detector: &'a5 mut CD,
    default_resolver: &'a6 DR,
}

#[allow(clippy::too_many_arguments)]
fn eval_bound<R, B, C, CD, DR>(
    EvalBoundArgs {
        op,
        expr,
        env,
        span,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: EvalBoundArgs<'_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) -> VertexId
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    let rhs_vid = eval_expr_with_policies(EvalExprWithPoliciesArgs {
        expr_id: expr,
        env,
        close_mode: CloseMode::Open,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    });
    let rhs_val = unwrap_default_val(&state.arena.vertex(rhs_vid).value, &state.arena).clone();
    if let VertexValue::Bottom(b) = rhs_val {
        return state.arena.alloc_val(VertexValue::Bottom(b), span);
    }

    if let Some(br) = BoundRhs::from_value(&rhs_val, Some(rhs_vid)) {
        if matches!(op, BoundOp::Match | BoundOp::NotMatch) {
            let BoundRhs::String(ref pat) = br else {
                return state.arena.alloc_val(
                    VertexValue::bottom(
                        BottomKind::EvalError,
                        format!("regex bound {op} requires string operand"),
                        span,
                    ),
                    span,
                );
            };
            if let Err(e) = state.arena.regex_cache.validate(pat) {
                return state
                    .arena
                    .alloc_val(VertexValue::bottom(BottomKind::EvalError, e, span), span);
            }
        }
        let mut constraints = SmallVec::new();
        constraints.push(BoundConstraint { op, rhs: br, span });
        return state.arena.alloc_val(
            VertexValue::bound_val(BoundData {
                constraints,
                validators: SmallVec::new(),
            }),
            span,
        );
    }

    if is_incomplete_value(&rhs_val) {
        return state.arena.alloc_val(
            VertexValue::bottom(
                BottomKind::Incomplete,
                format!("incomplete operand for bound {op}"),
                span,
            ),
            span,
        );
    }

    state.arena.alloc_val(
        VertexValue::bottom(
            BottomKind::EvalError,
            format!(
                "invalid operand of type {} for bound {op}",
                kind_label(&rhs_val)
            ),
            span,
        ),
        span,
    )
}

struct EvalBinaryArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    expr_id: HirExprId,
    op: HirBinaryOp,
    lhs: HirExprId,
    rhs: HirExprId,
    env: EnvId,
    close_mode: CloseMode,
    span: Span,
    state: &'a0 mut EngineState<'a1, R>,
    unifier: &'a2 dyn Unifier,
    bound_checker: &'a3 B,
    closedness: &'a4 C,
    cycle_detector: &'a5 mut CD,
    default_resolver: &'a6 DR,
}

#[allow(clippy::too_many_arguments)]
fn eval_binary<R, B, C, CD, DR>(
    EvalBinaryArgs {
        expr_id,
        op,
        lhs,
        rhs,
        env,
        close_mode,
        span,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: EvalBinaryArgs<'_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) -> VertexId
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    if op == HirBinaryOp::And {
        let mut recipes = Vec::new();
        let mut extra = Vec::new();
        let operands: &[HirExprId] = if matches!(close_mode, CloseMode::RecursiveClosed { .. }) {
            &[expr_id]
        } else {
            &[lhs, rhs]
        };
        if operands.iter().all(|&operand| {
            crate::engine::try_collect_struct_recipes(TryCollectStructRecipesArgs {
                expr_id: operand,
                env,
                close_mode,
                recipes: &mut recipes,
                extra_vals: &mut extra,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            })
        }) && !recipes.is_empty()
            && extra.iter().all(|&ev| {
                matches!(
                    &state.arena.vertex(ev).value,
                    VertexValue::Top | VertexValue::Struct(_)
                )
            })
        {
            let vid = state.arena.alloc_vertex(Vertex::new(span));
            state.arena.vertex_mut(vid).is_explicit_unify = true;
            crate::engine::eval_struct_recipes_with_caller_env(
                EvalStructRecipesWithCallerEnvArgs {
                    target_vid: vid,
                    recipes: &recipes,
                    extra_struct_vals: &extra,
                    caller_env: Some(env),
                    span,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                },
            );
            return vid;
        }

        let child_and_cm = match close_mode {
            CloseMode::InheritedClosed {
                allow_embedding_siblings,
            } => CloseMode::InheritedChildren {
                allow_embedding_siblings,
            },
            other => other,
        };
        let lv = eval_expr_with_policies(EvalExprWithPoliciesArgs {
            expr_id: lhs,
            env,
            close_mode: child_and_cm,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        });
        let rv = eval_expr_with_policies(EvalExprWithPoliciesArgs {
            expr_id: rhs,
            env,
            close_mode: child_and_cm,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        });
        let lval = state.arena.vertex(lv).value.clone();
        let rval = state.arena.vertex(rv).value.clone();
        if matches!(
            (&lval, &rval),
            (VertexValue::Struct(_), VertexValue::Disjunction(_))
                | (VertexValue::Disjunction(_), VertexValue::Struct(_))
        ) && let Some(reused) = try_fast_reuse_pure_def(TryFastReusePureDefArgs {
            lhs: lv,
            rhs: rv,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        }) {
            if !close_mode.is_inherited_closed() {
                return reused;
            }
            let mut val = state.arena.vertex(reused).value.clone();
            let origins = state.arena.vertex(reused).origin_structs.clone();
            apply_inherited_closed_to_value(ApplyInheritedClosedToValueArgs {
                val: &mut val,
                env,
                span,
                arena: &mut state.arena,
            });
            let out_vid = state.arena.alloc_val(val, span);
            state.arena.vertex_mut(out_vid).origin_structs = origins;
            return out_vid;
        }
        let mut unified = call_unifier(CallUnifierArgs {
            lhs: &lval,
            rhs: &rval,
            lhs_vid: Some(lv),
            rhs_vid: Some(rv),
            span,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        });
        if close_mode.is_inherited_closed() {
            apply_inherited_closed_to_value(ApplyInheritedClosedToValueArgs {
                val: &mut unified,
                env,
                span,
                arena: &mut state.arena,
            });
        }
        let origins = match &unified {
            VertexValue::Struct(st) => Some(st.origin_structs.clone()),
            _ => None,
        };
        let out_vid = state.arena.alloc_val(unified, span);
        if let Some(os) = origins {
            state.arena.vertex_mut(out_vid).origin_structs = os;
        }
        return out_vid;
    }

    let lhs_is_bottom_lit = matches!(state.hir.expr(lhs), HirExpr::Bottom(_));
    let rhs_is_bottom_lit = matches!(state.hir.expr(rhs), HirExpr::Bottom(_));
    if matches!(op, HirBinaryOp::Eq | HirBinaryOp::Ne) && (lhs_is_bottom_lit || rhs_is_bottom_lit) {
        if lhs_is_bottom_lit && rhs_is_bottom_lit {
            return state
                .arena
                .alloc_val(VertexValue::Bool(Some(op == HirBinaryOp::Eq)), span);
        }
        let target_expr = if rhs_is_bottom_lit { lhs } else { rhs };
        let tv = eval_expr_with_policies(EvalExprWithPoliciesArgs {
            expr_id: target_expr,
            env,
            close_mode: CloseMode::Open,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        });
        materialize_vertex_with_policies(MaterializeVertexWithPoliciesArgs {
            id: tv,
            depth: 0,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        });
        if state.eval_depth > 1
            && let Some(cyc) =
                extract_first_cycle_bottom(&state.arena.vertex(tv).value, &state.arena)
        {
            return state.arena.alloc_val(VertexValue::Bottom(cyc), span);
        }
        let is_bot = state.arena.vertex(tv).is_required_field
            || is_bottom_for_eq(&state.arena.vertex(tv).value, &state.arena);
        let res = if op == HirBinaryOp::Eq {
            is_bot
        } else {
            !is_bot
        };
        return state.arena.alloc_val(VertexValue::Bool(Some(res)), span);
    }

    let lv = eval_expr_with_policies(EvalExprWithPoliciesArgs {
        expr_id: lhs,
        env,
        close_mode: CloseMode::Open,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    });
    let rv = eval_expr_with_policies(EvalExprWithPoliciesArgs {
        expr_id: rhs,
        env,
        close_mode: CloseMode::Open,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    });

    let lval = unwrap_default_val(&state.arena.vertex(lv).value, &state.arena).clone();
    let rval = unwrap_default_val(&state.arena.vertex(rv).value, &state.arena).clone();

    if let VertexValue::Bottom(b) = lval {
        return state.arena.alloc_val(VertexValue::Bottom(b), span);
    }
    if let VertexValue::Bottom(b) = rval {
        return state.arena.alloc_val(VertexValue::Bottom(b), span);
    }

    let ops = CueNumericOps::default();
    let res = match op {
        HirBinaryOp::And => unreachable!(),
        HirBinaryOp::LogAnd => match (&lval, &rval) {
            (VertexValue::Bool(Some(a)), VertexValue::Bool(Some(b))) => {
                VertexValue::Bool(Some(*a && *b))
            }
            (VertexValue::Bool(Some(false)), other) | (other, VertexValue::Bool(Some(false)))
                if matches!(other, VertexValue::Bool(None) | VertexValue::Top) =>
            {
                VertexValue::Bool(Some(false))
            }
            _ if is_incomplete_value(&lval) || is_incomplete_value(&rval) => {
                VertexValue::bottom(BottomKind::Incomplete, "incomplete operand for '&&'", span)
            }
            _ => VertexValue::bottom(
                BottomKind::EvalError,
                format!(
                    "invalid operands {} and {} for '&&'",
                    kind_label(&lval),
                    kind_label(&rval)
                ),
                span,
            ),
        },
        HirBinaryOp::LogOr => match (&lval, &rval) {
            (VertexValue::Bool(Some(a)), VertexValue::Bool(Some(b))) => {
                VertexValue::Bool(Some(*a || *b))
            }
            (VertexValue::Bool(Some(true)), other) | (other, VertexValue::Bool(Some(true)))
                if matches!(other, VertexValue::Bool(None) | VertexValue::Top) =>
            {
                VertexValue::Bool(Some(true))
            }
            _ if is_incomplete_value(&lval) || is_incomplete_value(&rval) => {
                VertexValue::bottom(BottomKind::Incomplete, "incomplete operand for '||'", span)
            }
            _ => VertexValue::bottom(
                BottomKind::EvalError,
                format!(
                    "invalid operands {} and {} for '||'",
                    kind_label(&lval),
                    kind_label(&rval)
                ),
                span,
            ),
        },
        HirBinaryOp::Eq | HirBinaryOp::Ne => {
            if matches!(lval, VertexValue::Struct(_) | VertexValue::List(_)) {
                materialize_vertex_with_policies(MaterializeVertexWithPoliciesArgs {
                    id: lv,
                    depth: 0,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                });
            }
            if matches!(rval, VertexValue::Struct(_) | VertexValue::List(_)) {
                materialize_vertex_with_policies(MaterializeVertexWithPoliciesArgs {
                    id: rv,
                    depth: 0,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                });
            }
            let lf = unwrap_default_val(&state.arena.vertex(lv).value, &state.arena);
            let rf = unwrap_default_val(&state.arena.vertex(rv).value, &state.arena);
            match vertex_values_structurally_equal(VertexValuesStructurallyEqualArgs {
                a: lf,
                b: rf,
                arena: &state.arena,
                ops,
            }) {
                Some(eq) => VertexValue::Bool(Some(if op == HirBinaryOp::Eq { eq } else { !eq })),
                None => VertexValue::bottom(
                    BottomKind::Incomplete,
                    "comparison requires concrete operands",
                    span,
                ),
            }
        }
        HirBinaryOp::Lt | HirBinaryOp::Le | HirBinaryOp::Gt | HirBinaryOp::Ge => {
            let bop = match op {
                HirBinaryOp::Lt => BoundOp::Lt,
                HirBinaryOp::Le => BoundOp::Le,
                HirBinaryOp::Gt => BoundOp::Gt,
                HirBinaryOp::Ge => BoundOp::Ge,
                _ => unreachable!(),
            };
            compare_ordered(CompareOrderedArgs {
                op: bop,
                lhs: &lval,
                rhs: &rval,
                ops,
                span,
            })
        }
        HirBinaryOp::Match | HirBinaryOp::NotMatch => {
            let want_match = op == HirBinaryOp::Match;
            match (&lval, &rval) {
                (
                    VertexValue::String {
                        concrete: Some(s), ..
                    },
                    VertexValue::String {
                        concrete: Some(pat),
                        ..
                    },
                ) => match state.arena.regex_cache.is_match(pat, s) {
                    Ok(m) => VertexValue::Bool(Some(if want_match { m } else { !m })),
                    Err(e) => VertexValue::bottom(BottomKind::EvalError, e, span),
                },
                _ if is_incomplete_value(&lval) || is_incomplete_value(&rval) => {
                    VertexValue::bottom(
                        BottomKind::Incomplete,
                        "incomplete operand for regex match",
                        span,
                    )
                }
                _ => VertexValue::bottom(
                    BottomKind::EvalError,
                    format!(
                        "invalid operands {} and {} for regex match",
                        kind_label(&lval),
                        kind_label(&rval)
                    ),
                    span,
                ),
            }
        }
        HirBinaryOp::Add => eval_add(EvalAddArgs {
            lhs: &lval,
            rhs: &rval,
            ops,
            span,
        }),
        HirBinaryOp::Sub => eval_sub(EvalSubArgs {
            lhs: &lval,
            rhs: &rval,
            ops,
            span,
        }),
        HirBinaryOp::Mul => eval_mul(EvalMulArgs {
            lhs: &lval,
            rhs: &rval,
            ops,
            span,
        }),
        HirBinaryOp::Div => eval_div(EvalDivArgs {
            lhs: &lval,
            rhs: &rval,
            ops,
            span,
        }),
    };
    state.arena.alloc_val(res, span)
}

fn is_bottom_for_eq(val: &VertexValue, arena: &EvalArena) -> bool {
    match val {
        VertexValue::Bottom(_) => true,
        VertexValue::Struct(_) | VertexValue::List(_) => has_hard_bottom_recursive(val, arena),
        VertexValue::Disjunction(d) => {
            if let Some(dv) = d.default_vertex {
                is_bottom_for_eq(&arena.vertex(dv).value, arena)
            } else {
                false
            }
        }
        v if is_incomplete_value(v) => true,
        _ => false,
    }
}

fn extract_first_cycle_bottom(val: &VertexValue, arena: &EvalArena) -> Option<BottomPayload> {
    match val {
        VertexValue::Bottom(b) if b.kind == BottomKind::Cycle => Some(b.clone()),
        VertexValue::Struct(st) => {
            if let Some(sc) = &st.embedded_scalar
                && let Some(b) = extract_first_cycle_bottom(sc, arena)
            {
                return Some(b);
            }
            for f in &st.fields {
                if f.constraint == FieldConstraint::Optional {
                    continue;
                }
                if let Some(b) = extract_first_cycle_bottom(&arena.vertex(f.value).value, arena) {
                    return Some(b);
                }
            }
            None
        }
        VertexValue::Disjunction(d) => d
            .default_vertex
            .and_then(|dv| extract_first_cycle_bottom(&arena.vertex(dv).value, arena)),
        _ => None,
    }
}

struct CompareOrderedArgs<'a0, 'a1> {
    op: BoundOp,
    lhs: &'a0 VertexValue,
    rhs: &'a1 VertexValue,
    ops: CueNumericOps,
    span: Span,
}

fn compare_ordered(
    CompareOrderedArgs {
        op,
        lhs,
        rhs,
        ops,
        span,
    }: CompareOrderedArgs<'_, '_>,
) -> VertexValue {
    match (lhs, rhs) {
        (
            VertexValue::Int {
                concrete: Some(ia), ..
            },
            VertexValue::Int {
                concrete: Some(ib), ..
            },
        ) => VertexValue::Bool(Some(ord_matches(op, ia.cmp(ib)))),
        (
            VertexValue::Float {
                concrete: Some(fa), ..
            },
            VertexValue::Float {
                concrete: Some(fb), ..
            },
        ) => VertexValue::Bool(Some(ord_matches(op, fa.cmp(fb)))),
        (
            VertexValue::Int {
                concrete: Some(ia), ..
            },
            VertexValue::Float {
                concrete: Some(fb), ..
            },
        ) => VertexValue::Bool(Some(ord_matches(
            op,
            ops.cmp_num(&CueNumber::Int(ia.clone()), &CueNumber::Float(fb.clone())),
        ))),
        (
            VertexValue::Float {
                concrete: Some(fa), ..
            },
            VertexValue::Int {
                concrete: Some(ib), ..
            },
        ) => VertexValue::Bool(Some(ord_matches(
            op,
            ops.cmp_num(&CueNumber::Float(fa.clone()), &CueNumber::Int(ib.clone())),
        ))),
        (
            VertexValue::String {
                concrete: Some(sa), ..
            },
            VertexValue::String {
                concrete: Some(sb), ..
            },
        ) => VertexValue::Bool(Some(ord_matches(op, sa.cmp(sb)))),
        (
            VertexValue::Bytes {
                concrete: Some(ba), ..
            },
            VertexValue::Bytes {
                concrete: Some(bb), ..
            },
        ) => VertexValue::Bool(Some(ord_matches(op, ba.cmp(bb)))),
        _ if is_incomplete_value(lhs) || is_incomplete_value(rhs) => VertexValue::bottom(
            BottomKind::Incomplete,
            "incomplete operand for comparison",
            span,
        ),
        _ => VertexValue::bottom(
            BottomKind::EvalError,
            format!("cannot compare {} and {}", kind_label(lhs), kind_label(rhs)),
            span,
        ),
    }
}

struct EvalAddArgs<'a0, 'a1> {
    lhs: &'a0 VertexValue,
    rhs: &'a1 VertexValue,
    ops: CueNumericOps,
    span: Span,
}

fn eval_add(
    EvalAddArgs {
        lhs,
        rhs,
        ops,
        span,
    }: EvalAddArgs<'_, '_>,
) -> VertexValue {
    match (lhs, rhs) {
        (
            VertexValue::Int {
                concrete: Some(a), ..
            },
            VertexValue::Int {
                concrete: Some(b), ..
            },
        ) => VertexValue::int(a.add_int(b)),
        (
            VertexValue::Float {
                concrete: Some(a), ..
            },
            VertexValue::Float {
                concrete: Some(b), ..
            },
        ) => match ops.add(&CueNumber::Float(a.clone()), &CueNumber::Float(b.clone())) {
            Ok(CueNumber::Float(f)) => VertexValue::float(f),
            Ok(CueNumber::Int(i)) => VertexValue::float(CueFloat::from_cue_int(&i)),
            Err(e) => VertexValue::bottom(BottomKind::EvalError, e.to_string(), span),
        },
        (
            VertexValue::Int {
                concrete: Some(a), ..
            },
            VertexValue::Float {
                concrete: Some(b), ..
            },
        )
        | (
            VertexValue::Float {
                concrete: Some(b), ..
            },
            VertexValue::Int {
                concrete: Some(a), ..
            },
        ) => match ops.add(&CueNumber::Int(a.clone()), &CueNumber::Float(b.clone())) {
            Ok(CueNumber::Float(f)) => VertexValue::float(f),
            Ok(CueNumber::Int(i)) => VertexValue::float(CueFloat::from_cue_int(&i)),
            Err(e) => VertexValue::bottom(BottomKind::EvalError, e.to_string(), span),
        },
        (
            VertexValue::String {
                concrete: Some(a), ..
            },
            VertexValue::String {
                concrete: Some(b), ..
            },
        ) => {
            let mut s = String::with_capacity(a.len() + b.len());
            s.push_str(a);
            s.push_str(b);
            VertexValue::string(s)
        }
        (
            VertexValue::Bytes {
                concrete: Some(a), ..
            },
            VertexValue::Bytes {
                concrete: Some(b), ..
            },
        ) => {
            let mut out = Vec::with_capacity(a.len() + b.len());
            out.extend_from_slice(a);
            out.extend_from_slice(b);
            VertexValue::bytes(out)
        }
        _ if is_incomplete_value(lhs) || is_incomplete_value(rhs) => {
            VertexValue::bottom(BottomKind::Incomplete, "incomplete operand for '+'", span)
        }
        _ => VertexValue::bottom(
            BottomKind::EvalError,
            format!(
                "invalid operands {} and {} for '+'",
                kind_label(lhs),
                kind_label(rhs)
            ),
            span,
        ),
    }
}

struct EvalSubArgs<'a0, 'a1> {
    lhs: &'a0 VertexValue,
    rhs: &'a1 VertexValue,
    ops: CueNumericOps,
    span: Span,
}

fn eval_sub(
    EvalSubArgs {
        lhs,
        rhs,
        ops,
        span,
    }: EvalSubArgs<'_, '_>,
) -> VertexValue {
    match (lhs, rhs) {
        (
            VertexValue::Int {
                concrete: Some(a), ..
            },
            VertexValue::Int {
                concrete: Some(b), ..
            },
        ) => VertexValue::int(a.sub_int(b)),
        (
            VertexValue::Float {
                concrete: Some(a), ..
            },
            VertexValue::Float {
                concrete: Some(b), ..
            },
        ) => match ops.sub(&CueNumber::Float(a.clone()), &CueNumber::Float(b.clone())) {
            Ok(CueNumber::Float(f)) => VertexValue::float(f),
            Ok(CueNumber::Int(i)) => VertexValue::float(CueFloat::from_cue_int(&i)),
            Err(e) => VertexValue::bottom(BottomKind::EvalError, e.to_string(), span),
        },
        (
            VertexValue::Int {
                concrete: Some(a), ..
            },
            VertexValue::Float {
                concrete: Some(b), ..
            },
        ) => match ops.sub(&CueNumber::Int(a.clone()), &CueNumber::Float(b.clone())) {
            Ok(CueNumber::Float(f)) => VertexValue::float(f),
            Ok(CueNumber::Int(i)) => VertexValue::float(CueFloat::from_cue_int(&i)),
            Err(e) => VertexValue::bottom(BottomKind::EvalError, e.to_string(), span),
        },
        (
            VertexValue::Float {
                concrete: Some(a), ..
            },
            VertexValue::Int {
                concrete: Some(b), ..
            },
        ) => match ops.sub(&CueNumber::Float(a.clone()), &CueNumber::Int(b.clone())) {
            Ok(CueNumber::Float(f)) => VertexValue::float(f),
            Ok(CueNumber::Int(i)) => VertexValue::float(CueFloat::from_cue_int(&i)),
            Err(e) => VertexValue::bottom(BottomKind::EvalError, e.to_string(), span),
        },
        _ if is_incomplete_value(lhs) || is_incomplete_value(rhs) => {
            VertexValue::bottom(BottomKind::Incomplete, "incomplete operand for '-'", span)
        }
        _ => VertexValue::bottom(
            BottomKind::EvalError,
            format!(
                "invalid operands {} and {} for '-'",
                kind_label(lhs),
                kind_label(rhs)
            ),
            span,
        ),
    }
}

struct EvalMulArgs<'a0, 'a1> {
    lhs: &'a0 VertexValue,
    rhs: &'a1 VertexValue,
    ops: CueNumericOps,
    span: Span,
}

fn eval_mul(
    EvalMulArgs {
        lhs,
        rhs,
        ops,
        span,
    }: EvalMulArgs<'_, '_>,
) -> VertexValue {
    match (lhs, rhs) {
        (
            VertexValue::Int {
                concrete: Some(a), ..
            },
            VertexValue::Int {
                concrete: Some(b), ..
            },
        ) => VertexValue::int(a.mul_int(b)),
        (
            VertexValue::Float {
                concrete: Some(a), ..
            },
            VertexValue::Float {
                concrete: Some(b), ..
            },
        ) => match ops.mul(&CueNumber::Float(a.clone()), &CueNumber::Float(b.clone())) {
            Ok(CueNumber::Float(f)) => VertexValue::float(f),
            Ok(CueNumber::Int(i)) => VertexValue::float(CueFloat::from_cue_int(&i)),
            Err(e) => VertexValue::bottom(BottomKind::EvalError, e.to_string(), span),
        },
        (
            VertexValue::Int {
                concrete: Some(a), ..
            },
            VertexValue::Float {
                concrete: Some(b), ..
            },
        )
        | (
            VertexValue::Float {
                concrete: Some(b), ..
            },
            VertexValue::Int {
                concrete: Some(a), ..
            },
        ) => match ops.mul(&CueNumber::Int(a.clone()), &CueNumber::Float(b.clone())) {
            Ok(CueNumber::Float(f)) => VertexValue::float(f),
            Ok(CueNumber::Int(i)) => VertexValue::float(CueFloat::from_cue_int(&i)),
            Err(e) => VertexValue::bottom(BottomKind::EvalError, e.to_string(), span),
        },
        (
            VertexValue::String {
                concrete: Some(s), ..
            },
            VertexValue::Int {
                concrete: Some(n), ..
            },
        )
        | (
            VertexValue::Int {
                concrete: Some(n), ..
            },
            VertexValue::String {
                concrete: Some(s), ..
            },
        ) => match n.to_i64() {
            Some(c) if (0..=1_000_000).contains(&c) => {
                VertexValue::string(s.repeat(usize::try_from(c).unwrap_or(0)))
            }
            _ => VertexValue::bottom(BottomKind::EvalError, "invalid string repeat count", span),
        },
        (
            VertexValue::Bytes {
                concrete: Some(b), ..
            },
            VertexValue::Int {
                concrete: Some(n), ..
            },
        )
        | (
            VertexValue::Int {
                concrete: Some(n), ..
            },
            VertexValue::Bytes {
                concrete: Some(b), ..
            },
        ) => match n.to_i64() {
            Some(c) if (0..=1_000_000).contains(&c) => {
                VertexValue::bytes(b.repeat(usize::try_from(c).unwrap_or(0)))
            }
            _ => VertexValue::bottom(BottomKind::EvalError, "invalid bytes repeat count", span),
        },
        _ if is_incomplete_value(lhs) || is_incomplete_value(rhs) => {
            VertexValue::bottom(BottomKind::Incomplete, "incomplete operand for '*'", span)
        }
        _ => VertexValue::bottom(
            BottomKind::EvalError,
            format!(
                "invalid operands {} and {} for '*'",
                kind_label(lhs),
                kind_label(rhs)
            ),
            span,
        ),
    }
}

struct EvalDivArgs<'a0, 'a1> {
    lhs: &'a0 VertexValue,
    rhs: &'a1 VertexValue,
    ops: CueNumericOps,
    span: Span,
}

fn eval_div(
    EvalDivArgs {
        lhs,
        rhs,
        ops,
        span,
    }: EvalDivArgs<'_, '_>,
) -> VertexValue {
    match (lhs, rhs) {
        (
            VertexValue::Int {
                concrete: Some(a), ..
            },
            VertexValue::Int {
                concrete: Some(b), ..
            },
        ) => {
            if b.is_zero() {
                return VertexValue::bottom(BottomKind::EvalError, "division by zero", span);
            }
            if let Ok(rem) = a.rem(b)
                && rem.is_zero()
                && let Ok(q) = a.quo(b)
            {
                return VertexValue::int(q);
            }
            match ops.div_float(&CueNumber::Int(a.clone()), &CueNumber::Int(b.clone())) {
                Ok(f) => VertexValue::float(f),
                Err(e) => VertexValue::bottom(BottomKind::EvalError, e.to_string(), span),
            }
        }
        (
            VertexValue::Float {
                concrete: Some(a), ..
            },
            VertexValue::Float {
                concrete: Some(b), ..
            },
        ) => match ops.div_float(&CueNumber::Float(a.clone()), &CueNumber::Float(b.clone())) {
            Ok(f) => VertexValue::float(f),
            Err(e) => VertexValue::bottom(BottomKind::EvalError, e.to_string(), span),
        },
        (
            VertexValue::Int {
                concrete: Some(a), ..
            },
            VertexValue::Float {
                concrete: Some(b), ..
            },
        ) => match ops.div_float(&CueNumber::Int(a.clone()), &CueNumber::Float(b.clone())) {
            Ok(f) => VertexValue::float(f),
            Err(e) => VertexValue::bottom(BottomKind::EvalError, e.to_string(), span),
        },
        (
            VertexValue::Float {
                concrete: Some(a), ..
            },
            VertexValue::Int {
                concrete: Some(b), ..
            },
        ) => match ops.div_float(&CueNumber::Float(a.clone()), &CueNumber::Int(b.clone())) {
            Ok(f) => VertexValue::float(f),
            Err(e) => VertexValue::bottom(BottomKind::EvalError, e.to_string(), span),
        },
        _ if is_incomplete_value(lhs) || is_incomplete_value(rhs) => {
            VertexValue::bottom(BottomKind::Incomplete, "incomplete operand for '/'", span)
        }
        _ => VertexValue::bottom(
            BottomKind::EvalError,
            format!(
                "invalid operands {} and {} for '/'",
                kind_label(lhs),
                kind_label(rhs)
            ),
            span,
        ),
    }
}

// ============================================================================
// Comprehension Expansion
// ============================================================================

/// Arguments for [`expand_comprehension_with_policies`].
pub struct ExpandComprehensionWithPoliciesArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    /// The `comp_id` argument.
    pub comp_id: HirComprehensionId,
    /// The `env` argument.
    pub env: EnvId,
    /// The `close_mode` argument.
    pub close_mode: CloseMode,
    /// The `state` argument.
    pub state: &'a0 mut EngineState<'a1, R>,
    /// The `unifier` argument.
    pub unifier: &'a2 dyn Unifier,
    /// The `bound_checker` argument.
    pub bound_checker: &'a3 B,
    /// The `closedness` argument.
    pub closedness: &'a4 C,
    /// The `cycle_detector` argument.
    pub cycle_detector: &'a5 mut CD,
    /// The `default_resolver` argument.
    pub default_resolver: &'a6 DR,
}

#[allow(clippy::too_many_arguments)]
pub fn expand_comprehension_with_policies<R, B, C, CD, DR>(
    ExpandComprehensionWithPoliciesArgs {
        comp_id,
        env,
        close_mode,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: ExpandComprehensionWithPoliciesArgs<'_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) -> Result<Vec<VertexId>, BottomPayload>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    let raw = expand_comprehension_raw(ExpandComprehensionRawArgs {
        comp_id,
        env,
        close_mode,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    })?;
    let mut out = Vec::with_capacity(raw.len());
    for y in raw {
        match y {
            CompYield::HirStruct {
                struct_id,
                env: yenv,
                close_mode: ycm,
            } => {
                let st_span = state.hir.hir_struct(struct_id).span;
                let vid = state.arena.alloc_vertex(Vertex::new(st_span));
                eval_struct_recipes_with_policies(EvalStructRecipesWithPoliciesArgs {
                    target_vid: vid,
                    recipes: &[(struct_id, yenv, ycm, st_span, false, false)],
                    extra_struct_vals: &[],
                    span: st_span,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                });
                out.push(vid);
            }
            CompYield::Vertex(v) => out.push(v),
        }
    }
    Ok(out)
}

/// Arguments for [`expand_comprehension_raw`].
pub struct ExpandComprehensionRawArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    /// The `comp_id` argument.
    pub comp_id: HirComprehensionId,
    /// The `env` argument.
    pub env: EnvId,
    /// The `close_mode` argument.
    pub close_mode: CloseMode,
    /// The `state` argument.
    pub state: &'a0 mut EngineState<'a1, R>,
    /// The `unifier` argument.
    pub unifier: &'a2 dyn Unifier,
    /// The `bound_checker` argument.
    pub bound_checker: &'a3 B,
    /// The `closedness` argument.
    pub closedness: &'a4 C,
    /// The `cycle_detector` argument.
    pub cycle_detector: &'a5 mut CD,
    /// The `default_resolver` argument.
    pub default_resolver: &'a6 DR,
}

#[allow(clippy::too_many_arguments)]
pub fn expand_comprehension_raw<R, B, C, CD, DR>(
    ExpandComprehensionRawArgs {
        comp_id,
        env,
        close_mode,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: ExpandComprehensionRawArgs<'_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) -> Result<Vec<CompYield>, BottomPayload>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    let comp = state.hir.comprehension(comp_id).clone();
    let clause_ids: Vec<_> = state.hir.clause_list(comp.clauses).to_vec();
    let mut yields = Vec::new();
    let mut had_try_miss = false;

    expand_clauses_rec(ExpandClausesRecArgs {
        clauses: &clause_ids,
        idx: 0,
        body: comp.body,
        env,
        close_mode,
        in_try: false,
        yields: &mut yields,
        had_try_miss: &mut had_try_miss,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    })?;

    if yields.is_empty()
        && let Some(fb) = comp.fallback
    {
        emit_comp_body(EmitCompBodyArgs {
            body: fb.body,
            env,
            close_mode,
            in_try: false,
            yields: &mut yields,
            had_try_miss: &mut had_try_miss,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        });
    }

    Ok(yields)
}

struct ExpandClausesRecArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8, 'a9, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    clauses: &'a0 [rscue_hir::HirClauseId],
    idx: usize,
    body: HirExprId,
    env: EnvId,
    close_mode: CloseMode,
    in_try: bool,
    yields: &'a1 mut Vec<CompYield>,
    had_try_miss: &'a2 mut bool,
    state: &'a3 mut EngineState<'a4, R>,
    unifier: &'a5 dyn Unifier,
    bound_checker: &'a6 B,
    closedness: &'a7 C,
    cycle_detector: &'a8 mut CD,
    default_resolver: &'a9 DR,
}

#[allow(clippy::too_many_arguments)]
fn expand_clauses_rec<R, B, C, CD, DR>(
    ExpandClausesRecArgs {
        clauses,
        idx,
        body,
        env,
        close_mode,
        in_try,
        yields,
        had_try_miss,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: ExpandClausesRecArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) -> Result<(), BottomPayload>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    if idx >= clauses.len() {
        emit_comp_body(EmitCompBodyArgs {
            body,
            env,
            close_mode,
            in_try,
            yields,
            had_try_miss,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        });
        return Ok(());
    }

    let clause = state.hir.clause(clauses[idx]).clone();
    match clause {
        HirClause::For {
            key,
            value,
            source,
            span,
        } => {
            let src_vid = eval_expr_with_policies(EvalExprWithPoliciesArgs {
                expr_id: source,
                env,
                close_mode: CloseMode::Open,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            let src_val =
                unwrap_default_val(&state.arena.vertex(src_vid).value, &state.arena).clone();
            match src_val {
                VertexValue::Bottom(b) => {
                    if in_try && b.optional_miss {
                        *had_try_miss = true;
                        return Ok(());
                    }
                    Err(b)
                }
                VertexValue::List(list) => {
                    for (i, &elem_vid) in list.elems.iter().enumerate() {
                        let mut lets = SmallVec::new();
                        if let Some(kb) = key
                            && !kb.is_blank()
                        {
                            lets.push((kb.slot, SlotSource::Int(CueInt::Small(i as i128))));
                        }
                        if !value.is_blank() {
                            lets.push((value.slot, SlotSource::Vertex(elem_vid)));
                        }
                        let iter_env = state.arena.alloc_env(EnvFrame {
                            kind: ScopeKind::ComprehensionClause,
                            parent: Some(env),
                            vertex: None,
                            pkg_id: state.arena.env(env).pkg_id,
                            eval_pkg: state.arena.env(env).eval_pkg,
                            hir_struct: None,
                            lets,
                            aliases: SmallVec::new(),
                            close_mode,
                            closed_group: state.arena.env(env).closed_group,
                        });
                        expand_clauses_rec(ExpandClausesRecArgs {
                            clauses,
                            idx: idx + 1,
                            body,
                            env: iter_env,
                            close_mode,
                            in_try,
                            yields,
                            had_try_miss,
                            state,
                            unifier,
                            bound_checker,
                            closedness,
                            cycle_detector,
                            default_resolver,
                        })?;
                    }
                    Ok(())
                }
                VertexValue::Struct(st) => {
                    for slot in &st.fields {
                        if !slot.label.is_regular() || slot.constraint == FieldConstraint::Optional
                        {
                            continue;
                        }
                        let mut lets = SmallVec::new();
                        if let Some(kb) = key
                            && !kb.is_blank()
                        {
                            lets.push((
                                kb.slot,
                                SlotSource::String(state.hir.label(slot.label).to_string()),
                            ));
                        }
                        if !value.is_blank() {
                            lets.push((value.slot, SlotSource::Vertex(slot.value)));
                        }
                        let iter_env = state.arena.alloc_env(EnvFrame {
                            kind: ScopeKind::ComprehensionClause,
                            parent: Some(env),
                            vertex: None,
                            pkg_id: state.arena.env(env).pkg_id,
                            eval_pkg: state.arena.env(env).eval_pkg,
                            hir_struct: None,
                            lets,
                            aliases: SmallVec::new(),
                            close_mode,
                            closed_group: state.arena.env(env).closed_group,
                        });
                        expand_clauses_rec(ExpandClausesRecArgs {
                            clauses,
                            idx: idx + 1,
                            body,
                            env: iter_env,
                            close_mode,
                            in_try,
                            yields,
                            had_try_miss,
                            state,
                            unifier,
                            bound_checker,
                            closedness,
                            cycle_detector,
                            default_resolver,
                        })?;
                    }
                    Ok(())
                }
                other if is_incomplete_value(&other) => Err(BottomPayload::new(
                    BottomKind::Incomplete,
                    "incomplete source in for clause",
                    span,
                )),
                other => Err(BottomPayload::new(
                    BottomKind::EvalError,
                    format!("cannot iterate over {} in for clause", kind_label(&other)),
                    span,
                )),
            }
        }
        HirClause::If { cond, span } => {
            let cond_vid = eval_expr_with_policies(EvalExprWithPoliciesArgs {
                expr_id: cond,
                env,
                close_mode: CloseMode::Open,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            let cval =
                unwrap_default_val(&state.arena.vertex(cond_vid).value, &state.arena).clone();
            match cval {
                VertexValue::Bool(Some(true)) => expand_clauses_rec(ExpandClausesRecArgs {
                    clauses,
                    idx: idx + 1,
                    body,
                    env,
                    close_mode,
                    in_try,
                    yields,
                    had_try_miss,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                }),
                VertexValue::Bool(Some(false)) => Ok(()),
                VertexValue::Bottom(b) => {
                    if in_try && b.optional_miss {
                        *had_try_miss = true;
                        return Ok(());
                    }
                    Err(b)
                }
                other if is_incomplete_value(&other) => Err(BottomPayload::new(
                    BottomKind::Incomplete,
                    "incomplete condition in if clause",
                    span,
                )),
                other => Err(BottomPayload::new(
                    BottomKind::EvalError,
                    format!("if condition must be bool, got {}", kind_label(&other)),
                    span,
                )),
            }
        }
        HirClause::Let { binding, value, .. } => {
            let val_vid = eval_expr_with_policies(EvalExprWithPoliciesArgs {
                expr_id: value,
                env,
                close_mode: CloseMode::Open,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            let mut lets = SmallVec::new();
            if !binding.is_blank() {
                lets.push((binding.slot, SlotSource::Vertex(val_vid)));
            }
            let next_env = state.arena.alloc_env(EnvFrame {
                kind: ScopeKind::ComprehensionClause,
                parent: Some(env),
                vertex: None,
                pkg_id: state.arena.env(env).pkg_id,
                eval_pkg: state.arena.env(env).eval_pkg,
                hir_struct: None,
                lets,
                aliases: SmallVec::new(),
                close_mode,
                closed_group: state.arena.env(env).closed_group,
            });
            expand_clauses_rec(ExpandClausesRecArgs {
                clauses,
                idx: idx + 1,
                body,
                env: next_env,
                close_mode,
                in_try,
                yields,
                had_try_miss,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            })
        }
        HirClause::Try {
            binding: Some(b),
            value: Some(expr),
            ..
        } => {
            let val_vid = eval_expr_with_policies(EvalExprWithPoliciesArgs {
                expr_id: expr,
                env,
                close_mode: CloseMode::Open,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            let val = &state.arena.vertex(val_vid).value;
            if let VertexValue::Bottom(bot) = val {
                if bot.optional_miss || bot.kind.is_incomplete() {
                    *had_try_miss = true;
                    return Ok(());
                }
                return Err(bot.clone());
            }
            let mut lets = SmallVec::new();
            if !b.is_blank() {
                lets.push((b.slot, SlotSource::Vertex(val_vid)));
            }
            let next_env = state.arena.alloc_env(EnvFrame {
                kind: ScopeKind::ComprehensionClause,
                parent: Some(env),
                vertex: None,
                pkg_id: state.arena.env(env).pkg_id,
                eval_pkg: state.arena.env(env).eval_pkg,
                hir_struct: None,
                lets,
                aliases: SmallVec::new(),
                close_mode,
                closed_group: state.arena.env(env).closed_group,
            });
            expand_clauses_rec(ExpandClausesRecArgs {
                clauses,
                idx: idx + 1,
                body,
                env: next_env,
                close_mode,
                in_try: true,
                yields,
                had_try_miss,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            })
        }
        HirClause::Try { .. } => expand_clauses_rec(ExpandClausesRecArgs {
            clauses,
            idx: idx + 1,
            body,
            env,
            close_mode,
            in_try: true,
            yields,
            had_try_miss,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        }),
    }
}

struct EmitCompBodyArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    body: HirExprId,
    env: EnvId,
    close_mode: CloseMode,
    in_try: bool,
    yields: &'a0 mut Vec<CompYield>,
    had_try_miss: &'a1 mut bool,
    state: &'a2 mut EngineState<'a3, R>,
    unifier: &'a4 dyn Unifier,
    bound_checker: &'a5 B,
    closedness: &'a6 C,
    cycle_detector: &'a7 mut CD,
    default_resolver: &'a8 DR,
}

#[allow(clippy::too_many_arguments)]
fn emit_comp_body<R, B, C, CD, DR>(
    EmitCompBodyArgs {
        body,
        env,
        close_mode,
        in_try,
        yields,
        had_try_miss,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: EmitCompBodyArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    if let HirExpr::Struct { struct_id, span } = state.hir.expr(body).clone() {
        if in_try {
            let probe = state.arena.alloc_vertex(Vertex::new(span));
            eval_struct_recipes_with_policies(EvalStructRecipesWithPoliciesArgs {
                target_vid: probe,
                recipes: &[(struct_id, env, close_mode, span, false, false)],
                extra_struct_vals: &[],
                span,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            materialize_vertex_with_policies(MaterializeVertexWithPoliciesArgs {
                id: probe,
                depth: 0,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            if has_optional_miss_recursive(&state.arena.vertex(probe).value, &state.arena) {
                *had_try_miss = true;
                return;
            }
        }
        yields.push(CompYield::HirStruct {
            struct_id,
            env,
            close_mode,
        });
    } else {
        let vid = eval_expr_with_policies(EvalExprWithPoliciesArgs {
            expr_id: body,
            env,
            close_mode,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        });
        if in_try {
            if let VertexValue::Bottom(b) = &state.arena.vertex(vid).value
                && b.optional_miss
            {
                *had_try_miss = true;
                return;
            }
            if has_optional_miss_recursive(&state.arena.vertex(vid).value, &state.arena) {
                *had_try_miss = true;
                return;
            }
        }
        yields.push(CompYield::Vertex(vid));
    }
}

fn has_optional_miss_recursive(val: &VertexValue, arena: &EvalArena) -> bool {
    match val {
        VertexValue::Bottom(b) => b.optional_miss,
        VertexValue::Struct(st) => st.fields.iter().any(|f| {
            f.constraint != FieldConstraint::Optional
                && has_optional_miss_recursive(&arena.vertex(f.value).value, arena)
        }),
        VertexValue::List(l) => l
            .elems
            .iter()
            .any(|&e| has_optional_miss_recursive(&arena.vertex(e).value, arena)),
        _ => false,
    }
}

// ============================================================================
// Deep Materialization (with Cycle & Structural Cycle Guard)
// ============================================================================

fn embeds_default(field: &Vertex, hir: &HirArena) -> bool {
    field.conjuncts.iter().any(|conjunct| {
        let sid = match conjunct.source {
            ConjunctSource::Struct(sid) => sid,
            ConjunctSource::Expr(expr) => match hir.expr(expr) {
                HirExpr::Struct { struct_id, .. } => *struct_id,
                _ => return false,
            },
            _ => return false,
        };
        let embeddings = hir.hir_struct(sid).embeddings;
        hir.expr_list(embeddings).iter().any(|&expr| {
            matches!(
                hir.expr(expr),
                HirExpr::Disjunction {
                    has_defaults: true,
                    ..
                }
            )
        })
    })
}

/// Arguments for [`materialize_vertex_with_policies`].
pub struct MaterializeVertexWithPoliciesArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    /// The `id` argument.
    pub id: VertexId,
    /// The `depth` argument.
    pub depth: usize,
    /// The `state` argument.
    pub state: &'a0 mut EngineState<'a1, R>,
    /// The `unifier` argument.
    pub unifier: &'a2 dyn Unifier,
    /// The `bound_checker` argument.
    pub bound_checker: &'a3 B,
    /// The `closedness` argument.
    pub closedness: &'a4 C,
    /// The `cycle_detector` argument.
    pub cycle_detector: &'a5 mut CD,
    /// The `default_resolver` argument.
    pub default_resolver: &'a6 DR,
}

/// What `close(value)` closes a value with.
struct Closer<'s, 'a, R: StdlibRegistry, C: ClosednessPolicy> {
    state: &'s mut EngineState<'a, R>,
    closedness: &'s C,
    span: Span,
}

impl<R: StdlibRegistry, C: ClosednessPolicy> Closer<'_, '_, R, C> {
    /// `close(value)`: a struct is closed, and so is each struct of a
    /// disjunction (`close(*{} | 0)` closes the default `{}`).
    fn close(&mut self, mut value: VertexValue) -> VertexValue {
        let VertexValue::Disjunction(data) = &value else {
            self.closedness
                .apply_close(&mut value, &self.state.arena, self.span);
            return value;
        };
        let mut closed = (**data).clone();
        let mut default_vertex = None;
        for branch in &mut closed.variants {
            let original = branch.vertex;
            let inner = self.state.arena.vertex(original).value.clone();
            let inner = self.close(inner);
            branch.vertex = self.state.arena.alloc_val(inner, self.span);
            if closed.default_vertex == Some(original) {
                default_vertex = Some(branch.vertex);
            }
        }
        if closed.default_vertex.is_some() {
            closed.default_vertex = default_vertex;
        }
        VertexValue::Disjunction(Arc::new(closed))
    }
}

/// Materializes `id` and also evaluates the optional fields (`x?: int`) below
/// it. A schema handed to a validating builtin (`json.Validate`,
/// `list.MatchN`) is read field by field, optional ones included; materializing
/// leaves those unevaluated, which makes `x?: int` accept anything.
#[allow(clippy::too_many_arguments)]
pub fn materialize_with_optional_fields<R, B, C, CD, DR>(
    MaterializeVertexWithPoliciesArgs {
        id,
        depth,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: MaterializeVertexWithPoliciesArgs<'_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    materialize_vertex_with_policies(MaterializeVertexWithPoliciesArgs {
        id,
        depth,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    });
    let mut seen = std::collections::HashSet::new();
    let mut pending = vec![id];
    while let Some(vertex) = pending.pop() {
        if !seen.insert(vertex) {
            continue;
        }
        match state.arena.vertex(vertex).value.clone() {
            VertexValue::Struct(data) => {
                for slot in &data.fields {
                    if slot.constraint == FieldConstraint::Optional {
                        materialize_vertex_with_policies(MaterializeVertexWithPoliciesArgs {
                            id: slot.value,
                            depth: depth + 1,
                            state,
                            unifier,
                            bound_checker,
                            closedness,
                            cycle_detector,
                            default_resolver,
                        });
                    }
                    pending.push(slot.value);
                }
            }
            VertexValue::List(list) => pending.extend(list.elems.iter().copied()),
            _ => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn materialize_vertex_with_policies<R, B, C, CD, DR>(
    MaterializeVertexWithPoliciesArgs {
        id,
        depth,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: MaterializeVertexWithPoliciesArgs<'_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    enum MatFullItem {
        Struct(Arc<StructData>),
        List(Arc<ListData>),
        Disj(Option<VertexId>),
    }

    if depth > 1024 || state.cancel.is_cancelled() {
        return;
    }
    let spec_before = state.speculative_hits;
    let can_memo_mat = state.pending_cycle_checks.is_empty()
        && (state.speculative_redirects.is_empty() || spec_before == 0)
        && state.transient_cycles.is_empty()
        && !state
            .eval_delegations
            .iter()
            .any(|&(c, p)| c == id || p == id);
    if can_memo_mat {
        let v = state.arena.vertex(id);
        if v.state == EvalState::Evaluated && (v.mat_flags & crate::graph::MAT_FULL) != 0 {
            return;
        }
    }
    eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
        id,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    });

    if !matches!(
        state.arena.vertex(id).value,
        VertexValue::Struct(_) | VertexValue::List(_) | VertexValue::Disjunction(_)
    ) {
        if can_memo_mat
            && state.speculative_hits == spec_before
            && state.transient_cycles.is_empty()
            && state.pending_cycle_checks.is_empty()
            && state.arena.vertex(id).state == EvalState::Evaluated
        {
            let no_hard = !matches!(
                &state.arena.vertex(id).value,
                VertexValue::Bottom(b) if b.is_hard_error()
            );
            let mut flags = crate::graph::MAT_FULL | crate::graph::MAT_REGULAR;
            if no_hard {
                flags |= crate::graph::MAT_NO_HARD_BOTTOM;
            }
            state.arena.vertex_mut(id).mat_flags |= flags;
        }
        return;
    }

    let span = state.arena.vertex(id).span;
    let origin_structs = state.arena.vertex(id).origin_structs.clone();
    let conj_count = state.arena.vertex(id).conjuncts.len();
    let conj_key = if origin_structs.is_empty() {
        0
    } else {
        compute_conjunct_key(&state.arena.vertex(id).conjuncts, state)
    };

    if let Err(cyc) =
        cycle_detector.enter_struct_path_with_key(CycleDetectorEnterStructPathWithKeyArgs {
            struct_vertex: id,
            origin_structs: &origin_structs,
            conjunct_count: conj_count,
            conjunct_key: conj_key,
            span,
        })
    {
        let vm = state.arena.vertex_mut(id);
        vm.value = VertexValue::Bottom(cyc);
        vm.mat_flags = 0;
        return;
    }

    let mut did_full = true;
    let item = match &state.arena.vertex(id).value {
        VertexValue::Struct(st) => MatFullItem::Struct(Arc::clone(st)),
        VertexValue::List(list) => MatFullItem::List(Arc::clone(list)),
        VertexValue::Disjunction(disj) => MatFullItem::Disj(disj.default_vertex),
        _ => unreachable!(),
    };
    match item {
        MatFullItem::Struct(st) => {
            // A default can embed a sibling whose child selects a field
            // of this struct. Install its shape before descending into that
            // sibling, so the back-reference sees a field, not a false cycle.
            for slot in &st.fields {
                let field = state.arena.vertex(slot.value);
                if slot.constraint == FieldConstraint::Optional
                    || field.state != EvalState::Unstarted
                {
                    continue;
                }
                if embeds_default(field, state.hir) {
                    eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
                        id: slot.value,
                        state,
                        unifier,
                        bound_checker,
                        closedness,
                        cycle_detector,
                        default_resolver,
                    });
                }
            }
            // Read a definition before materializing its instantiated copies.
            let definitions = st.fields.iter().filter(|f| f.label.is_definition());
            let data = st.fields.iter().filter(|f| !f.label.is_definition());
            for slot in definitions.chain(data) {
                if slot.constraint == FieldConstraint::Optional {
                    continue;
                }
                materialize_vertex_with_policies(MaterializeVertexWithPoliciesArgs {
                    id: slot.value,
                    depth: depth + 1,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                });
            }
        }
        MatFullItem::List(list) => {
            for &elem in &list.elems {
                materialize_vertex_with_policies(MaterializeVertexWithPoliciesArgs {
                    id: elem,
                    depth: depth + 1,
                    state,
                    unifier,
                    bound_checker,
                    closedness,
                    cycle_detector,
                    default_resolver,
                });
            }
        }
        MatFullItem::Disj(Some(dv)) => {
            materialize_vertex_with_policies(MaterializeVertexWithPoliciesArgs {
                id: dv,
                depth: depth + 1,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
        }
        MatFullItem::Disj(None) => {}
    }
    if depth >= 1024 {
        did_full = false;
    }

    cycle_detector.exit_struct_path();
    if can_memo_mat
        && did_full
        && state.speculative_hits == spec_before
        && state.transient_cycles.is_empty()
        && state.pending_cycle_checks.is_empty()
        && state.arena.vertex(id).state == EvalState::Evaluated
    {
        let no_hard =
            !crate::lattice::has_hard_bottom_recursive(&state.arena.vertex(id).value, &state.arena);
        let mut flags = crate::graph::MAT_FULL | crate::graph::MAT_REGULAR;
        if no_hard {
            flags |= crate::graph::MAT_NO_HARD_BOTTOM;
        }
        state.arena.vertex_mut(id).mat_flags |= flags;
    }
}

// A successful alternative suppresses all custom errors. Only when every
// alternative has failed do we need to inspect fields after the first
// conflict. This keeps the normal short-circuit path for recursive schemas.
/// Arguments for [`normalize_checked_disjunction`].
pub struct NormalizeCheckedDisjunctionArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    /// The `branches` argument.
    pub branches: Vec<(bool, VertexId)>,
    /// The `has_defaults` argument.
    pub has_defaults: bool,
    /// The `span` argument.
    pub span: Span,
    /// The `state` argument.
    pub state: &'a0 mut EngineState<'a1, R>,
    /// The `unifier` argument.
    pub unifier: &'a2 dyn Unifier,
    /// The `bound_checker` argument.
    pub bound_checker: &'a3 B,
    /// The `closedness` argument.
    pub closedness: &'a4 C,
    /// The `cycle_detector` argument.
    pub cycle_detector: &'a5 mut CD,
    /// The `default_resolver` argument.
    pub default_resolver: &'a6 DR,
}

#[allow(clippy::too_many_arguments)]
pub fn normalize_checked_disjunction<R, B, C, CD, DR>(
    NormalizeCheckedDisjunctionArgs {
        branches,
        has_defaults,
        span,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: NormalizeCheckedDisjunctionArgs<'_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) -> VertexValue
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    if state.hir.uses_error()
        && branches.iter().all(|&(_, vid)| {
            crate::lattice::has_any_hard_or_immediate_bottom(
                &state.arena.vertex(vid).value,
                &state.arena,
            )
        })
    {
        for &(_, vid) in &branches {
            materialize_vertex_with_policies(MaterializeVertexWithPoliciesArgs {
                id: vid,
                depth: 0,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
        }
        let mut pending: Vec<_> = branches.iter().rev().map(|&(_, vid)| vid).collect();
        let mut seen = rustc_hash::FxHashSet::default();
        let mut messages = Vec::new();
        while let Some(vid) = pending.pop() {
            if !seen.insert(vid) {
                continue;
            }
            match &state.arena.vertex(vid).value {
                VertexValue::Bottom(err) if err.is_custom => messages.push(err),
                VertexValue::Struct(st) => pending.extend(
                    st.fields
                        .iter()
                        .rev()
                        .filter(|f| f.constraint != FieldConstraint::Optional)
                        .map(|f| f.value),
                ),
                VertexValue::List(list) => pending.extend(list.elems.iter().rev().copied()),
                _ => {}
            }
        }
        if let Some(first) = messages.first() {
            let text = messages
                .iter()
                .map(|e| e.message.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            return VertexValue::Bottom(BottomPayload::custom(text, first.span));
        }
    }
    default_resolver.normalize_disjunction_with_interner(
        DefaultResolverNormalizeDisjunctionWithInternerArgs {
            branches,
            is_marked_disjunction: has_defaults,
            arena: &mut state.arena,
            interner: state.hir.interner(),
            span,
        },
    )
}

/// Arguments for [`materialize_regular_for_disjunction`].
pub struct MaterializeRegularForDisjunctionArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    /// The `id` argument.
    pub id: VertexId,
    /// The `depth` argument.
    pub depth: usize,
    /// The `state` argument.
    pub state: &'a0 mut EngineState<'a1, R>,
    /// The `unifier` argument.
    pub unifier: &'a2 dyn Unifier,
    /// The `bound_checker` argument.
    pub bound_checker: &'a3 B,
    /// The `closedness` argument.
    pub closedness: &'a4 C,
    /// The `cycle_detector` argument.
    pub cycle_detector: &'a5 mut CD,
    /// The `default_resolver` argument.
    pub default_resolver: &'a6 DR,
}

#[allow(clippy::too_many_arguments)]
pub fn materialize_regular_for_disjunction<R, B, C, CD, DR>(
    MaterializeRegularForDisjunctionArgs {
        id,
        depth,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: MaterializeRegularForDisjunctionArgs<'_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    let prev_cur = state.current_eval_vertex.take();
    materialize_regular_for_disjunction_inner(MaterializeRegularForDisjunctionInnerArgs {
        id,
        depth,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    });
    state.current_eval_vertex = prev_cur;
}

struct MaterializeRegularForDisjunctionInnerArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    id: VertexId,
    depth: usize,
    state: &'a0 mut EngineState<'a1, R>,
    unifier: &'a2 dyn Unifier,
    bound_checker: &'a3 B,
    closedness: &'a4 C,
    cycle_detector: &'a5 mut CD,
    default_resolver: &'a6 DR,
}

#[allow(clippy::too_many_arguments)]
fn materialize_regular_for_disjunction_inner<R, B, C, CD, DR>(
    MaterializeRegularForDisjunctionInnerArgs {
        id,
        depth,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: MaterializeRegularForDisjunctionInnerArgs<'_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    enum MatRegItem {
        Struct(Arc<StructData>),
        List(Arc<ListData>),
    }

    if depth > 1024 || state.cancel.is_cancelled() {
        return;
    }
    let spec_before = state.speculative_hits;
    let can_memo_mat = state.pending_cycle_checks.is_empty()
        && (state.speculative_redirects.is_empty() || spec_before == 0)
        && state.transient_cycles.is_empty()
        && !state
            .eval_delegations
            .iter()
            .any(|&(c, p)| c == id || p == id);
    if can_memo_mat {
        let v = state.arena.vertex(id);
        if v.state == EvalState::Evaluated && (v.mat_flags & crate::graph::MAT_REGULAR) != 0 {
            return;
        }
    }
    eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
        id,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    });

    if !matches!(
        state.arena.vertex(id).value,
        VertexValue::Struct(_) | VertexValue::List(_)
    ) {
        if can_memo_mat
            && state.speculative_hits == spec_before
            && state.transient_cycles.is_empty()
            && state.pending_cycle_checks.is_empty()
            && state.arena.vertex(id).state == EvalState::Evaluated
        {
            let no_hard = !matches!(
                &state.arena.vertex(id).value,
                VertexValue::Bottom(b) if b.is_hard_error()
            );
            let mut flags = crate::graph::MAT_REGULAR;
            if no_hard {
                flags |= crate::graph::MAT_NO_HARD_BOTTOM;
            }
            state.arena.vertex_mut(id).mat_flags |= flags;
        }
        return;
    }

    let span = state.arena.vertex(id).span;
    let origin_structs = state.arena.vertex(id).origin_structs.clone();
    let conj_count = state.arena.vertex(id).conjuncts.len();
    let conj_key = if origin_structs.is_empty() {
        0
    } else {
        compute_conjunct_key(&state.arena.vertex(id).conjuncts, state)
    };
    if cycle_detector.is_visiting_struct(id) {
        return;
    }
    if let Err(cyc) =
        cycle_detector.enter_struct_path_with_key(CycleDetectorEnterStructPathWithKeyArgs {
            struct_vertex: id,
            origin_structs: &origin_structs,
            conjunct_count: conj_count,
            conjunct_key: conj_key,
            span,
        })
    {
        let vm = state.arena.vertex_mut(id);
        vm.value = VertexValue::Bottom(cyc);
        vm.mat_flags = 0;
        return;
    }

    let mut early_break = false;
    let item = match &state.arena.vertex(id).value {
        VertexValue::Struct(st) => MatRegItem::Struct(Arc::clone(st)),
        VertexValue::List(list) => MatRegItem::List(Arc::clone(list)),
        _ => unreachable!(),
    };
    match item {
        MatRegItem::Struct(st) => {
            // Check shared discriminants before descending into the arm.
            // A non-regular tag such as #type can rule out the arm too.
            let mut discriminants = SmallVec::<[VertexId; 2]>::new();
            let mut rest = SmallVec::<[VertexId; 8]>::new();
            for slot in &st.fields {
                if slot.constraint == FieldConstraint::Optional {
                    continue;
                }
                if state.arena.vertex(slot.value).conjuncts.len() > 1 {
                    discriminants.push(slot.value);
                } else if slot.label.is_regular() {
                    rest.push(slot.value);
                }
            }
            for child in discriminants.into_iter().chain(rest) {
                materialize_regular_for_disjunction_inner(
                    MaterializeRegularForDisjunctionInnerArgs {
                        id: child,
                        depth: depth + 1,
                        state,
                        unifier,
                        bound_checker,
                        closedness,
                        cycle_detector,
                        default_resolver,
                    },
                );
                if (state.arena.vertex(child).mat_flags & crate::graph::MAT_NO_HARD_BOTTOM) == 0
                    && crate::lattice::has_hard_bottom_recursive(
                        &state.arena.vertex(child).value,
                        &state.arena,
                    )
                {
                    early_break = true;
                    break;
                }
            }
        }
        MatRegItem::List(list) => {
            for &elem in &list.elems {
                materialize_regular_for_disjunction_inner(
                    MaterializeRegularForDisjunctionInnerArgs {
                        id: elem,
                        depth: depth + 1,
                        state,
                        unifier,
                        bound_checker,
                        closedness,
                        cycle_detector,
                        default_resolver,
                    },
                );
                if (state.arena.vertex(elem).mat_flags & crate::graph::MAT_NO_HARD_BOTTOM) == 0
                    && crate::lattice::has_hard_bottom_recursive(
                        &state.arena.vertex(elem).value,
                        &state.arena,
                    )
                {
                    early_break = true;
                    break;
                }
            }
        }
    }

    cycle_detector.exit_struct_path();
    if can_memo_mat
        && !early_break
        && depth < 1024
        && state.speculative_hits == spec_before
        && state.transient_cycles.is_empty()
        && state.pending_cycle_checks.is_empty()
        && state.arena.vertex(id).state == EvalState::Evaluated
    {
        let no_hard =
            !crate::lattice::has_hard_bottom_recursive(&state.arena.vertex(id).value, &state.arena);
        let mut flags = crate::graph::MAT_REGULAR;
        if no_hard {
            flags |= crate::graph::MAT_NO_HARD_BOTTOM;
        }
        state.arena.vertex_mut(id).mat_flags |= flags;
    }
}

// ============================================================================
// Helper Functions
// ============================================================================

/// Comprehension bindings and aliases introduce names without changing self.
pub fn enclosing_value(mut env: EnvId, arena: &EvalArena) -> Option<VertexId> {
    loop {
        let frame = arena.env(env);
        if matches!(
            frame.kind,
            ScopeKind::Struct | ScopeKind::List | ScopeKind::PackageRoot
        ) {
            return frame.vertex;
        }
        env = frame.parent?;
    }
}

#[inline]
pub fn walk_env_depth(mut env: EnvId, depth: u16, arena: &EvalArena) -> Option<EnvId> {
    let mut remaining = depth;
    loop {
        let frame = arena.env(env);
        if frame.kind != ScopeKind::List {
            if remaining == 0 {
                return Some(env);
            }
            remaining -= 1;
        }
        env = frame.parent?;
    }
}

#[inline]
pub fn current_allow_siblings<R>(mut env: EnvId, state: &EngineState<'_, R>) -> bool {
    loop {
        let frame = state.arena.env(env);
        if let Some(ep) = frame.eval_pkg {
            return state.packages[ep].allow_embedding_siblings;
        }
        let Some(p) = frame.parent else {
            return true;
        };
        env = p;
    }
}

/// Arguments for [`lookup_let_slot`].
pub struct LookupLetSlotArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    /// The `env` argument.
    pub env: EnvId,
    /// The `slot` argument.
    pub slot: u32,
    /// The `span` argument.
    pub span: Span,
    /// The `state` argument.
    pub state: &'a0 mut EngineState<'a1, R>,
    /// The `unifier` argument.
    pub unifier: &'a2 dyn Unifier,
    /// The `bound_checker` argument.
    pub bound_checker: &'a3 B,
    /// The `closedness` argument.
    pub closedness: &'a4 C,
    /// The `cycle_detector` argument.
    pub cycle_detector: &'a5 mut CD,
    /// The `default_resolver` argument.
    pub default_resolver: &'a6 DR,
}

#[allow(clippy::too_many_arguments)]
pub fn lookup_let_slot<R, B, C, CD, DR>(
    LookupLetSlotArgs {
        env,
        slot,
        span,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: LookupLetSlotArgs<'_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) -> VertexId
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    let src = state
        .arena
        .env(env)
        .lets
        .iter()
        .find_map(|(s, src)| (*s == slot).then(|| src.clone()));
    match src {
        Some(SlotSource::Vertex(vid)) => {
            eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
                id: vid,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            vid
        }
        Some(SlotSource::String(s)) => state.arena.alloc_val(VertexValue::string(s), span),
        Some(SlotSource::Int(i)) => state.arena.alloc_val(VertexValue::int(i), span),
        Some(SlotSource::LetExpr {
            cached: Some(cid), ..
        }) => {
            eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
                id: cid,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            cid
        }
        Some(SlotSource::LetExpr {
            cached: None,
            evaluating: true,
            ..
        }) => state.arena.alloc_val(
            VertexValue::bottom(BottomKind::Cycle, "cycle in let binding", span),
            span,
        ),
        Some(SlotSource::LetExpr {
            expr,
            cached: None,
            evaluating: false,
        }) => {
            if let Some(SlotSource::LetExpr { evaluating, .. }) =
                state.arena.env_mut(env).find_let_mut(slot)
            {
                *evaluating = true;
            }
            let vid = eval_expr_with_policies(EvalExprWithPoliciesArgs {
                expr_id: expr,
                env,
                close_mode: CloseMode::Open,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            if let Some(SlotSource::LetExpr {
                cached, evaluating, ..
            }) = state.arena.env_mut(env).find_let_mut(slot)
            {
                *evaluating = false;
                *cached = Some(vid);
            }
            vid
        }
        _ => state.arena.alloc_val(
            VertexValue::bottom(BottomKind::Incomplete, "unbound let slot", span),
            span,
        ),
    }
}

struct LookupAliasSlotArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, R, B, C, CD, DR>
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    env: EnvId,
    slot: u32,
    span: Span,
    state: &'a0 mut EngineState<'a1, R>,
    unifier: &'a2 dyn Unifier,
    bound_checker: &'a3 B,
    closedness: &'a4 C,
    cycle_detector: &'a5 mut CD,
    default_resolver: &'a6 DR,
}

#[allow(clippy::too_many_arguments)]
#[expect(
    clippy::match_same_arms,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn lookup_alias_slot<R, B, C, CD, DR>(
    LookupAliasSlotArgs {
        env,
        slot,
        span,
        state,
        unifier,
        bound_checker,
        closedness,
        cycle_detector,
        default_resolver,
    }: LookupAliasSlotArgs<'_, '_, '_, '_, '_, '_, '_, R, B, C, CD, DR>,
) -> VertexId
where
    R: StdlibRegistry,
    B: BoundChecker,
    C: ClosednessPolicy,
    CD: CycleDetector,
    DR: DefaultResolver,
{
    let src = state
        .arena
        .env(env)
        .aliases
        .iter()
        .find_map(|(s, src)| (*s == slot).then(|| src.clone()));
    match src {
        Some(SlotSource::Vertex(vid)) => {
            eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
                id: vid,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            vid
        }
        Some(SlotSource::String(s)) => state.arena.alloc_val(VertexValue::string(s), span),
        Some(SlotSource::Int(i)) => state.arena.alloc_val(VertexValue::int(i), span),
        Some(SlotSource::FieldLabel(s)) => state.arena.alloc_val(VertexValue::string(s), span),
        Some(SlotSource::FieldValue {
            struct_vertex,
            label,
        }) => eval_struct_field_lookup(EvalStructFieldLookupArgs {
            struct_vertex,
            label,
            as_selector: false,
            span,
            state,
            unifier,
            bound_checker,
            closedness,
            cycle_detector,
            default_resolver,
        }),
        Some(SlotSource::DynamicAlias {
            struct_vertex,
            dyn_idx,
            is_label,
        }) => {
            eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
                id: struct_vertex,
                state,
                unifier,
                bound_checker,
                closedness,
                cycle_detector,
                default_resolver,
            });
            if let VertexValue::Struct(st) = &state.arena.vertex(struct_vertex).value
                && let Some(df) = st.dynamic_fields.get(dyn_idx)
            {
                if is_label {
                    if let Some(k) = &df.resolved_key {
                        return state
                            .arena
                            .alloc_val(VertexValue::string(k.clone()), df.span);
                    }
                } else if let Some(vid) = df.resolved_vertex {
                    eval_vertex_with_policies(EvalVertexWithPoliciesArgs {
                        id: vid,
                        state,
                        unifier,
                        bound_checker,
                        closedness,
                        cycle_detector,
                        default_resolver,
                    });
                    return vid;
                }
            }
            state.arena.alloc_val(
                VertexValue::bottom(BottomKind::Incomplete, "unresolved dynamic alias", span),
                span,
            )
        }
        _ => state.arena.alloc_val(
            VertexValue::bottom(BottomKind::Incomplete, "unbound alias slot", span),
            span,
        ),
    }
}

pub fn eval_universe(sym: UniverseSymbol) -> VertexValue {
    let span = Span::dummy();
    match sym {
        UniverseSymbol::SelfValue => VertexValue::bottom(
            BottomKind::Incomplete,
            "self requires an enclosing value",
            span,
        ),
        UniverseSymbol::Top => VertexValue::Top,
        UniverseSymbol::Null => VertexValue::Null,
        UniverseSymbol::True => VertexValue::Bool(Some(true)),
        UniverseSymbol::False => VertexValue::Bool(Some(false)),
        UniverseSymbol::Bool => VertexValue::Bool(None),
        UniverseSymbol::Int => VertexValue::int_type(),
        UniverseSymbol::Float => VertexValue::float_type(),
        UniverseSymbol::Number => VertexValue::number_type(),
        UniverseSymbol::String => VertexValue::string_type(),
        UniverseSymbol::Bytes => VertexValue::bytes_type(),
        UniverseSymbol::Rune => int_range_type("0", "1114111", span),
        UniverseSymbol::Uint => int_lower_type("0", span),
        UniverseSymbol::Uint8 => int_range_type("0", "255", span),
        UniverseSymbol::Uint16 => int_range_type("0", "65535", span),
        UniverseSymbol::Uint32 => int_range_type("0", "4294967295", span),
        UniverseSymbol::Uint64 => int_range_type("0", "18446744073709551615", span),
        UniverseSymbol::Uint128 => {
            int_range_type("0", "340282366920938463463374607431768211455", span)
        }
        UniverseSymbol::Int8 => int_range_type("-128", "127", span),
        UniverseSymbol::Int16 => int_range_type("-32768", "32767", span),
        UniverseSymbol::Int32 => int_range_type("-2147483648", "2147483647", span),
        UniverseSymbol::Int64 => {
            int_range_type("-9223372036854775808", "9223372036854775807", span)
        }
        UniverseSymbol::Int128 => int_range_type(
            "-170141183460469231731687303715884105728",
            "170141183460469231731687303715884105727",
            span,
        ),
        UniverseSymbol::Float32 => float_range_type(
            "-3.40282346638528859811704183484516925440e+38",
            "3.40282346638528859811704183484516925440e+38",
            span,
        ),
        UniverseSymbol::Float64 => float_range_type(
            "-1.797693134862315708145274237317043567981e+308",
            "1.797693134862315708145274237317043567981e+308",
            span,
        ),
        UniverseSymbol::Len
        | UniverseSymbol::MatchN
        | UniverseSymbol::Close
        | UniverseSymbol::And
        | UniverseSymbol::Or
        | UniverseSymbol::Div
        | UniverseSymbol::Mod
        | UniverseSymbol::Quo
        | UniverseSymbol::Rem
        | UniverseSymbol::Error => VertexValue::Builtin(BuiltinTarget::UniverseFn(sym)),
    }
}

struct EvalImportArgs<'a0, 'a1, R: StdlibRegistry> {
    import_id: u32,
    env: EnvId,
    span: Span,
    state: &'a0 EngineState<'a1, R>,
}

fn eval_import<R: StdlibRegistry>(
    EvalImportArgs {
        import_id,
        env,
        span,
        state,
    }: EvalImportArgs<'_, '_, R>,
) -> VertexValue {
    let imp = *state.hir.import_by_raw(import_id);
    let base_path = state.hir.str(imp.import_path);
    let lookup_key = match imp.pkg_qualifier {
        Some(q) => format!("{base_path}:{}", state.hir.str(q)),
        None => base_path.to_string(),
    };

    let mut cur = env;
    loop {
        let frame = state.arena.env(cur);
        if let Some(pkg_idx) = frame.eval_pkg {
            if let Some(entry) = state.packages[pkg_idx]
                .import_targets
                .get(&lookup_key)
                .or_else(|| state.packages[pkg_idx].import_targets.get(base_path))
            {
                match entry {
                    crate::graph::ResolvedImportEntry::Stdlib(path) => {
                        return VertexValue::Builtin(BuiltinTarget::StdlibPkg {
                            import_path: path.clone(),
                        });
                    }
                    crate::graph::ResolvedImportEntry::Package(target_idx) => {
                        let target_root = state.packages[*target_idx].root_vertex;
                        return VertexValue::Builtin(BuiltinTarget::CuePackage {
                            pkg_idx: *target_idx,
                            root_vertex: target_root,
                        });
                    }
                }
            }
            break;
        }
        let Some(p) = frame.parent else { break };
        cur = p;
    }

    if state.stdlib.has_package(base_path) {
        return VertexValue::Builtin(BuiltinTarget::StdlibPkg {
            import_path: base_path.to_string(),
        });
    }

    VertexValue::bottom(
        BottomKind::EvalError,
        format!("imported package '{lookup_key}' not found"),
        span,
    )
}

fn int_lower_type(lo: &str, span: Span) -> VertexValue {
    let lo_i = parse_cue_int(lo).unwrap_or_else(|_| CueInt::zero());
    VertexValue::Int {
        concrete: None,
        bounds: vec![BoundConstraint {
            op: BoundOp::Ge,
            rhs: BoundRhs::Int(lo_i),
            span,
        }],
        validators: Vec::new(),
    }
}

fn int_range_type(lo: &str, hi: &str, span: Span) -> VertexValue {
    let lo_i = parse_cue_int(lo).unwrap_or_else(|_| CueInt::zero());
    let hi_i = parse_cue_int(hi).unwrap_or_else(|_| CueInt::zero());
    VertexValue::Int {
        concrete: None,
        bounds: vec![
            BoundConstraint {
                op: BoundOp::Ge,
                rhs: BoundRhs::Int(lo_i),
                span,
            },
            BoundConstraint {
                op: BoundOp::Le,
                rhs: BoundRhs::Int(hi_i),
                span,
            },
        ],
        validators: Vec::new(),
    }
}

fn float_range_type(lo: &str, hi: &str, span: Span) -> VertexValue {
    let lo_f = parse_cue_float(lo).unwrap_or_else(|_| CueFloat::from_cue_int(&CueInt::zero()));
    let hi_f = parse_cue_float(hi).unwrap_or_else(|_| CueFloat::from_cue_int(&CueInt::zero()));
    VertexValue::Float {
        concrete: None,
        bounds: vec![
            BoundConstraint {
                op: BoundOp::Ge,
                rhs: BoundRhs::Float(lo_f),
                span,
            },
            BoundConstraint {
                op: BoundOp::Le,
                rhs: BoundRhs::Float(hi_f),
                span,
            },
        ],
        validators: Vec::new(),
    }
}

pub fn comprehension_tests_bottom(comp_id: HirComprehensionId, hir: &HirArena) -> bool {
    let comp = hir.comprehension(comp_id);
    for &cid in hir.clause_list(comp.clauses) {
        if let HirClause::If { cond, .. } = hir.clause(cid)
            && expr_has_bottom_test(*cond, hir)
        {
            return true;
        }
    }
    false
}

fn expr_has_bottom_test(expr_id: HirExprId, hir: &HirArena) -> bool {
    match hir.expr(expr_id) {
        HirExpr::Bottom(_) => true,
        HirExpr::Binary { lhs, rhs, .. } => {
            expr_has_bottom_test(*lhs, hir) || expr_has_bottom_test(*rhs, hir)
        }
        HirExpr::Unary { expr, .. } => expr_has_bottom_test(*expr, hir),
        _ => false,
    }
}

/// Arguments for [`resolve_tag_attr_value`].
pub struct ResolveTagAttrValueArgs<'a0, 'a1> {
    /// The `body` argument.
    pub body: &'a0 str,
    /// The `tags` argument.
    pub tags: &'a1 [TagBinding],
    /// The `inject_vars` argument.
    pub inject_vars: bool,
    /// The `span` argument.
    pub span: Span,
}

pub fn resolve_tag_attr_value(
    ResolveTagAttrValueArgs {
        body,
        tags,
        inject_vars,
        span,
    }: ResolveTagAttrValueArgs<'_, '_>,
) -> Option<VertexValue> {
    let mut parts = body.split(',').map(str::trim);
    let tag_name = parts.next().filter(|s| !s.is_empty())?;
    let mut ty = "string";
    let mut shorts: Vec<&str> = Vec::new();
    let mut var_name: Option<&str> = None;

    for opt in parts {
        if let Some(t) = opt.strip_prefix("type=") {
            ty = t.trim();
        } else if let Some(s) = opt.strip_prefix("short=") {
            shorts.extend(s.split('|').map(str::trim).filter(|x| !x.is_empty()));
        } else if let Some(v) = opt.strip_prefix("var=") {
            var_name = Some(v.trim());
        }
    }

    let mut matched_raw: Option<String> = None;
    let mut is_bool_flag = false;

    for t in tags {
        match t {
            TagBinding::KeyValue { key, value } if key == tag_name => {
                matched_raw = Some(value.clone());
                break;
            }
            TagBinding::Flag { key } if key == tag_name => {
                if ty == "bool" {
                    is_bool_flag = true;
                } else {
                    matched_raw = Some(String::new());
                }
            }
            TagBinding::Flag { key } if shorts.contains(&key.as_str()) => {
                matched_raw = Some(key.clone());
            }
            _ => {}
        }
    }

    if is_bool_flag {
        return Some(VertexValue::Bool(Some(true)));
    }

    if matched_raw.is_none()
        && inject_vars
        && let Some(vn) = var_name
    {
        matched_raw = resolve_builtin_tag_var(vn);
    }

    let raw_val = matched_raw?;
    let parsed = match ty {
        "bool" => match raw_val.as_str() {
            "true" | "" => VertexValue::Bool(Some(true)),
            "false" => VertexValue::Bool(Some(false)),
            _ => VertexValue::bottom(
                BottomKind::EvalError,
                format!("invalid bool tag value '{raw_val}' for '@tag({tag_name})'"),
                span,
            ),
        },
        "int" => match parse_cue_int(&raw_val) {
            Ok(i) => VertexValue::int(i),
            Err(e) => VertexValue::bottom(
                BottomKind::EvalError,
                format!("invalid int tag value '{raw_val}': {e}"),
                span,
            ),
        },
        "float" => match parse_cue_float(&raw_val) {
            Ok(f) => VertexValue::float(f),
            Err(e) => VertexValue::bottom(
                BottomKind::EvalError,
                format!("invalid float tag value '{raw_val}': {e}"),
                span,
            ),
        },
        "number" => match parse_cue_number(&raw_val) {
            Ok(CueNumber::Int(i)) => VertexValue::int(i),
            Ok(CueNumber::Float(f)) => VertexValue::float(f),
            Err(e) => VertexValue::bottom(
                BottomKind::EvalError,
                format!("invalid number tag value '{raw_val}': {e}"),
                span,
            ),
        },
        _ => VertexValue::string(match rscue_core::rawarg::lossy(&raw_val) {
            std::borrow::Cow::Owned(value) => value,
            std::borrow::Cow::Borrowed(_) => raw_val,
        }),
    };
    Some(parsed)
}

fn resolve_builtin_tag_var(var: &str) -> Option<String> {
    match var {
        "os" => Some(std::env::consts::OS.to_string()),
        "arch" => Some(std::env::consts::ARCH.to_string()),
        "cwd" => std::env::current_dir()
            .ok()
            .map(|p| p.to_string_lossy().into_owned()),
        "username" => std::env::var("USER")
            .or_else(|_| std::env::var("USERNAME"))
            .ok(),
        "hostname" => std::env::var("HOSTNAME").ok(),
        _ => None,
    }
}

/// Arguments for [`apply_inherited_closed_to_value`].
pub struct ApplyInheritedClosedToValueArgs<'a0, 'a1> {
    /// The `val` argument.
    pub val: &'a0 mut VertexValue,
    /// The `env` argument.
    pub env: EnvId,
    /// The `span` argument.
    pub span: Span,
    /// The `arena` argument.
    pub arena: &'a1 mut EvalArena,
}

pub fn apply_inherited_closed_to_value(
    ApplyInheritedClosedToValueArgs {
        val,
        env,
        span,
        arena,
    }: ApplyInheritedClosedToValueArgs<'_, '_>,
) {
    match val {
        VertexValue::Struct(st_arc) => {
            if !st_arc.has_ellipsis
                && !st_arc
                    .closed_sets
                    .iter()
                    .any(|cs| cs.from_enclosing_def && cs.def_env == Some(env))
            {
                let st = Arc::make_mut(st_arc);
                let allowed_fields: SmallVec<[LabelId; 8]> = st
                    .fields
                    .iter()
                    .filter(|f| f.label.is_regular())
                    .map(|f| f.label)
                    .collect();
                let patterns: SmallVec<[VertexId; 2]> =
                    st.patterns.iter().map(|p| p.pattern).collect();
                st.is_closed = true;
                st.closed_sets.push(crate::graph::ClosedSet {
                    allowed_fields,
                    patterns,
                    is_open: false,
                    definition: None,
                    close_call: None,
                    from_enclosing_def: true,
                    def_env: Some(env),
                    conjunct_env: Some(env),
                    closed_group: arena.env(env).closed_group,
                    parent_groups: SmallVec::new(),
                    span,
                });
            }
        }
        VertexValue::Disjunction(disj) => {
            let variants = disj.variants.clone();
            for b in &variants {
                let mut bv = arena.vertex(b.vertex).value.clone();
                apply_inherited_closed_to_value(ApplyInheritedClosedToValueArgs {
                    val: &mut bv,
                    env,
                    span,
                    arena,
                });
                let vm = arena.vertex_mut(b.vertex);
                vm.value = bv;
                vm.mat_flags = 0;
            }
        }
        _ => {}
    }
}
