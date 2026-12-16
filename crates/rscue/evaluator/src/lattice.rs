//! CUE lattice implementations: BoundChecker, Subsumer, ClosednessPolicy,
//! CycleDetector, DefaultResolver, and Unifier.

use crate::traits::{
    BoundCheckerCheckBoundArgs, CycleDetectorEnterStructPathArgs,
    CycleDetectorEnterStructPathWithKeyArgs, DefaultResolverNormalizeDisjunctionArgs,
};
use std::cmp::Ordering;
use std::sync::Arc;

use bigdecimal::RoundingMode;
use regex::Regex;
use rscue_core::{
    BottomKind, BoundOp, CueFloat, CueInt, CueNumber, CueNumericOps, FxInterner, Interner, LabelId,
    NumericOps, Span, ValidatorConstraint,
};
use rscue_hir::HirStructId;
use rscue_parser::FieldConstraint;
use rustc_hash::FxHashSet;
use smallvec::SmallVec;

use crate::error::BottomPayload;
use crate::graph::{
    BoundConstraint, BoundData, BoundRhs, ClosedSet, DisjunctBranch, DisjunctionData, EnvId,
    EvalArena, FieldSlot, ListData, StructData, VertexId, VertexValue, merge_field_constraint,
};
use crate::traits::{
    BoundChecker, BoundCheckerSimplifyBoundsArgs, ClosednessPolicy, CycleDetector, DefaultResolver,
    DefaultResolverNormalizeDisjunctionWithInternerArgs, Subsumer, Unifier, UnifierUnifyValuesArgs,
    UnifyHelper,
};
use crate::value_view::ArenaView;

/// The best hard bottom found so far: score, path segments and payload.
type BestBottom = (usize, SmallVec<[HardBottomSegment; 8]>, BottomPayload);

// ============================================================================
// CueBoundChecker
// ============================================================================

/// Default [`BoundChecker`] implementing exact numeric/string/bytes/regex bounds
/// and conjunction interval simplification (`>=0 & <=7 & >=3 & <=10` -> `>=3 & <=7`).
#[derive(Copy, Clone, Debug, Default)]
pub struct CueBoundChecker {
    /// When `true`, float bounds (`>1.0`) promote concrete `int` literals (`2 & >1.0 & <3.0 -> 2.0`).
    /// When `false` (default, matching Go `cue` v0.18.0), bounds constrain mathematical `number`
    /// values without changing `int` to `float`.
    pub promote_float_bounds: bool,
}

/// The `Promote` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Promote {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

impl CueBoundChecker {
    #[must_use]
    /// Returns the fn.
    pub const fn new() -> Self {
        Self {
            promote_float_bounds: false,
        }
    }

    #[must_use]
    /// Returns the fn.
    pub const fn with_float_promotion(promote: Promote) -> Self {
        let promote = matches!(promote, Promote::Yes);
        Self {
            promote_float_bounds: promote,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
/// The bound domain type.
pub enum BoundDomain {
    /// The any variant.
    Any,
    /// The number variant.
    Number,
    /// The string variant.
    String,
    /// The bytes variant.
    Bytes,
    /// The bool variant.
    Bool,
}

impl BoundDomain {
    #[must_use]
    /// Unifies.
    pub fn unify(self, other: Self) -> Option<Self> {
        match (self, other) {
            (Self::Any, x) | (x, Self::Any) => Some(x),
            (a, b) if a == b => Some(a),
            _ => None,
        }
    }
}

#[must_use]
/// Returns the bound domain.
#[expect(
    clippy::match_same_arms,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
pub fn bound_domain(b: &BoundConstraint) -> BoundDomain {
    match b.op {
        BoundOp::Match | BoundOp::NotMatch => BoundDomain::String,
        BoundOp::Lt | BoundOp::Le | BoundOp::Gt | BoundOp::Ge => match &b.rhs {
            BoundRhs::Int(_) | BoundRhs::Float(_) => BoundDomain::Number,
            BoundRhs::String(_) => BoundDomain::String,
            BoundRhs::Bytes(_) => BoundDomain::Bytes,
            _ => BoundDomain::Any,
        },
        BoundOp::Ne => match &b.rhs {
            BoundRhs::Null => BoundDomain::Any,
            BoundRhs::Bool(_) => BoundDomain::Bool,
            BoundRhs::Int(_) | BoundRhs::Float(_) => BoundDomain::Number,
            BoundRhs::String(_) => BoundDomain::String,
            BoundRhs::Bytes(_) => BoundDomain::Bytes,
            BoundRhs::Vertex(_) => BoundDomain::Any,
        },
    }
}

impl BoundChecker for CueBoundChecker {
    #[inline]
    fn promotes_float_bounds(&self) -> bool {
        self.promote_float_bounds
    }

    fn check_bound(
        &self,
        BoundCheckerCheckBoundArgs {
            bound,
            val,
            arena,
            span,
        }: BoundCheckerCheckBoundArgs<'_, '_, '_>,
    ) -> Result<(), BottomPayload> {
        if let VertexValue::Bottom(b) = val {
            return Err(b.clone());
        }
        if val.is_top() {
            return Ok(());
        }

        let ops = CueNumericOps::default();
        match bound.op {
            BoundOp::Ne => check_ne_bound(CheckNeBoundArgs {
                rhs: &bound.rhs,
                val,
                arena,
                ops,
                span,
            }),
            BoundOp::Lt | BoundOp::Le | BoundOp::Gt | BoundOp::Ge => {
                check_ord_bound(CheckOrdBoundArgs {
                    op: bound.op,
                    rhs: &bound.rhs,
                    val,
                    ops,
                    span,
                })
            }
            BoundOp::Match | BoundOp::NotMatch => {
                let pat = match &bound.rhs {
                    BoundRhs::String(s) => s.as_str(),
                    _ => {
                        return Err(BottomPayload::new(
                            BottomKind::EvalError,
                            "regex bound requires concrete string pattern",
                            span,
                        ));
                    }
                };
                match val {
                    VertexValue::String {
                        concrete: Some(s), ..
                    } => {
                        let matched = arena
                            .regex_cache
                            .is_match(pat, s)
                            .map_err(|e| BottomPayload::new(BottomKind::EvalError, e, span))?;
                        let ok = if bound.op == BoundOp::Match {
                            matched
                        } else {
                            !matched
                        };
                        if ok {
                            Ok(())
                        } else {
                            Err(BottomPayload::new(
                                BottomKind::Conflict,
                                format!("invalid value {s:?} (does not match {}{pat:?})", bound.op),
                                span,
                            ))
                        }
                    }
                    VertexValue::String { concrete: None, .. } => Ok(()),
                    other => Err(BottomPayload::new(
                        BottomKind::Conflict,
                        format!(
                            "conflicting values {} and {}{pat:?} (mismatched types)",
                            kind_label(other),
                            bound.op
                        ),
                        span,
                    )),
                }
            }
        }
    }

    fn simplify_bounds(
        &self,
        BoundCheckerSimplifyBoundsArgs {
            bounds,
            is_int_only,
            arena,
            span,
        }: BoundCheckerSimplifyBoundsArgs<'_, '_>,
    ) -> Result<Vec<BoundConstraint>, BottomPayload> {
        if bounds.is_empty() {
            return Ok(Vec::new());
        }
        let ops = CueNumericOps::default();

        let mut dom = BoundDomain::Any;
        for b in bounds {
            let bd = bound_domain(b);
            dom = dom.unify(bd).ok_or_else(|| {
                BottomPayload::new(BottomKind::Conflict, "conflicting bound types", span)
            })?;
        }

        let mut lower: Option<BoundConstraint> = None;
        let mut upper: Option<BoundConstraint> = None;
        let mut ne_bounds: Vec<BoundConstraint> = Vec::new();
        let mut regex_bounds: Vec<BoundConstraint> = Vec::new();

        for b in bounds {
            match b.op {
                BoundOp::Gt | BoundOp::Ge => {
                    lower = Some(match lower {
                        None => b.clone(),
                        Some(prev) => pick_tighter_lower(prev, b.clone(), ops)?,
                    });
                }
                BoundOp::Lt | BoundOp::Le => {
                    upper = Some(match upper {
                        None => b.clone(),
                        Some(prev) => pick_tighter_upper(prev, b.clone(), ops)?,
                    });
                }
                BoundOp::Ne => {
                    if !ne_bounds.iter().any(|prev| {
                        bound_rhs_equal(BoundRhsEqualArgs {
                            a: &prev.rhs,
                            b: &b.rhs,
                            arena,
                            ops,
                        })
                    }) {
                        ne_bounds.push(b.clone());
                    }
                }
                BoundOp::Match | BoundOp::NotMatch => {
                    if let BoundRhs::String(pat) = &b.rhs {
                        arena
                            .regex_cache
                            .validate(pat)
                            .map_err(|e| BottomPayload::new(BottomKind::EvalError, e, span))?;
                    }
                    if !regex_bounds.iter().any(|prev| {
                        prev.op == b.op
                            && bound_rhs_equal(BoundRhsEqualArgs {
                                a: &prev.rhs,
                                b: &b.rhs,
                                arena,
                                ops,
                            })
                    }) {
                        regex_bounds.push(b.clone());
                    }
                }
            }
        }

        if let (Some(lo), Some(hi)) = (&lower, &upper) {
            check_lower_upper_consistent(CheckLowerUpperConsistentArgs {
                lo,
                hi,
                is_int_only,
                ops,
                span,
            })?;
        }

        if let (Some(lo), Some(hi)) = (&lower, &upper)
            && lo.op == BoundOp::Ge
            && hi.op == BoundOp::Le
            && bound_rhs_cmp(&lo.rhs, &hi.rhs, ops) == Some(Ordering::Equal)
        {
            for neb in &ne_bounds {
                if bound_rhs_equal(BoundRhsEqualArgs {
                    a: &lo.rhs,
                    b: &neb.rhs,
                    arena,
                    ops,
                }) {
                    return Err(BottomPayload::new(
                        BottomKind::Conflict,
                        "conflicting bounds: equality contradicts != bound",
                        span,
                    ));
                }
            }
        }

        let mut result = Vec::with_capacity(bounds.len());
        if let Some(lo) = lower {
            result.push(lo);
        }
        if let Some(hi) = upper {
            result.push(hi);
        }
        result.extend(ne_bounds);
        result.extend(regex_bounds);
        Ok(result)
    }

    fn compile_regex(&self, pattern: &str, arena: &mut EvalArena) -> Result<Regex, String> {
        arena.regex_cache.compile(pattern)
    }
}

struct CheckNeBoundArgs<'a0, 'a1, 'a2> {
    rhs: &'a0 BoundRhs,
    val: &'a1 VertexValue,
    arena: &'a2 EvalArena,
    ops: CueNumericOps,
    span: Span,
}

fn check_ne_bound(
    CheckNeBoundArgs {
        rhs,
        val,
        arena,
        ops,
        span,
    }: CheckNeBoundArgs<'_, '_, '_>,
) -> Result<(), BottomPayload> {
    match rhs {
        BoundRhs::Null => {
            if matches!(val, VertexValue::Null) {
                Err(BottomPayload::new(
                    BottomKind::Conflict,
                    "invalid value null (out of bound !=null)",
                    span,
                ))
            } else {
                Ok(())
            }
        }
        BoundRhs::Bool(b) => match val {
            VertexValue::Bool(Some(vb)) if vb == b => Err(BottomPayload::new(
                BottomKind::Conflict,
                format!("invalid value {vb} (out of bound !={b})"),
                span,
            )),
            VertexValue::Bool(_) => Ok(()),
            other => Err(BottomPayload::new(
                BottomKind::Conflict,
                format!("conflicting values {} and !={b}", kind_label(other)),
                span,
            )),
        },
        BoundRhs::Int(i) => check_ne_number(CheckNeNumberArgs {
            rhs_num: &CueNumber::Int(i.clone()),
            val,
            ops,
            span,
        }),
        BoundRhs::Float(f) => check_ne_number(CheckNeNumberArgs {
            rhs_num: &CueNumber::Float(f.clone()),
            val,
            ops,
            span,
        }),
        BoundRhs::String(s) => match val {
            VertexValue::String {
                concrete: Some(vs), ..
            } if vs == s => Err(BottomPayload::new(
                BottomKind::Conflict,
                format!("invalid value {vs:?} (out of bound !={s:?})"),
                span,
            )),
            VertexValue::String { .. } => Ok(()),
            other => Err(BottomPayload::new(
                BottomKind::Conflict,
                format!("conflicting values {} and !={s:?}", kind_label(other)),
                span,
            )),
        },
        BoundRhs::Bytes(b) => match val {
            VertexValue::Bytes {
                concrete: Some(vb), ..
            } if vb == b => Err(BottomPayload::new(
                BottomKind::Conflict,
                "invalid bytes value (out of bound !=...)",
                span,
            )),
            VertexValue::Bytes { .. } => Ok(()),
            other => Err(BottomPayload::new(
                BottomKind::Conflict,
                format!("conflicting values {} and !=bytes", kind_label(other)),
                span,
            )),
        },
        BoundRhs::Vertex(vid) => {
            if vertex_values_structurally_equal(VertexValuesStructurallyEqualArgs {
                a: val,
                b: &arena.vertex(*vid).value,
                arena,
                ops,
            }) == Some(true)
            {
                Err(BottomPayload::new(
                    BottomKind::Conflict,
                    "invalid value (violates != bound)",
                    span,
                ))
            } else {
                Ok(())
            }
        }
    }
}

struct CheckNeNumberArgs<'a0, 'a1> {
    rhs_num: &'a0 CueNumber,
    val: &'a1 VertexValue,
    ops: CueNumericOps,
    span: Span,
}

fn check_ne_number(
    CheckNeNumberArgs {
        rhs_num,
        val,
        ops,
        span,
    }: CheckNeNumberArgs<'_, '_>,
) -> Result<(), BottomPayload> {
    match val {
        VertexValue::Int {
            concrete: Some(i), ..
        } => {
            if ops.eq_num(&CueNumber::Int(i.clone()), rhs_num) {
                Err(BottomPayload::new(
                    BottomKind::Conflict,
                    format!("invalid value {i} (out of bound !={rhs_num})"),
                    span,
                ))
            } else {
                Ok(())
            }
        }
        VertexValue::Float {
            concrete: Some(f), ..
        } => {
            if ops.eq_num(&CueNumber::Float(f.clone()), rhs_num) {
                Err(BottomPayload::new(
                    BottomKind::Conflict,
                    format!("invalid value {f} (out of bound !={rhs_num})"),
                    span,
                ))
            } else {
                Ok(())
            }
        }
        VertexValue::Int { concrete: None, .. }
        | VertexValue::Float { concrete: None, .. }
        | VertexValue::Number { .. } => Ok(()),
        other => Err(BottomPayload::new(
            BottomKind::Conflict,
            format!(
                "conflicting values {} and !={rhs_num} (mismatched types)",
                kind_label(other)
            ),
            span,
        )),
    }
}

struct CheckOrdBoundArgs<'a0, 'a1> {
    op: BoundOp,
    rhs: &'a0 BoundRhs,
    val: &'a1 VertexValue,
    ops: CueNumericOps,
    span: Span,
}

fn check_ord_bound(
    CheckOrdBoundArgs {
        op,
        rhs,
        val,
        ops,
        span,
    }: CheckOrdBoundArgs<'_, '_>,
) -> Result<(), BottomPayload> {
    match rhs {
        BoundRhs::Int(i) => check_ord_number(CheckOrdNumberArgs {
            op,
            rhs_num: &CueNumber::Int(i.clone()),
            val,
            ops,
            span,
        }),
        BoundRhs::Float(f) => check_ord_number(CheckOrdNumberArgs {
            op,
            rhs_num: &CueNumber::Float(f.clone()),
            val,
            ops,
            span,
        }),
        BoundRhs::String(s) => match val {
            VertexValue::String {
                concrete: Some(vs), ..
            } => {
                if ord_matches(op, vs.as_str().cmp(s.as_str())) {
                    Ok(())
                } else {
                    Err(BottomPayload::new(
                        BottomKind::Conflict,
                        format!("invalid value {vs:?} (out of bound {op}{s:?})"),
                        span,
                    ))
                }
            }
            VertexValue::String { concrete: None, .. } => Ok(()),
            other => Err(BottomPayload::new(
                BottomKind::Conflict,
                format!("conflicting values {} and {op}{s:?}", kind_label(other)),
                span,
            )),
        },
        BoundRhs::Bytes(b) => match val {
            VertexValue::Bytes {
                concrete: Some(vb), ..
            } => {
                if ord_matches(op, vb.as_slice().cmp(b.as_slice())) {
                    Ok(())
                } else {
                    Err(BottomPayload::new(
                        BottomKind::Conflict,
                        format!("invalid bytes value (out of bound {op})"),
                        span,
                    ))
                }
            }
            VertexValue::Bytes { concrete: None, .. } => Ok(()),
            other => Err(BottomPayload::new(
                BottomKind::Conflict,
                format!("conflicting values {} and {op}bytes", kind_label(other)),
                span,
            )),
        },
        _ => Err(BottomPayload::new(
            BottomKind::EvalError,
            format!("invalid operand for {op} bound"),
            span,
        )),
    }
}

struct CheckOrdNumberArgs<'a0, 'a1> {
    op: BoundOp,
    rhs_num: &'a0 CueNumber,
    val: &'a1 VertexValue,
    ops: CueNumericOps,
    span: Span,
}

fn check_ord_number(
    CheckOrdNumberArgs {
        op,
        rhs_num,
        val,
        ops,
        span,
    }: CheckOrdNumberArgs<'_, '_>,
) -> Result<(), BottomPayload> {
    match val {
        VertexValue::Int {
            concrete: Some(i), ..
        } => {
            if ord_matches(op, ops.cmp_num(&CueNumber::Int(i.clone()), rhs_num)) {
                Ok(())
            } else {
                Err(BottomPayload::new(
                    BottomKind::Conflict,
                    format!("invalid value {i} (out of bound {op}{rhs_num})"),
                    span,
                ))
            }
        }
        VertexValue::Float {
            concrete: Some(f), ..
        } => {
            if ord_matches(op, ops.cmp_num(&CueNumber::Float(f.clone()), rhs_num)) {
                Ok(())
            } else {
                Err(BottomPayload::new(
                    BottomKind::Conflict,
                    format!("invalid value {f} (out of bound {op}{rhs_num})"),
                    span,
                ))
            }
        }
        VertexValue::Int { concrete: None, .. }
        | VertexValue::Float { concrete: None, .. }
        | VertexValue::Number { .. } => Ok(()),
        other => Err(BottomPayload::new(
            BottomKind::Conflict,
            format!(
                "conflicting values {} and {op}{rhs_num} (mismatched types)",
                kind_label(other)
            ),
            span,
        )),
    }
}

#[inline]
#[must_use]
/// Returns the ord matches.
pub fn ord_matches(op: BoundOp, ord: Ordering) -> bool {
    match op {
        BoundOp::Lt => ord == Ordering::Less,
        BoundOp::Le => ord != Ordering::Greater,
        BoundOp::Gt => ord == Ordering::Greater,
        BoundOp::Ge => ord != Ordering::Less,
        _ => false,
    }
}

fn bound_rhs_cmp(a: &BoundRhs, b: &BoundRhs, ops: CueNumericOps) -> Option<Ordering> {
    match (a, b) {
        (BoundRhs::Int(ia), BoundRhs::Int(ib)) => Some(ia.cmp(ib)),
        (BoundRhs::Float(fa), BoundRhs::Float(fb)) => Some(fa.cmp(fb)),
        (BoundRhs::Int(ia), BoundRhs::Float(fb)) => {
            Some(ops.cmp_num(&CueNumber::Int(ia.clone()), &CueNumber::Float(fb.clone())))
        }
        (BoundRhs::Float(fa), BoundRhs::Int(ib)) => {
            Some(ops.cmp_num(&CueNumber::Float(fa.clone()), &CueNumber::Int(ib.clone())))
        }
        (BoundRhs::String(sa), BoundRhs::String(sb)) => Some(sa.cmp(sb)),
        (BoundRhs::Bytes(ba), BoundRhs::Bytes(bb)) => Some(ba.cmp(bb)),
        _ => None,
    }
}

struct BoundRhsEqualArgs<'a0, 'a1, 'a2> {
    a: &'a0 BoundRhs,
    b: &'a1 BoundRhs,
    arena: &'a2 EvalArena,
    ops: CueNumericOps,
}

fn bound_rhs_equal(BoundRhsEqualArgs { a, b, arena, ops }: BoundRhsEqualArgs<'_, '_, '_>) -> bool {
    match (a, b) {
        (BoundRhs::Null, BoundRhs::Null) => true,
        (BoundRhs::Bool(x), BoundRhs::Bool(y)) => x == y,
        (BoundRhs::Int(_) | BoundRhs::Float(_), BoundRhs::Int(_) | BoundRhs::Float(_)) => {
            bound_rhs_cmp(a, b, ops) == Some(Ordering::Equal)
        }
        (BoundRhs::String(x), BoundRhs::String(y)) => x == y,
        (BoundRhs::Bytes(x), BoundRhs::Bytes(y)) => x == y,
        (BoundRhs::Vertex(va), BoundRhs::Vertex(vb)) => {
            vertex_values_structurally_equal(VertexValuesStructurallyEqualArgs {
                a: &arena.vertex(*va).value,
                b: &arena.vertex(*vb).value,
                arena,
                ops,
            }) == Some(true)
        }
        _ => false,
    }
}

fn pick_tighter_lower(
    a: BoundConstraint,
    b: BoundConstraint,
    ops: CueNumericOps,
) -> Result<BoundConstraint, BottomPayload> {
    match bound_rhs_cmp(&a.rhs, &b.rhs, ops) {
        Some(Ordering::Less) => Ok(b),
        Some(Ordering::Greater) => Ok(a),
        Some(Ordering::Equal) => Ok(if b.op == BoundOp::Gt { b } else { a }),
        None => Err(BottomPayload::new(
            BottomKind::Conflict,
            "incompatible bound types",
            a.span,
        )),
    }
}

fn pick_tighter_upper(
    a: BoundConstraint,
    b: BoundConstraint,
    ops: CueNumericOps,
) -> Result<BoundConstraint, BottomPayload> {
    match bound_rhs_cmp(&a.rhs, &b.rhs, ops) {
        Some(Ordering::Greater) => Ok(b),
        Some(Ordering::Less) => Ok(a),
        Some(Ordering::Equal) => Ok(if b.op == BoundOp::Lt { b } else { a }),
        None => Err(BottomPayload::new(
            BottomKind::Conflict,
            "incompatible bound types",
            a.span,
        )),
    }
}

struct CheckLowerUpperConsistentArgs<'a0, 'a1> {
    lo: &'a0 BoundConstraint,
    hi: &'a1 BoundConstraint,
    is_int_only: bool,
    ops: CueNumericOps,
    span: Span,
}

fn check_lower_upper_consistent(
    CheckLowerUpperConsistentArgs {
        lo,
        hi,
        is_int_only,
        ops,
        span,
    }: CheckLowerUpperConsistentArgs<'_, '_>,
) -> Result<(), BottomPayload> {
    let Some(ord) = bound_rhs_cmp(&lo.rhs, &hi.rhs, ops) else {
        return Err(BottomPayload::new(
            BottomKind::Conflict,
            "incompatible lower and upper bound types",
            span,
        ));
    };
    match ord {
        Ordering::Greater => {
            return Err(BottomPayload::new(
                BottomKind::Conflict,
                "conflicting bounds: lower bound exceeds upper bound",
                span,
            ));
        }
        Ordering::Equal if lo.op != BoundOp::Ge || hi.op != BoundOp::Le => {
            return Err(BottomPayload::new(
                BottomKind::Conflict,
                "conflicting bounds: empty interval",
                span,
            ));
        }
        _ => {}
    }

    if is_int_only
        && let (Some(lo_i), Some(hi_i)) = (int_lower_bound(lo), int_upper_bound(hi))
        && lo_i > hi_i
    {
        return Err(BottomPayload::new(
            BottomKind::Conflict,
            "conflicting integer bounds: no integer exists in range",
            span,
        ));
    }

    Ok(())
}

fn int_lower_bound(b: &BoundConstraint) -> Option<CueInt> {
    match &b.rhs {
        BoundRhs::Int(i) => Some(if b.op == BoundOp::Gt {
            i.add_int(&CueInt::one())
        } else {
            i.clone()
        }),
        BoundRhs::Float(f) => {
            let fl = float_floor_int(f);
            let is_exact = CueFloat::from_cue_int(&fl) == *f;
            if is_exact && b.op == BoundOp::Ge {
                Some(fl)
            } else {
                Some(fl.add_int(&CueInt::one()))
            }
        }
        _ => None,
    }
}

fn int_upper_bound(b: &BoundConstraint) -> Option<CueInt> {
    match &b.rhs {
        BoundRhs::Int(i) => Some(if b.op == BoundOp::Lt {
            i.sub_int(&CueInt::one())
        } else {
            i.clone()
        }),
        BoundRhs::Float(f) => {
            let fl = float_floor_int(f);
            let is_exact = CueFloat::from_cue_int(&fl) == *f;
            if is_exact && b.op == BoundOp::Le {
                Some(fl)
            } else if is_exact {
                Some(fl.sub_int(&CueInt::one()))
            } else {
                Some(fl)
            }
        }
        _ => None,
    }
}

fn float_floor_int(f: &CueFloat) -> CueInt {
    let floored = f.as_bigdecimal().with_scale_round(0, RoundingMode::Floor);
    let (bi, exp) = floored.into_bigint_and_exponent();
    match exp.cmp(&0) {
        Ordering::Equal => CueInt::from_bigint(bi),
        Ordering::Less => {
            let factor = num_bigint::BigInt::from(10u8).pow(u32::try_from(-exp).unwrap_or(0));
            CueInt::from_bigint(bi * factor)
        }
        Ordering::Greater => {
            let factor = num_bigint::BigInt::from(10u8).pow(u32::try_from(exp).unwrap_or(0));
            CueInt::from_bigint(bi / factor)
        }
    }
}

// ============================================================================
// CueSubsumer
// ============================================================================

/// Default [`Subsumer`] implementing CUE lattice subsumption (`a ⊑ b`).
#[derive(Copy, Clone, Debug, Default)]
pub struct CueSubsumer;

impl Subsumer for CueSubsumer {
    #[expect(
        clippy::match_same_arms,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    fn subsumes(&self, sub: &VertexValue, sup: &VertexValue, arena: &EvalArena) -> bool {
        if sub.is_bottom() || sup.is_top() {
            return true;
        }
        if sup.is_bottom() || sub.is_top() {
            return false;
        }

        let ops = CueNumericOps::default();
        if let VertexValue::Disjunction(dsup) = sup {
            if let VertexValue::Disjunction(dsub) = sub {
                // Every branch of `sub` must be subsumed by some branch of `sup`.
                return dsub.variants.iter().all(|bv| {
                    let bval = &arena.vertex(bv.vertex).value;
                    self.subsumes(bval, sup, arena)
                });
            }
            return dsup.variants.iter().any(|sv| {
                let sval = &arena.vertex(sv.vertex).value;
                self.subsumes(sub, sval, arena)
            });
        }
        if let VertexValue::Disjunction(dsub) = sub {
            return dsub.variants.iter().all(|bv| {
                let bval = &arena.vertex(bv.vertex).value;
                self.subsumes(bval, sup, arena)
            });
        }

        match (sub, sup) {
            (VertexValue::Null, VertexValue::Null) => true,
            (VertexValue::Bool(Some(a)), VertexValue::Bool(Some(b))) => a == b,
            (VertexValue::Bool(_), VertexValue::Bool(None)) => true,
            (
                VertexValue::Int {
                    concrete: ca,
                    bounds: ba,
                    validators: va,
                },
                VertexValue::Int {
                    concrete: cb,
                    bounds: bb,
                    validators: vb,
                },
            ) => {
                if !vb.is_empty() && va.len() < vb.len() {
                    return false;
                }
                match (ca, cb) {
                    (Some(a), Some(b)) => a == b,
                    (Some(_), None) => bb
                        .iter()
                        .all(|bnd| CueBoundChecker::new().check_bound_readonly(bnd, sub, arena)),
                    (None, None) => bb
                        .iter()
                        .all(|sup_b| ba.iter().any(|sub_b| bound_subsumes(sub_b, sup_b, ops))),
                    (None, Some(_)) => false,
                }
            }
            (
                VertexValue::Float {
                    concrete: ca,
                    bounds: ba,
                    validators: va,
                },
                VertexValue::Float {
                    concrete: cb,
                    bounds: bb,
                    validators: vb,
                },
            ) => {
                if !vb.is_empty() && va.len() < vb.len() {
                    return false;
                }
                match (ca, cb) {
                    (Some(a), Some(b)) => a == b,
                    (Some(_), None) => bb
                        .iter()
                        .all(|bnd| CueBoundChecker::new().check_bound_readonly(bnd, sub, arena)),
                    (None, None) => bb
                        .iter()
                        .all(|sup_b| ba.iter().any(|sub_b| bound_subsumes(sub_b, sup_b, ops))),
                    (None, Some(_)) => false,
                }
            }
            (
                VertexValue::Int { .. } | VertexValue::Float { .. } | VertexValue::Number { .. },
                VertexValue::Number {
                    bounds: bb,
                    validators: vb,
                },
            ) => {
                if !vb.is_empty() {
                    return false;
                }
                if bb.is_empty() {
                    return true;
                }
                if sub.is_concrete_scalar() {
                    bb.iter()
                        .all(|bnd| CueBoundChecker::new().check_bound_readonly(bnd, sub, arena))
                } else {
                    let (VertexValue::Int { bounds: ba, .. }
                    | VertexValue::Float { bounds: ba, .. }
                    | VertexValue::Number { bounds: ba, .. }) = sub
                    else {
                        unreachable!()
                    };
                    bb.iter()
                        .all(|sup_b| ba.iter().any(|sub_b| bound_subsumes(sub_b, sup_b, ops)))
                }
            }
            (
                VertexValue::String {
                    concrete: ca,
                    bounds: ba,
                    validators: va,
                },
                VertexValue::String {
                    concrete: cb,
                    bounds: bb,
                    validators: vb,
                },
            ) => {
                if !vb.is_empty() && va.len() < vb.len() {
                    return false;
                }
                match (ca, cb) {
                    (Some(a), Some(b)) => a == b,
                    (Some(_), None) => bb
                        .iter()
                        .all(|bnd| CueBoundChecker::new().check_bound_readonly(bnd, sub, arena)),
                    (None, None) => bb
                        .iter()
                        .all(|sup_b| ba.iter().any(|sub_b| bound_subsumes(sub_b, sup_b, ops))),
                    (None, Some(_)) => false,
                }
            }
            (
                VertexValue::Bytes {
                    concrete: ca,
                    bounds: ba,
                    ..
                },
                VertexValue::Bytes {
                    concrete: cb,
                    bounds: bb,
                    ..
                },
            ) => match (ca, cb) {
                (Some(a), Some(b)) => a == b,
                (Some(_), None) => bb
                    .iter()
                    .all(|bnd| CueBoundChecker::new().check_bound_readonly(bnd, sub, arena)),
                (None, None) => bb
                    .iter()
                    .all(|sup_b| ba.iter().any(|sub_b| bound_subsumes(sub_b, sup_b, ops))),
                (None, Some(_)) => false,
            },
            (VertexValue::Struct(sa), VertexValue::Struct(sb)) => {
                if sb.is_closed && !sb.has_ellipsis && (!sa.is_closed || sa.has_ellipsis) {
                    return false;
                }
                for fb in &sb.fields {
                    if !fb.label.is_regular() || fb.constraint == FieldConstraint::Optional {
                        continue;
                    }
                    let Some(fa) = sa.get_field(fb.label) else {
                        return false;
                    };
                    if fa.constraint == FieldConstraint::Optional {
                        return false;
                    }
                    if !self.subsumes(
                        &arena.vertex(fa.value).value,
                        &arena.vertex(fb.value).value,
                        arena,
                    ) {
                        return false;
                    }
                }
                true
            }
            (VertexValue::List(la), VertexValue::List(lb)) => {
                if lb.is_open {
                    if la.elems.len() < lb.elems.len() {
                        return false;
                    }
                    for i in 0..lb.elems.len() {
                        if !self.subsumes(
                            &arena.vertex(la.elems[i]).value,
                            &arena.vertex(lb.elems[i]).value,
                            arena,
                        ) {
                            return false;
                        }
                    }
                    if let Some(open_b) = lb.open_elem {
                        for &elem_a in la.elems.iter().skip(lb.elems.len()) {
                            if !self.subsumes(
                                &arena.vertex(elem_a).value,
                                &arena.vertex(open_b).value,
                                arena,
                            ) {
                                return false;
                            }
                        }
                        if la.is_open {
                            let Some(open_a) = la.open_elem else {
                                return false;
                            };
                            if !self.subsumes(
                                &arena.vertex(open_a).value,
                                &arena.vertex(open_b).value,
                                arena,
                            ) {
                                return false;
                            }
                        }
                    }
                    true
                } else {
                    if la.is_open || la.elems.len() != lb.elems.len() {
                        return false;
                    }
                    la.elems.iter().zip(lb.elems.iter()).all(|(&ea, &eb)| {
                        self.subsumes(&arena.vertex(ea).value, &arena.vertex(eb).value, arena)
                    })
                }
            }
            _ => false,
        }
    }
}

impl CueBoundChecker {
    #[expect(
        clippy::trivially_copy_pass_by_ref,
        clippy::unused_self,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    fn check_bound_readonly(
        &self,
        bound: &BoundConstraint,
        val: &VertexValue,
        arena: &EvalArena,
    ) -> bool {
        let ops = CueNumericOps::default();
        match bound.op {
            BoundOp::Ne => check_ne_bound(CheckNeBoundArgs {
                rhs: &bound.rhs,
                val,
                arena,
                ops,
                span: Span::dummy(),
            })
            .is_ok(),
            BoundOp::Lt | BoundOp::Le | BoundOp::Gt | BoundOp::Ge => {
                check_ord_bound(CheckOrdBoundArgs {
                    op: bound.op,
                    rhs: &bound.rhs,
                    val,
                    ops,
                    span: Span::dummy(),
                })
                .is_ok()
            }
            BoundOp::Match | BoundOp::NotMatch => {
                let BoundRhs::String(pat) = &bound.rhs else {
                    return false;
                };
                let VertexValue::String {
                    concrete: Some(s), ..
                } = val
                else {
                    return false;
                };
                let Ok(m) = crate::graph::cached_regex_match(pat, s) else {
                    return false;
                };
                if bound.op == BoundOp::Match { m } else { !m }
            }
        }
    }
}

fn bound_subsumes(sub: &BoundConstraint, sup: &BoundConstraint, ops: CueNumericOps) -> bool {
    match (sub.op, sup.op) {
        (BoundOp::Gt, BoundOp::Gt | BoundOp::Ge) => {
            matches!(
                bound_rhs_cmp(&sub.rhs, &sup.rhs, ops),
                Some(Ordering::Greater | Ordering::Equal)
            )
        }
        (BoundOp::Ge, BoundOp::Ge) => {
            matches!(
                bound_rhs_cmp(&sub.rhs, &sup.rhs, ops),
                Some(Ordering::Greater | Ordering::Equal)
            )
        }
        (BoundOp::Ge, BoundOp::Gt) => {
            matches!(
                bound_rhs_cmp(&sub.rhs, &sup.rhs, ops),
                Some(Ordering::Greater)
            )
        }
        (BoundOp::Lt, BoundOp::Lt | BoundOp::Le) => {
            matches!(
                bound_rhs_cmp(&sub.rhs, &sup.rhs, ops),
                Some(Ordering::Less | Ordering::Equal)
            )
        }
        (BoundOp::Le, BoundOp::Le) => {
            matches!(
                bound_rhs_cmp(&sub.rhs, &sup.rhs, ops),
                Some(Ordering::Less | Ordering::Equal)
            )
        }
        (BoundOp::Le, BoundOp::Lt) => {
            matches!(bound_rhs_cmp(&sub.rhs, &sup.rhs, ops), Some(Ordering::Less))
        }
        (BoundOp::Ne, BoundOp::Ne)
        | (BoundOp::Match, BoundOp::Match)
        | (BoundOp::NotMatch, BoundOp::NotMatch) => {
            matches!(
                bound_rhs_cmp(&sub.rhs, &sup.rhs, ops),
                Some(Ordering::Equal)
            )
        }
        _ => false,
    }
}

// ============================================================================
// CueClosednessPolicy
// ============================================================================

/// Default [`ClosednessPolicy`] handling `#Def`, `close(...)`, `...`, embeddings, and `expr...`.
#[derive(Copy, Clone, Debug, Default)]
pub struct CueClosednessPolicy;

impl ClosednessPolicy for CueClosednessPolicy {
    fn is_field_allowed(
        &self,
        label: LabelId,
        closed_sets: &[ClosedSet],
        matches_pattern: &mut dyn FnMut(VertexId, LabelId) -> bool,
    ) -> bool {
        // Hidden fields, hidden definitions, and definitions are exempt from closedness.
        if !label.is_regular() {
            return true;
        }
        for cs in closed_sets {
            if cs.is_open {
                continue;
            }
            if cs.allowed_fields.contains(&label) {
                continue;
            }
            if cs.patterns.iter().any(|&pat| matches_pattern(pat, label)) {
                continue;
            }
            return false;
        }
        true
    }

    fn apply_close(&self, val: &mut VertexValue, _arena: &EvalArena, span: Span) {
        if let VertexValue::Struct(st_arc) = val {
            let st = Arc::make_mut(st_arc);
            st.is_closed = true;
            if !st.has_ellipsis {
                let allowed_fields: SmallVec<[LabelId; 8]> = st
                    .fields
                    .iter()
                    .filter(|f| f.label.is_regular())
                    .map(|f| f.label)
                    .collect();
                let patterns: SmallVec<[VertexId; 2]> =
                    st.patterns.iter().map(|p| p.pattern).collect();
                st.closed_sets.push(ClosedSet {
                    allowed_fields,
                    patterns,
                    is_open: false,
                    definition: None,
                    close_call: None,
                    from_enclosing_def: false,
                    def_env: None,
                    conjunct_env: None,
                    closed_group: None,
                    parent_groups: SmallVec::new(),
                    span,
                });
            }
        }
    }

    fn apply_postfix_open(&self, val: &mut VertexValue, arena: &mut EvalArena) {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum IsRoot {
            Yes,
            No,
        }

        fn open_inherited(st: &mut StructData, arena: &mut EvalArena, is_root: IsRoot) {
            let is_root = matches!(is_root, IsRoot::Yes);
            if is_root {
                st.is_closed = false;
                st.closed_sets.clear();
            } else {
                let has_intrinsic = st.closed_sets.iter().any(|cs| !cs.from_enclosing_def);
                st.closed_sets.retain(|cs| !cs.from_enclosing_def);
                st.is_closed = !st.closed_sets.is_empty();
                if has_intrinsic {
                    // Explicit `#SubDef` inside the opened struct preserves its own subtree closedness.
                    return;
                }
            }
            for f in &mut st.fields {
                if f.label.is_definition() {
                    continue;
                }
                let fv = f.value;
                let child = arena.vertex(fv);
                let has_inherited = child
                    .conjuncts
                    .iter()
                    .any(|c| c.close_mode.is_inherited_closed());
                let has_closed_value = matches!(&child.value, VertexValue::Struct(s) if s.is_closed || !s.closed_sets.is_empty());
                if has_inherited || has_closed_value {
                    // Update both the value and the recipes. A later selection
                    // may replay either, depending on prior evaluation order.
                    let mut opened = child.clone();
                    for c in &mut opened.conjuncts {
                        if c.close_mode.is_inherited_closed() {
                            c.close_mode = crate::graph::CloseMode::Open;
                        }
                    }
                    if let VertexValue::Struct(sub) = &mut opened.value {
                        open_inherited(Arc::make_mut(sub), arena, IsRoot::No);
                        opened.mat_flags = 0;
                    }
                    f.value = arena.alloc_vertex(opened);
                }
            }
        }
        if let VertexValue::Struct(st_arc) = val {
            let st = Arc::make_mut(st_arc);
            open_inherited(st, arena, IsRoot::Yes);
        }
    }
}

// ============================================================================
// CueCycleDetector
// ============================================================================

#[derive(Clone, Debug)]
struct StructStackEntry {
    vertex: VertexId,
    origin_structs: SmallVec<[HirStructId; 2]>,
    conjunct_count: usize,
    conjunct_key: Option<u64>,
}

/// Default [`CycleDetector`] distinguishing reference cycles (`BottomKind::Cycle`)
/// from infinite structural nesting cycles (`BottomKind::StructuralCycle`).
#[derive(Clone, Debug, Default)]
pub struct CueCycleDetector {
    eval_stack: Vec<VertexId>,
    struct_path: Vec<StructStackEntry>,
}

struct CueCycleDetectorEnterStructPathInnerArgs<'a0> {
    struct_vertex: VertexId,
    origin_structs: &'a0 [HirStructId],
    conjunct_count: usize,
    conjunct_key: Option<u64>,
    span: Span,
}

impl CueCycleDetector {
    #[must_use]
    /// Creates a new instance.
    pub fn new() -> Self {
        Self::default()
    }

    fn enter_struct_path_inner(
        &mut self,
        CueCycleDetectorEnterStructPathInnerArgs {
            struct_vertex,
            origin_structs,
            conjunct_count,
            conjunct_key,
            span,
        }: CueCycleDetectorEnterStructPathInnerArgs<'_>,
    ) -> Result<(), BottomPayload> {
        let mut same_count = 0usize;
        let check_origins = !origin_structs.is_empty();
        for entry in &self.struct_path {
            if entry.vertex == struct_vertex {
                return Err(BottomPayload::new(
                    BottomKind::StructuralCycle,
                    "structural cycle",
                    span,
                ));
            }
            if check_origins
                && entry.conjunct_count == conjunct_count
                && (conjunct_key.is_none() || entry.conjunct_key == conjunct_key)
                && entry.origin_structs.as_slice() == origin_structs
            {
                same_count += 1;
                if same_count >= 2 {
                    return Err(BottomPayload::new(
                        BottomKind::StructuralCycle,
                        "structural cycle",
                        span,
                    ));
                }
            }
        }
        if self.struct_path.len() > 1024 {
            return Err(BottomPayload::new(
                BottomKind::StructuralCycle,
                "structural recursion depth exceeded",
                span,
            ));
        }
        self.struct_path.push(StructStackEntry {
            vertex: struct_vertex,
            origin_structs: origin_structs.iter().copied().collect(),
            conjunct_count,
            conjunct_key,
        });
        Ok(())
    }
}

impl CycleDetector for CueCycleDetector {
    fn enter_vertex(&mut self, vertex: VertexId, span: Span) -> Result<(), BottomPayload> {
        if self.eval_stack.contains(&vertex) {
            return Err(BottomPayload::new(
                BottomKind::Cycle,
                "reference cycle detected",
                span,
            ));
        }
        self.eval_stack.push(vertex);
        Ok(())
    }

    fn exit_vertex(&mut self, vertex: VertexId) {
        if self.eval_stack.last().copied() == Some(vertex) {
            self.eval_stack.pop();
        } else if let Some(pos) = self.eval_stack.iter().rposition(|&v| v == vertex) {
            self.eval_stack.remove(pos);
        }
    }

    fn enter_struct_path(
        &mut self,
        CycleDetectorEnterStructPathArgs {
            struct_vertex,
            origin_structs,
            conjunct_count,
            span,
        }: CycleDetectorEnterStructPathArgs<'_>,
    ) -> Result<(), BottomPayload> {
        self.enter_struct_path_inner(CueCycleDetectorEnterStructPathInnerArgs {
            struct_vertex,
            origin_structs,
            conjunct_count,
            conjunct_key: None,
            span,
        })
    }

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
        self.enter_struct_path_inner(CueCycleDetectorEnterStructPathInnerArgs {
            struct_vertex,
            origin_structs,
            conjunct_count,
            conjunct_key: Some(conjunct_key),
            span,
        })
    }

    fn exit_struct_path(&mut self) {
        self.struct_path.pop();
    }

    fn is_visiting_struct(&self, struct_vertex: VertexId) -> bool {
        self.struct_path.iter().any(|e| e.vertex == struct_vertex)
    }

    fn is_evaluating(&self, vertex: VertexId) -> bool {
        self.eval_stack.contains(&vertex)
    }
}

// ============================================================================
// CueDefaultResolver
// ============================================================================

/// Default [`DefaultResolver`] implementing CUE spec rules `U0`–`U2`, `D0`–`D2`, `M0`–`M3`.
#[derive(Copy, Clone, Debug, Default)]
pub struct CueDefaultResolver;

struct CueDefaultResolverNormalizeDisjunctionInnerArgs<'a0, 'a1> {
    branches: Vec<(bool, VertexId)>,
    is_marked_disjunction: bool,
    arena: &'a0 mut EvalArena,
    interner: Option<&'a1 FxInterner>,
    span: Span,
}

impl CueDefaultResolver {
    #[expect(
        clippy::trivially_copy_pass_by_ref,
        clippy::unused_self,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    fn normalize_disjunction_inner(
        &self,
        CueDefaultResolverNormalizeDisjunctionInnerArgs {
            branches,
            is_marked_disjunction,
            arena,
            interner,
            span,
        }: CueDefaultResolverNormalizeDisjunctionInnerArgs<'_, '_>,
    ) -> VertexValue {
        let ops = CueNumericOps::default();
        let mut flat_vals: SmallVec<[VertexId; 4]> = SmallVec::new();
        let mut default_candidates: SmallVec<[VertexId; 4]> = SmallVec::new();
        let mut failed_branches: SmallVec<[VertexId; 4]> = SmallVec::new();

        for (is_marked, bid) in branches {
            let bval = arena.vertex(bid).value.clone();
            if matches!(&bval, VertexValue::Bottom(_)) || has_hard_bottom_recursive(&bval, arena) {
                failed_branches.push(bid);
                continue;
            }

            if is_marked_disjunction {
                // Apply Rules M0–M3
                if let VertexValue::Disjunction(inner) = bval {
                    for v in &inner.variants {
                        push_unique_branch(PushUniqueBranchArgs {
                            out: &mut flat_vals,
                            cand: v.vertex,
                            arena,
                            ops,
                        });
                    }
                    if is_marked {
                        // M1 / M2: keep inner default if any, else entire value
                        if let Some(idv) = inner.default_vertex {
                            push_unique_branch(PushUniqueBranchArgs {
                                out: &mut default_candidates,
                                cand: idv,
                                arena,
                                ops,
                            });
                        } else {
                            let whole = arena.alloc_val(VertexValue::Disjunction(inner), span);
                            push_unique_branch(PushUniqueBranchArgs {
                                out: &mut default_candidates,
                                cand: whole,
                                arena,
                                ops,
                            });
                        }
                    }
                    // M3: if !is_marked, strip inner defaults!
                } else {
                    push_unique_branch(PushUniqueBranchArgs {
                        out: &mut flat_vals,
                        cand: bid,
                        arena,
                        ops,
                    });
                    if is_marked {
                        // M1
                        push_unique_branch(PushUniqueBranchArgs {
                            out: &mut default_candidates,
                            cand: bid,
                            arena,
                            ops,
                        });
                    }
                }
            } else {
                // Unmarked disjunction: Rules D0–D2
                match bval {
                    VertexValue::Disjunction(inner) => {
                        for v in &inner.variants {
                            push_unique_branch(PushUniqueBranchArgs {
                                out: &mut flat_vals,
                                cand: v.vertex,
                                arena,
                                ops,
                            });
                        }
                        if inner.has_marked_default
                            && let Some(idv) = inner.default_vertex
                        {
                            push_unique_branch(PushUniqueBranchArgs {
                                out: &mut default_candidates,
                                cand: idv,
                                arena,
                                ops,
                            });
                        }
                    }
                    _ => {
                        push_unique_branch(PushUniqueBranchArgs {
                            out: &mut flat_vals,
                            cand: bid,
                            arena,
                            ops,
                        });
                    }
                }
            }
        }

        if flat_vals.is_empty() {
            let mut best_bottom: Option<(usize, BottomPayload)> = None;
            let mut consider_bottom = |depth: usize, cand: BottomPayload| {
                let replace = match &best_bottom {
                    None => true,
                    Some((best_depth, best_bot)) => {
                        depth > *best_depth
                            || (depth == *best_depth
                                && cand.is_hard_error()
                                && !best_bot.is_hard_error())
                    }
                };
                if replace {
                    best_bottom = Some((depth, cand));
                }
            };
            for bid in failed_branches {
                let bval = &arena.vertex(bid).value;
                if let VertexValue::Bottom(b) = bval {
                    consider_bottom(0, b.clone());
                } else if let Some((depth, bot)) =
                    extract_deepest_hard_bottom(bval, arena, interner)
                {
                    consider_bottom(depth, bot);
                }
            }
            return VertexValue::Bottom(best_bottom.map_or_else(
                || {
                    BottomPayload::new(
                        BottomKind::Conflict,
                        "empty disjunction (all branches failed)",
                        span,
                    )
                },
                |(_, b)| b,
            ));
        }

        if flat_vals.len() == 1 {
            return arena.vertex(flat_vals[0]).value.clone();
        }

        let (default_vertex, has_marked_default) = if default_candidates.is_empty() {
            (None, false)
        } else if default_candidates.len() == 1 {
            let def_id = default_candidates[0];
            // If default itself is a disjunction without unique default, default_vertex is None.
            let is_ambig = matches!(
                &arena.vertex(def_id).value,
                VertexValue::Disjunction(d) if d.default_vertex.is_none()
            );
            (if is_ambig { None } else { Some(def_id) }, true)
        } else {
            // Multiple defaults e.g. `(*1|2|3) | (1|*2|3)` -> value is `1|2|3`, default is ambiguous (`None`)
            (None, true)
        };

        let mut variants = SmallVec::with_capacity(flat_vals.len());
        for vid in flat_vals {
            let is_def = default_vertex.is_some_and(|dv| {
                dv == vid
                    || branches_equivalent(BranchesEquivalentArgs {
                        a: &arena.vertex(dv).value,
                        b: &arena.vertex(vid).value,
                        arena,
                        ops,
                    })
            });
            variants.push(DisjunctBranch {
                is_default: is_def,
                vertex: vid,
            });
        }

        VertexValue::disj_val(DisjunctionData {
            variants,
            default_vertex,
            has_marked_default,
        })
    }
}

impl DefaultResolver for CueDefaultResolver {
    fn default_vertex(&self, disj: &DisjunctionData) -> Option<VertexId> {
        disj.default_vertex
    }

    fn normalize_disjunction(
        &self,
        DefaultResolverNormalizeDisjunctionArgs {
            branches,
            is_marked_disjunction,
            arena,
            span,
        }: DefaultResolverNormalizeDisjunctionArgs<'_>,
    ) -> VertexValue {
        self.normalize_disjunction_inner(CueDefaultResolverNormalizeDisjunctionInnerArgs {
            branches,
            is_marked_disjunction,
            arena,
            interner: None,
            span,
        })
    }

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
        self.normalize_disjunction_inner(CueDefaultResolverNormalizeDisjunctionInnerArgs {
            branches,
            is_marked_disjunction,
            arena,
            interner: Some(interner),
            span,
        })
    }
}

/// Arguments for [`branches_equivalent`].
pub(crate) struct BranchesEquivalentArgs<'a0, 'a1, 'a2> {
    /// The `a` argument.
    pub(crate) a: &'a0 VertexValue,
    /// The `b` argument.
    pub(crate) b: &'a1 VertexValue,
    /// The `arena` argument.
    pub(crate) arena: &'a2 EvalArena,
    /// The `ops` argument.
    pub(crate) ops: CueNumericOps,
}

#[expect(
    clippy::match_same_arms,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
pub(crate) fn branches_equivalent(
    BranchesEquivalentArgs { a, b, arena, ops }: BranchesEquivalentArgs<'_, '_, '_>,
) -> bool {
    match (a, b) {
        (VertexValue::Struct(sa), VertexValue::Struct(sb)) => {
            match (&sa.embedded_scalar, &sb.embedded_scalar) {
                (Some(sca), Some(scb)) => {
                    if !branches_equivalent(BranchesEquivalentArgs {
                        a: sca,
                        b: scb,
                        arena,
                        ops,
                    }) {
                        return false;
                    }
                    // Two structs that both collapse to equal embedded scalars and have no regular
                    // fields are equivalent disjunction variants even if their closed_sets differ.
                    let has_reg_a = sa.fields.iter().any(|f| f.label.is_regular());
                    let has_reg_b = sb.fields.iter().any(|f| f.label.is_regular());
                    if !has_reg_a && !has_reg_b && sa.fields.len() == sb.fields.len() {
                        return sa.fields.iter().all(|fa| {
                            sb.get_field(fa.label).is_some_and(|fb| {
                                fa.constraint == fb.constraint
                                    && branches_equivalent(BranchesEquivalentArgs {
                                        a: &arena.vertex(fa.value).value,
                                        b: &arena.vertex(fb.value).value,
                                        arena,
                                        ops,
                                    })
                            })
                        });
                    }
                }
                (Some(sca), None) => {
                    if !sa.fields.is_empty()
                        || !sa.closed_sets.is_empty()
                        || !sa.patterns.is_empty()
                    {
                        return false;
                    }
                    return branches_equivalent(BranchesEquivalentArgs {
                        a: sca,
                        b,
                        arena,
                        ops,
                    });
                }
                (None, Some(scb)) => {
                    if !sb.fields.is_empty()
                        || !sb.closed_sets.is_empty()
                        || !sb.patterns.is_empty()
                    {
                        return false;
                    }
                    return branches_equivalent(BranchesEquivalentArgs {
                        a,
                        b: scb,
                        arena,
                        ops,
                    });
                }
                (None, None) => {}
            }
            if sa.fields.len() != sb.fields.len()
                || sa.patterns.len() != sb.patterns.len()
                || !sa.dynamic_fields.is_empty()
                || !sb.dynamic_fields.is_empty()
                || sa.is_closed != sb.is_closed
                || sa.has_ellipsis != sb.has_ellipsis
            {
                return false;
            }
            for (pa, pb) in sa.patterns.iter().zip(sb.patterns.iter()) {
                if !branches_equivalent(BranchesEquivalentArgs {
                    a: &arena.vertex(pa.pattern).value,
                    b: &arena.vertex(pb.pattern).value,
                    arena,
                    ops,
                }) {
                    return false;
                }
            }
            if sa.closed_sets.len() == sb.closed_sets.len() {
                for (csa, csb) in sa.closed_sets.iter().zip(sb.closed_sets.iter()) {
                    if csa.is_open != csb.is_open
                        || csa.allowed_fields.len() != csb.allowed_fields.len()
                        || !csa
                            .allowed_fields
                            .iter()
                            .all(|l| csb.allowed_fields.contains(l))
                        || csa.patterns.len() != csb.patterns.len()
                    {
                        return false;
                    }
                }
            } else if sa.is_closed {
                // Check that effective closedness constraints allow the exact same field set.
                let all_allowed_match = sa.closed_sets.iter().all(|csa| {
                    sb.closed_sets.iter().any(|csb| {
                        csa.is_open == csb.is_open
                            && csa.allowed_fields.len() == csb.allowed_fields.len()
                            && csa
                                .allowed_fields
                                .iter()
                                .all(|l| csb.allowed_fields.contains(l))
                            && csa.patterns.len() == csb.patterns.len()
                    })
                });
                if !all_allowed_match {
                    return false;
                }
            } else {
                return false;
            }
            for slot_a in &sa.fields {
                let Some(slot_b) = sb.get_field(slot_a.label) else {
                    return false;
                };
                if slot_a.constraint != slot_b.constraint {
                    return false;
                }
                // A new field starts with a Top placeholder. Distinct lazy
                // fields may still have incompatible concrete conjuncts.
                if slot_a.value == slot_b.value {
                    continue;
                }
                if arena.vertex(slot_a.value).state != crate::graph::EvalState::Evaluated
                    || arena.vertex(slot_b.value).state != crate::graph::EvalState::Evaluated
                {
                    return false;
                }
                if !branches_equivalent(BranchesEquivalentArgs {
                    a: &arena.vertex(slot_a.value).value,
                    b: &arena.vertex(slot_b.value).value,
                    arena,
                    ops,
                }) {
                    return false;
                }
            }
            true
        }
        (VertexValue::Struct(sa), _) => {
            if let Some(sca) = &sa.embedded_scalar
                && sa.fields.is_empty()
                && sa.closed_sets.is_empty()
                && sa.patterns.is_empty()
            {
                return branches_equivalent(BranchesEquivalentArgs {
                    a: sca,
                    b,
                    arena,
                    ops,
                });
            }
            false
        }
        (_, VertexValue::Struct(sb)) => {
            if let Some(scb) = &sb.embedded_scalar
                && sb.fields.is_empty()
                && sb.closed_sets.is_empty()
                && sb.patterns.is_empty()
            {
                return branches_equivalent(BranchesEquivalentArgs {
                    a,
                    b: scb,
                    arena,
                    ops,
                });
            }
            false
        }
        (VertexValue::Top, VertexValue::Top) => true,
        (VertexValue::Bool(None), VertexValue::Bool(None)) => true,
        (
            VertexValue::String {
                concrete: None,
                bounds: ba,
                validators: va,
            },
            VertexValue::String {
                concrete: None,
                bounds: bb,
                validators: vb,
            },
        )
        | (
            VertexValue::Int {
                concrete: None,
                bounds: ba,
                validators: va,
            },
            VertexValue::Int {
                concrete: None,
                bounds: bb,
                validators: vb,
            },
        )
        | (
            VertexValue::Float {
                concrete: None,
                bounds: ba,
                validators: va,
            },
            VertexValue::Float {
                concrete: None,
                bounds: bb,
                validators: vb,
            },
        )
        | (
            VertexValue::Bytes {
                concrete: None,
                bounds: ba,
                validators: va,
            },
            VertexValue::Bytes {
                concrete: None,
                bounds: bb,
                validators: vb,
            },
        )
        | (
            VertexValue::Number {
                bounds: ba,
                validators: va,
            },
            VertexValue::Number {
                bounds: bb,
                validators: vb,
            },
        ) => ba.is_empty() && bb.is_empty() && va.is_empty() && vb.is_empty(),
        (VertexValue::List(la), VertexValue::List(lb)) => {
            if la.is_open != lb.is_open || la.elems.len() != lb.elems.len() {
                return false;
            }
            for (&ea, &eb) in la.elems.iter().zip(lb.elems.iter()) {
                if !branches_equivalent(BranchesEquivalentArgs {
                    a: &arena.vertex(ea).value,
                    b: &arena.vertex(eb).value,
                    arena,
                    ops,
                }) {
                    return false;
                }
            }
            match (la.open_elem, lb.open_elem) {
                (Some(oa), Some(ob)) => branches_equivalent(BranchesEquivalentArgs {
                    a: &arena.vertex(oa).value,
                    b: &arena.vertex(ob).value,
                    arena,
                    ops,
                }),
                (None, None) => true,
                _ => false,
            }
        }
        _ => {
            vertex_values_structurally_equal(VertexValuesStructurallyEqualArgs { a, b, arena, ops })
                == Some(true)
        }
    }
}

struct PushUniqueBranchArgs<'a0, 'a1> {
    out: &'a0 mut SmallVec<[VertexId; 4]>,
    cand: VertexId,
    arena: &'a1 EvalArena,
    ops: CueNumericOps,
}

fn push_unique_branch(
    PushUniqueBranchArgs {
        out,
        cand,
        arena,
        ops,
    }: PushUniqueBranchArgs<'_, '_>,
) {
    let cand_val = &arena.vertex(cand).value;
    if !out.iter().any(|&existing| {
        branches_equivalent(BranchesEquivalentArgs {
            a: &arena.vertex(existing).value,
            b: cand_val,
            arena,
            ops,
        })
    }) {
        out.push(cand);
    }
}

// ============================================================================
// CueUnifier
// ============================================================================

/// Default [`Unifier`] implementing the full CUE lattice `&` operation with
/// static dispatch over [`BoundChecker`], [`ClosednessPolicy`], and [`DefaultResolver`].
#[derive(Copy, Clone, Debug, Default)]
pub struct CueUnifier<B = CueBoundChecker, C = CueClosednessPolicy, D = CueDefaultResolver> {
    /// The bounds.
    pub bounds: B,
    /// The closedness.
    pub closedness: C,
    /// The defaults.
    pub defaults: D,
}

impl CueUnifier<CueBoundChecker, CueClosednessPolicy, CueDefaultResolver> {
    #[must_use]
    /// Returns the fn.
    pub const fn new() -> Self {
        Self {
            bounds: CueBoundChecker::new(),
            closedness: CueClosednessPolicy,
            defaults: CueDefaultResolver,
        }
    }
}

impl<B, C, D> CueUnifier<B, C, D> {
    /// Returns the fn.
    pub const fn with_policies(bounds: B, closedness: C, defaults: D) -> Self {
        Self {
            bounds,
            closedness,
            defaults,
        }
    }
}

#[derive(Debug)]
struct BoolConstraint;

impl ValidatorConstraint for BoolConstraint {
    fn name(&self) -> &str {
        "bool"
    }

    fn expected_kind(&self) -> rscue_core::ValueKind {
        rscue_core::ValueKind::Bool
    }

    fn validate(
        &self,
        value: &dyn rscue_core::ValueView,
    ) -> Result<(), rscue_core::ValidatorError> {
        if value.kind() == self.expected_kind() {
            Ok(())
        } else {
            Err(rscue_core::ValidatorError::conflict("expected bool"))
        }
    }
}

impl<B: BoundChecker, C: ClosednessPolicy, D: DefaultResolver> Unifier for CueUnifier<B, C, D> {
    fn unify_values(
        &self,
        UnifierUnifyValuesArgs {
            lhs,
            rhs,
            lhs_vid,
            rhs_vid,
            span,
            ctx,
        }: UnifierUnifyValuesArgs<'_, '_, '_>,
    ) -> VertexValue {
        if let VertexValue::Bottom(b) = lhs {
            return VertexValue::Bottom(b.clone());
        }
        if let VertexValue::Bottom(b) = rhs {
            return VertexValue::Bottom(b.clone());
        }
        if lhs.is_top() {
            return rhs.clone();
        }
        if rhs.is_top() {
            return lhs.clone();
        }

        if let (VertexValue::Disjunction(a), VertexValue::Disjunction(b)) = (lhs, rhs)
            && Arc::ptr_eq(a, b)
        {
            return lhs.clone();
        }

        // Disjunction distribution (`(a | b) & c => a&c | b&c`) with CUE Rules U0–U2.
        if matches!(lhs, VertexValue::Disjunction(_)) || matches!(rhs, VertexValue::Disjunction(_))
        {
            return self.unify_disjunctions(CueUnifierUnifyDisjunctionsArgs {
                lhs,
                rhs,
                lhs_vid,
                rhs_vid,
                span,
                ctx,
            });
        }

        // Unconstrained Validator handling (including bare zero-arg stdlib validators like `net.IP`)
        if let VertexValue::Builtin(crate::graph::BuiltinTarget::StdlibFn(b)) = lhs
            && let Some(zv) = b.zero_arg_validator()
        {
            return self.apply_validators_to_value(CueUnifierApplyValidatorsToValueArgs {
                vs: &[zv],
                other: rhs,
                span,
                ctx,
            });
        }
        if let VertexValue::Builtin(crate::graph::BuiltinTarget::StdlibFn(b)) = rhs
            && let Some(zv) = b.zero_arg_validator()
        {
            return self.apply_validators_to_value(CueUnifierApplyValidatorsToValueArgs {
                vs: &[zv],
                other: lhs,
                span,
                ctx,
            });
        }
        if let VertexValue::Validator(va) = lhs {
            return self.apply_validators_to_value(CueUnifierApplyValidatorsToValueArgs {
                vs: va,
                other: rhs,
                span,
                ctx,
            });
        }
        if let VertexValue::Validator(vb) = rhs {
            return self.apply_validators_to_value(CueUnifierApplyValidatorsToValueArgs {
                vs: vb,
                other: lhs,
                span,
                ctx,
            });
        }

        // Unconstrained Bound handling (e.g. `!= null`)
        if let VertexValue::Bound(ba) = lhs {
            return self.apply_bound_data_to_value(CueUnifierApplyBoundDataToValueArgs {
                bd: ba,
                other: rhs,
                span,
                ctx,
            });
        }
        if let VertexValue::Bound(bb) = rhs {
            return self.apply_bound_data_to_value(CueUnifierApplyBoundDataToValueArgs {
                bd: bb,
                other: lhs,
                span,
                ctx,
            });
        }

        // Struct with embedded_scalar handling
        if let VertexValue::Struct(sa) = lhs
            && let Some(scalar_a) = &sa.embedded_scalar
        {
            let unified_scalar = self.unify_values(UnifierUnifyValuesArgs {
                lhs: scalar_a,
                rhs,
                lhs_vid: None,
                rhs_vid,
                span,
                ctx,
            });
            if unified_scalar.is_bottom() {
                return unified_scalar;
            }
            if !matches!(rhs, VertexValue::Struct(_)) {
                let mut out_s = (**sa).clone();
                out_s.embedded_scalar = Some(Box::new(unified_scalar));
                return VertexValue::struct_val(out_s);
            }
        }
        if let VertexValue::Struct(sb) = rhs
            && let Some(scalar_b) = &sb.embedded_scalar
        {
            let unified_scalar = self.unify_values(UnifierUnifyValuesArgs {
                lhs,
                rhs: scalar_b,
                lhs_vid,
                rhs_vid: None,
                span,
                ctx,
            });
            if unified_scalar.is_bottom() {
                return unified_scalar;
            }
            if !matches!(lhs, VertexValue::Struct(_)) {
                let mut out_s = (**sb).clone();
                out_s.embedded_scalar = Some(Box::new(unified_scalar));
                return VertexValue::struct_val(out_s);
            }
        }

        let ops = CueNumericOps::default();
        match (lhs, rhs) {
            (VertexValue::Null, VertexValue::Null) => VertexValue::Null,

            (VertexValue::Bool(a), VertexValue::Bool(b)) => match (a, b) {
                (Some(x), Some(y)) => {
                    if x == y {
                        VertexValue::Bool(Some(*x))
                    } else {
                        VertexValue::bottom(
                            BottomKind::Conflict,
                            format!("conflicting values {x} and {y}"),
                            span,
                        )
                    }
                }
                (Some(x), None) | (None, Some(x)) => VertexValue::Bool(Some(*x)),
                (None, None) => VertexValue::Bool(None),
            },

            // Numeric lattice: Int & Int, Float & Float, Int & Number, Float & Number, Number & Number.
            // Int & Float => BottomKind::Conflict!
            (
                VertexValue::Int {
                    concrete: ca,
                    bounds: ba,
                    validators: va,
                },
                VertexValue::Int {
                    concrete: cb,
                    bounds: bb,
                    validators: vb,
                },
            ) => self.unify_int_int(CueUnifierUnifyIntIntArgs {
                ca: ca.as_ref(),
                ba,
                va,
                cb: cb.as_ref(),
                bb,
                vb,
                span,
                ctx,
            }),

            (
                VertexValue::Float {
                    concrete: ca,
                    bounds: ba,
                    validators: va,
                },
                VertexValue::Float {
                    concrete: cb,
                    bounds: bb,
                    validators: vb,
                },
            ) => self.unify_float_float(CueUnifierUnifyFloatFloatArgs {
                ca: ca.as_ref(),
                ba,
                va,
                cb: cb.as_ref(),
                bb,
                vb,
                span,
                ctx,
            }),

            (
                VertexValue::Int {
                    concrete,
                    bounds: ba,
                    validators: va,
                },
                VertexValue::Number {
                    bounds: bb,
                    validators: vb,
                },
            )
            | (
                VertexValue::Number {
                    bounds: bb,
                    validators: vb,
                },
                VertexValue::Int {
                    concrete,
                    bounds: ba,
                    validators: va,
                },
            ) => {
                let is_lhs_int = matches!(lhs, VertexValue::Int { .. });
                let mut combined_bounds = ba.clone();
                combined_bounds.extend(bb.iter().cloned());
                let mut combined_vals = va.clone();
                combined_vals.extend(vb.iter().cloned());
                if is_lhs_int {
                    self.unify_int_int(CueUnifierUnifyIntIntArgs {
                        ca: concrete.as_ref(),
                        ba: &combined_bounds,
                        va: &combined_vals,
                        cb: None,
                        bb: &[],
                        vb: &[],
                        span,
                        ctx,
                    })
                } else {
                    self.unify_int_int(CueUnifierUnifyIntIntArgs {
                        ca: None,
                        ba: &[],
                        va: &[],
                        cb: concrete.as_ref(),
                        bb: &combined_bounds,
                        vb: &combined_vals,
                        span,
                        ctx,
                    })
                }
            }

            (
                VertexValue::Float {
                    concrete,
                    bounds: ba,
                    validators: va,
                },
                VertexValue::Number {
                    bounds: bb,
                    validators: vb,
                },
            )
            | (
                VertexValue::Number {
                    bounds: bb,
                    validators: vb,
                },
                VertexValue::Float {
                    concrete,
                    bounds: ba,
                    validators: va,
                },
            ) => {
                let mut combined_bounds = ba.clone();
                combined_bounds.extend(bb.iter().cloned());
                let mut combined_vals = va.clone();
                combined_vals.extend(vb.iter().cloned());
                self.unify_float_float(CueUnifierUnifyFloatFloatArgs {
                    ca: concrete.as_ref(),
                    ba: &combined_bounds,
                    va: &combined_vals,
                    cb: None,
                    bb: &[],
                    vb: &[],
                    span,
                    ctx,
                })
            }

            (
                VertexValue::Number {
                    bounds: ba,
                    validators: va,
                },
                VertexValue::Number {
                    bounds: bb,
                    validators: vb,
                },
            ) => {
                let mut all_bounds = ba.clone();
                all_bounds.extend(bb.iter().cloned());
                let simplified = match self.bounds.simplify_bounds(BoundCheckerSimplifyBoundsArgs {
                    bounds: &all_bounds,
                    is_int_only: false,
                    arena: ctx.arena_mut(),
                    span,
                }) {
                    Ok(b) => b,
                    Err(e) => return VertexValue::Bottom(e),
                };
                let mut all_vals = va.clone();
                all_vals.extend(vb.iter().cloned());
                VertexValue::Number {
                    bounds: simplified,
                    validators: all_vals,
                }
            }

            (
                VertexValue::String {
                    concrete: ca,
                    bounds: ba,
                    validators: va,
                },
                VertexValue::String {
                    concrete: cb,
                    bounds: bb,
                    validators: vb,
                },
            ) => self.unify_string_string(CueUnifierUnifyStringStringArgs {
                ca: ca.as_deref(),
                ba,
                va,
                cb: cb.as_deref(),
                bb,
                vb,
                span,
                ctx,
            }),

            (
                VertexValue::Bytes {
                    concrete: ca,
                    bounds: ba,
                    validators: va,
                },
                VertexValue::Bytes {
                    concrete: cb,
                    bounds: bb,
                    validators: vb,
                },
            ) => self.unify_bytes_bytes(CueUnifierUnifyBytesBytesArgs {
                ca: ca.as_deref(),
                ba,
                va,
                cb: cb.as_deref(),
                bb,
                vb,
                span,
                ctx,
            }),

            (VertexValue::Struct(sa), VertexValue::Struct(sb)) => {
                self.unify_structs(CueUnifierUnifyStructsArgs { sa, sb, span, ctx })
            }

            (VertexValue::List(la), VertexValue::List(lb)) => {
                self.unify_lists(CueUnifierUnifyListsArgs { la, lb, span, ctx })
            }

            _ => {
                let _ = ops;
                VertexValue::bottom(
                    BottomKind::Conflict,
                    format!(
                        "conflicting values {} and {} (mismatched types)",
                        kind_label(lhs),
                        kind_label(rhs)
                    ),
                    span,
                )
            }
        }
    }
}

struct CueUnifierUnifyDisjunctionsArgs<'a0, 'a1, 'a2> {
    lhs: &'a0 VertexValue,
    rhs: &'a1 VertexValue,
    lhs_vid: Option<VertexId>,
    rhs_vid: Option<VertexId>,
    span: Span,
    ctx: &'a2 mut dyn UnifyHelper,
}

struct CueUnifierUnifyIntIntArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    ca: Option<&'a0 CueInt>,
    ba: &'a1 [BoundConstraint],
    va: &'a2 [Arc<dyn ValidatorConstraint>],
    cb: Option<&'a3 CueInt>,
    bb: &'a4 [BoundConstraint],
    vb: &'a5 [Arc<dyn ValidatorConstraint>],
    span: Span,
    ctx: &'a6 mut dyn UnifyHelper,
}

struct CueUnifierUnifyFloatFloatArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    ca: Option<&'a0 CueFloat>,
    ba: &'a1 [BoundConstraint],
    va: &'a2 [Arc<dyn ValidatorConstraint>],
    cb: Option<&'a3 CueFloat>,
    bb: &'a4 [BoundConstraint],
    vb: &'a5 [Arc<dyn ValidatorConstraint>],
    span: Span,
    ctx: &'a6 mut dyn UnifyHelper,
}

struct CueUnifierUnifyStringStringArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    ca: Option<&'a0 str>,
    ba: &'a1 [BoundConstraint],
    va: &'a2 [Arc<dyn ValidatorConstraint>],
    cb: Option<&'a3 str>,
    bb: &'a4 [BoundConstraint],
    vb: &'a5 [Arc<dyn ValidatorConstraint>],
    span: Span,
    ctx: &'a6 mut dyn UnifyHelper,
}

struct CueUnifierUnifyBytesBytesArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    ca: Option<&'a0 [u8]>,
    ba: &'a1 [BoundConstraint],
    va: &'a2 [Arc<dyn ValidatorConstraint>],
    cb: Option<&'a3 [u8]>,
    bb: &'a4 [BoundConstraint],
    vb: &'a5 [Arc<dyn ValidatorConstraint>],
    span: Span,
    ctx: &'a6 mut dyn UnifyHelper,
}

struct CueUnifierApplyBoundDataToValueArgs<'a0, 'a1, 'a2> {
    bd: &'a0 BoundData,
    other: &'a1 VertexValue,
    span: Span,
    ctx: &'a2 mut dyn UnifyHelper,
}

struct CueUnifierApplyValidatorsToValueArgs<'a0, 'a1, 'a2> {
    vs: &'a0 [Arc<dyn ValidatorConstraint>],
    other: &'a1 VertexValue,
    span: Span,
    ctx: &'a2 mut dyn UnifyHelper,
}

struct CueUnifierValidateConcreteAgainstListArgs<'a0, 'a1, 'a2> {
    val: &'a0 VertexValue,
    vs: &'a1 [Arc<dyn ValidatorConstraint>],
    span: Span,
    ctx: &'a2 mut dyn UnifyHelper,
}

struct CueUnifierUnifyStructsArgs<'a0, 'a1, 'a2> {
    sa: &'a0 StructData,
    sb: &'a1 StructData,
    span: Span,
    ctx: &'a2 mut dyn UnifyHelper,
}

struct CueUnifierUnifyListsArgs<'a0, 'a1, 'a2> {
    la: &'a0 ListData,
    lb: &'a1 ListData,
    span: Span,
    ctx: &'a2 mut dyn UnifyHelper,
}

struct CueUnifierUnifyClosedAndOpenListArgs<'a0, 'a1, 'a2> {
    closed: &'a0 ListData,
    open: &'a1 ListData,
    span: Span,
    ctx: &'a2 mut dyn UnifyHelper,
}

impl<B: BoundChecker, C: ClosednessPolicy, D: DefaultResolver> CueUnifier<B, C, D> {
    fn unify_disjunctions(
        &self,
        CueUnifierUnifyDisjunctionsArgs {
            lhs,
            rhs,
            lhs_vid,
            rhs_vid,
            span,
            ctx,
        }: CueUnifierUnifyDisjunctionsArgs<'_, '_, '_>,
    ) -> VertexValue {
        let lhs_id = lhs_vid.unwrap_or_else(|| ctx.arena_mut().alloc_val(lhs.clone(), span));
        let rhs_id = rhs_vid.unwrap_or_else(|| ctx.arena_mut().alloc_val(rhs.clone(), span));

        let (lhs_variants, lhs_def): (SmallVec<[DisjunctBranch; 4]>, Option<VertexId>) =
            if let VertexValue::Disjunction(d) = lhs {
                (d.variants.clone(), d.default_vertex)
            } else {
                let mut v = SmallVec::new();
                v.push(DisjunctBranch {
                    is_default: false,
                    vertex: lhs_id,
                });
                (v, None)
            };
        let (rhs_variants, rhs_def): (SmallVec<[DisjunctBranch; 4]>, Option<VertexId>) =
            if let VertexValue::Disjunction(d) = rhs {
                (d.variants.clone(), d.default_vertex)
            } else {
                let mut v = SmallVec::new();
                v.push(DisjunctBranch {
                    is_default: false,
                    vertex: rhs_id,
                });
                (v, None)
            };

        let total_pairs = lhs_variants.len() * rhs_variants.len();
        let mut unified_branches = Vec::with_capacity(total_pairs);
        let can_preprune = total_pairs > 1;
        for lv in &lhs_variants {
            for rv in &rhs_variants {
                if can_preprune {
                    let arena = ctx.arena();
                    let lv_node = arena.vertex(lv.vertex);
                    let rv_node = arena.vertex(rv.vertex);
                    if lv_node.state == crate::graph::EvalState::Evaluated
                        && rv_node.state == crate::graph::EvalState::Evaluated
                        && quick_branches_disjoint(&lv_node.value, &rv_node.value, arena)
                    {
                        continue;
                    }
                }
                let uid = ctx.unify_vertices(lv.vertex, rv.vertex, span);
                let eval_uid = ctx.eval_vertex_id(uid);
                if !ctx.arena().vertex(eval_uid).value.is_hard_bottom() {
                    ctx.materialize_for_disjunction_check(eval_uid);
                }
                unified_branches.push((false, eval_uid));
            }
        }
        if unified_branches.is_empty() && !lhs_variants.is_empty() && !rhs_variants.is_empty() {
            let same_kind = lhs_variants.iter().find_map(|lv| {
                let lval = &ctx.arena().vertex(lv.vertex).value;
                rhs_variants.iter().find_map(|rv| {
                    let rval = &ctx.arena().vertex(rv.vertex).value;
                    matches!(
                        (lval, rval),
                        (VertexValue::Struct(_), VertexValue::Struct(_))
                            | (VertexValue::List(_), VertexValue::List(_))
                    )
                    .then_some((lv.vertex, rv.vertex))
                })
            });
            let (lv_fallback, rv_fallback) =
                same_kind.unwrap_or((lhs_variants[0].vertex, rhs_variants[0].vertex));
            let uid = ctx.unify_vertices(lv_fallback, rv_fallback, span);
            let eval_uid = ctx.eval_vertex_id(uid);
            if !ctx.arena().vertex(eval_uid).value.is_hard_bottom() {
                ctx.materialize_for_disjunction_check(eval_uid);
            }
            unified_branches.push((false, eval_uid));
        }

        // Compute combined default per Rules U1 & U2
        let combined_default = match (lhs_def, rhs_def) {
            (Some(dl), Some(dr)) => {
                let ud = ctx.unify_vertices(dl, dr, span);
                let eval_ud = ctx.eval_vertex_id(ud);
                if has_any_hard_or_immediate_bottom(&ctx.arena().vertex(eval_ud).value, ctx.arena())
                {
                    None
                } else {
                    Some(eval_ud)
                }
            }
            (Some(dl), None) => {
                let ud = ctx.unify_vertices(dl, rhs_id, span);
                let eval_ud = ctx.eval_vertex_id(ud);
                if has_any_hard_or_immediate_bottom(&ctx.arena().vertex(eval_ud).value, ctx.arena())
                {
                    None
                } else {
                    Some(eval_ud)
                }
            }
            (None, Some(dr)) => {
                let ud = ctx.unify_vertices(lhs_id, dr, span);
                let eval_ud = ctx.eval_vertex_id(ud);
                if has_any_hard_or_immediate_bottom(&ctx.arena().vertex(eval_ud).value, ctx.arena())
                {
                    None
                } else {
                    Some(eval_ud)
                }
            }
            (None, None) => None,
        };

        let mut norm = {
            let (arena, interner) = ctx.arena_and_interner_mut();
            self.defaults.normalize_disjunction_with_interner(
                DefaultResolverNormalizeDisjunctionWithInternerArgs {
                    branches: unified_branches,
                    is_marked_disjunction: false,
                    arena,
                    interner,
                    span,
                },
            )
        };

        if let VertexValue::Disjunction(ref mut dd_arc) = norm {
            let dd = Arc::make_mut(dd_arc);
            if let Some(def_vid) = combined_default {
                // Only set `default_vertex` if `def_vid` resolves to a concrete/unambiguous branch
                let is_ambig = matches!(
                    &ctx.arena().vertex(def_vid).value,
                    VertexValue::Disjunction(d) if d.default_vertex.is_none()
                );
                dd.has_marked_default = true;
                dd.default_vertex = if is_ambig { None } else { Some(def_vid) };
                if let Some(dv) = dd.default_vertex {
                    let ops = CueNumericOps::default();
                    for v in &mut dd.variants {
                        v.is_default = v.vertex == dv
                            || vertex_values_structurally_equal(
                                VertexValuesStructurallyEqualArgs {
                                    a: &ctx.arena().vertex(v.vertex).value,
                                    b: &ctx.arena().vertex(dv).value,
                                    arena: ctx.arena(),
                                    ops,
                                },
                            ) == Some(true);
                    }
                }
            } else {
                dd.default_vertex = None;
                for v in &mut dd.variants {
                    v.is_default = false;
                }
            }
        }
        norm
    }

    #[allow(clippy::too_many_arguments)]
    fn unify_int_int(
        &self,
        CueUnifierUnifyIntIntArgs {
            ca,
            ba,
            va,
            cb,
            bb,
            vb,
            span,
            ctx,
        }: CueUnifierUnifyIntIntArgs<'_, '_, '_, '_, '_, '_, '_>,
    ) -> VertexValue {
        let mut all_bounds: Vec<BoundConstraint> = Vec::with_capacity(ba.len() + bb.len());
        all_bounds.extend(ba.iter().cloned());
        all_bounds.extend(bb.iter().cloned());
        let simplified = match self.bounds.simplify_bounds(BoundCheckerSimplifyBoundsArgs {
            bounds: &all_bounds,
            is_int_only: true,
            arena: ctx.arena_mut(),
            span,
        }) {
            Ok(b) => b,
            Err(e) => return VertexValue::Bottom(e),
        };
        let mut all_vals: Vec<Arc<dyn ValidatorConstraint>> =
            Vec::with_capacity(va.len() + vb.len());
        all_vals.extend(va.iter().cloned());
        all_vals.extend(vb.iter().cloned());

        let concrete = match (ca, cb) {
            (Some(a), Some(b)) => {
                if a == b {
                    Some(a.clone())
                } else {
                    return VertexValue::bottom(
                        BottomKind::Conflict,
                        format!("conflicting values {a} and {b}"),
                        span,
                    );
                }
            }
            (Some(a), None) | (None, Some(a)) => Some(a.clone()),
            (None, None) => None,
        };

        if let Some(ref c) = concrete {
            let has_float_bound = simplified
                .iter()
                .any(|b| matches!(b.rhs, BoundRhs::Float(_)));
            let val_to_check = VertexValue::int(c.clone());
            for b in &simplified {
                if let Err(e) = ctx.check_bound_vs_value(b, &val_to_check, span) {
                    return VertexValue::Bottom(e);
                }
            }
            if !all_vals.is_empty() {
                let mut temp = val_to_check.clone();
                temp = self.validate_concrete_against_list(
                    CueUnifierValidateConcreteAgainstListArgs {
                        val: &temp,
                        vs: &all_vals,
                        span,
                        ctx,
                    },
                );
                if temp.is_bottom() {
                    return temp;
                }
            }
            if self.bounds.promotes_float_bounds() && has_float_bound {
                return VertexValue::float(CueFloat::from_cue_int(c));
            }
            return VertexValue::int(c.clone());
        }

        VertexValue::Int {
            concrete: None,
            bounds: simplified,
            validators: all_vals,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn unify_float_float(
        &self,
        CueUnifierUnifyFloatFloatArgs {
            ca,
            ba,
            va,
            cb,
            bb,
            vb,
            span,
            ctx,
        }: CueUnifierUnifyFloatFloatArgs<'_, '_, '_, '_, '_, '_, '_>,
    ) -> VertexValue {
        let mut all_bounds: Vec<BoundConstraint> = Vec::with_capacity(ba.len() + bb.len());
        all_bounds.extend(ba.iter().cloned());
        all_bounds.extend(bb.iter().cloned());
        let simplified = match self.bounds.simplify_bounds(BoundCheckerSimplifyBoundsArgs {
            bounds: &all_bounds,
            is_int_only: false,
            arena: ctx.arena_mut(),
            span,
        }) {
            Ok(b) => b,
            Err(e) => return VertexValue::Bottom(e),
        };
        let mut all_vals: Vec<Arc<dyn ValidatorConstraint>> =
            Vec::with_capacity(va.len() + vb.len());
        all_vals.extend(va.iter().cloned());
        all_vals.extend(vb.iter().cloned());

        let concrete = match (ca, cb) {
            (Some(a), Some(b)) => {
                if a == b {
                    Some(a.clone())
                } else {
                    return VertexValue::bottom(
                        BottomKind::Conflict,
                        format!("conflicting values {a} and {b}"),
                        span,
                    );
                }
            }
            (Some(a), None) | (None, Some(a)) => Some(a.clone()),
            (None, None) => None,
        };

        if let Some(ref c) = concrete {
            let val_to_check = VertexValue::float(c.clone());
            for b in &simplified {
                if let Err(e) = ctx.check_bound_vs_value(b, &val_to_check, span) {
                    return VertexValue::Bottom(e);
                }
            }
            if !all_vals.is_empty() {
                let temp = self.validate_concrete_against_list(
                    CueUnifierValidateConcreteAgainstListArgs {
                        val: &val_to_check,
                        vs: &all_vals,
                        span,
                        ctx,
                    },
                );
                if temp.is_bottom() {
                    return temp;
                }
            }
            return VertexValue::float(c.clone());
        }

        VertexValue::Float {
            concrete: None,
            bounds: simplified,
            validators: all_vals,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn unify_string_string(
        &self,
        CueUnifierUnifyStringStringArgs {
            ca,
            ba,
            va,
            cb,
            bb,
            vb,
            span,
            ctx,
        }: CueUnifierUnifyStringStringArgs<'_, '_, '_, '_, '_, '_, '_>,
    ) -> VertexValue {
        let mut all_bounds: Vec<BoundConstraint> = Vec::with_capacity(ba.len() + bb.len());
        all_bounds.extend(ba.iter().cloned());
        all_bounds.extend(bb.iter().cloned());
        let simplified = match self.bounds.simplify_bounds(BoundCheckerSimplifyBoundsArgs {
            bounds: &all_bounds,
            is_int_only: false,
            arena: ctx.arena_mut(),
            span,
        }) {
            Ok(b) => b,
            Err(e) => return VertexValue::Bottom(e),
        };
        let mut all_vals: Vec<Arc<dyn ValidatorConstraint>> =
            Vec::with_capacity(va.len() + vb.len());
        all_vals.extend(va.iter().cloned());
        all_vals.extend(vb.iter().cloned());

        let concrete = match (ca, cb) {
            (Some(a), Some(b)) => {
                if a == b {
                    Some(a.to_string())
                } else {
                    return VertexValue::bottom(
                        BottomKind::Conflict,
                        format!("conflicting values {a:?} and {b:?}"),
                        span,
                    );
                }
            }
            (Some(a), None) | (None, Some(a)) => Some(a.to_string()),
            (None, None) => None,
        };

        if let Some(c) = concrete {
            let val_to_check = VertexValue::string(c);
            for b in &simplified {
                if let Err(e) = ctx.check_bound_vs_value(b, &val_to_check, span) {
                    return VertexValue::Bottom(e);
                }
            }
            if !all_vals.is_empty() {
                return self.validate_concrete_against_list(
                    CueUnifierValidateConcreteAgainstListArgs {
                        val: &val_to_check,
                        vs: &all_vals,
                        span,
                        ctx,
                    },
                );
            }
            return val_to_check;
        }

        VertexValue::String {
            concrete: None,
            bounds: simplified,
            validators: all_vals,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn unify_bytes_bytes(
        &self,
        CueUnifierUnifyBytesBytesArgs {
            ca,
            ba,
            va,
            cb,
            bb,
            vb,
            span,
            ctx,
        }: CueUnifierUnifyBytesBytesArgs<'_, '_, '_, '_, '_, '_, '_>,
    ) -> VertexValue {
        let mut all_bounds: Vec<BoundConstraint> = Vec::with_capacity(ba.len() + bb.len());
        all_bounds.extend(ba.iter().cloned());
        all_bounds.extend(bb.iter().cloned());
        let simplified = match self.bounds.simplify_bounds(BoundCheckerSimplifyBoundsArgs {
            bounds: &all_bounds,
            is_int_only: false,
            arena: ctx.arena_mut(),
            span,
        }) {
            Ok(b) => b,
            Err(e) => return VertexValue::Bottom(e),
        };
        let mut all_vals: Vec<Arc<dyn ValidatorConstraint>> =
            Vec::with_capacity(va.len() + vb.len());
        all_vals.extend(va.iter().cloned());
        all_vals.extend(vb.iter().cloned());

        let concrete = match (ca, cb) {
            (Some(a), Some(b)) => {
                if a == b {
                    Some(a.to_vec())
                } else {
                    return VertexValue::bottom(
                        BottomKind::Conflict,
                        "conflicting bytes values",
                        span,
                    );
                }
            }
            (Some(a), None) | (None, Some(a)) => Some(a.to_vec()),
            (None, None) => None,
        };

        if let Some(c) = concrete {
            let val_to_check = VertexValue::bytes(c);
            for b in &simplified {
                if let Err(e) = ctx.check_bound_vs_value(b, &val_to_check, span) {
                    return VertexValue::Bottom(e);
                }
            }
            if !all_vals.is_empty() {
                return self.validate_concrete_against_list(
                    CueUnifierValidateConcreteAgainstListArgs {
                        val: &val_to_check,
                        vs: &all_vals,
                        span,
                        ctx,
                    },
                );
            }
            return val_to_check;
        }

        VertexValue::Bytes {
            concrete: None,
            bounds: simplified,
            validators: all_vals,
        }
    }

    fn apply_bound_data_to_value(
        &self,
        CueUnifierApplyBoundDataToValueArgs {
            bd,
            other,
            span,
            ctx,
        }: CueUnifierApplyBoundDataToValueArgs<'_, '_, '_>,
    ) -> VertexValue {
        match other {
            VertexValue::Bound(other_bd) => {
                let mut all_c = bd.constraints.clone();
                all_c.extend(other_bd.constraints.iter().cloned());
                let simplified = match self.bounds.simplify_bounds(BoundCheckerSimplifyBoundsArgs {
                    bounds: &all_c,
                    is_int_only: false,
                    arena: ctx.arena_mut(),
                    span,
                }) {
                    Ok(b) => b,
                    Err(e) => return VertexValue::Bottom(e),
                };
                let mut all_v = bd.validators.clone();
                all_v.extend(other_bd.validators.iter().cloned());
                VertexValue::bound_val(BoundData {
                    constraints: simplified.into_iter().collect(),
                    validators: all_v,
                })
            }
            VertexValue::Int {
                concrete,
                bounds,
                validators,
            } => self.unify_int_int(CueUnifierUnifyIntIntArgs {
                ca: concrete.as_ref(),
                ba: &bd.constraints,
                va: &bd.validators,
                cb: None,
                bb: bounds,
                vb: validators,
                span,
                ctx,
            }),
            VertexValue::Float {
                concrete,
                bounds,
                validators,
            } => self.unify_float_float(CueUnifierUnifyFloatFloatArgs {
                ca: concrete.as_ref(),
                ba: &bd.constraints,
                va: &bd.validators,
                cb: None,
                bb: bounds,
                vb: validators,
                span,
                ctx,
            }),
            VertexValue::Number { bounds, validators } => {
                let mut all_bounds = bd.constraints.to_vec();
                all_bounds.extend(bounds.iter().cloned());
                let simplified = match self.bounds.simplify_bounds(BoundCheckerSimplifyBoundsArgs {
                    bounds: &all_bounds,
                    is_int_only: false,
                    arena: ctx.arena_mut(),
                    span,
                }) {
                    Ok(b) => b,
                    Err(e) => return VertexValue::Bottom(e),
                };
                let mut all_vals = bd.validators.to_vec();
                all_vals.extend(validators.iter().cloned());
                VertexValue::Number {
                    bounds: simplified,
                    validators: all_vals,
                }
            }
            VertexValue::String {
                concrete,
                bounds,
                validators,
            } => self.unify_string_string(CueUnifierUnifyStringStringArgs {
                ca: concrete.as_deref(),
                ba: &bd.constraints,
                va: &bd.validators,
                cb: None,
                bb: bounds,
                vb: validators,
                span,
                ctx,
            }),
            VertexValue::Bytes {
                concrete,
                bounds,
                validators,
            } => self.unify_bytes_bytes(CueUnifierUnifyBytesBytesArgs {
                ca: concrete.as_deref(),
                ba: &bd.constraints,
                va: &bd.validators,
                cb: None,
                bb: bounds,
                vb: validators,
                span,
                ctx,
            }),
            other_val => {
                for b in &bd.constraints {
                    if let Err(e) = ctx.check_bound_vs_value(b, other_val, span) {
                        return VertexValue::Bottom(e);
                    }
                }
                if !bd.validators.is_empty() {
                    return self.validate_concrete_against_list(
                        CueUnifierValidateConcreteAgainstListArgs {
                            val: other_val,
                            vs: &bd.validators,
                            span,
                            ctx,
                        },
                    );
                }
                other_val.clone()
            }
        }
    }

    fn apply_validators_to_value(
        &self,
        CueUnifierApplyValidatorsToValueArgs {
            vs,
            other,
            span,
            ctx,
        }: CueUnifierApplyValidatorsToValueArgs<'_, '_, '_>,
    ) -> VertexValue {
        // Check expected kind compatibility across validators
        for v in vs {
            let ek = v.expected_kind();
            let mismatch = !matches!(
                (ek, other),
                (rscue_core::ValueKind::Top, _)
                    | (rscue_core::ValueKind::String, VertexValue::String { .. })
                    | (rscue_core::ValueKind::Bytes, VertexValue::Bytes { .. })
                    | (
                        rscue_core::ValueKind::Int,
                        VertexValue::Int { .. } | VertexValue::Number { .. }
                    )
                    | (
                        rscue_core::ValueKind::Float,
                        VertexValue::Float { .. } | VertexValue::Number { .. }
                    )
                    | (
                        rscue_core::ValueKind::Number,
                        VertexValue::Int { .. }
                            | VertexValue::Float { .. }
                            | VertexValue::Number { .. }
                    )
                    | (rscue_core::ValueKind::Bool, VertexValue::Bool(_))
                    | (rscue_core::ValueKind::List, VertexValue::List(_))
                    | (rscue_core::ValueKind::Struct, VertexValue::Struct(_))
                    | (_, VertexValue::Validator(_) | VertexValue::Bound(_))
            );
            if mismatch {
                return VertexValue::bottom(
                    BottomKind::Conflict,
                    format!(
                        "conflicting values {} and {}",
                        kind_label(other),
                        v.describe()
                    ),
                    span,
                );
            }
        }

        match other {
            // Bool has no validator slot. Keep the type in the conjunction
            // until a concrete true or false is available for validation.
            VertexValue::Bool(None) => {
                let mut validators: Vec<Arc<dyn ValidatorConstraint>> =
                    Vec::with_capacity(vs.len() + 1);
                validators.push(Arc::new(BoolConstraint));
                validators.extend(vs.iter().cloned());
                VertexValue::Validator(validators)
            }
            VertexValue::Validator(vb) => {
                let mut combined = Vec::with_capacity(vs.len() + vb.len());
                combined.extend(vs.iter().cloned());
                combined.extend(vb.iter().cloned());
                VertexValue::Validator(combined)
            }
            VertexValue::Bound(bd) => {
                let mut out = bd.clone();
                out.validators.extend(vs.iter().cloned());
                VertexValue::Bound(out)
            }
            VertexValue::Int {
                concrete: None,
                bounds,
                validators,
            } => {
                let mut out_v = validators.clone();
                out_v.extend(vs.iter().cloned());
                VertexValue::Int {
                    concrete: None,
                    bounds: bounds.clone(),
                    validators: out_v,
                }
            }
            VertexValue::Float {
                concrete: None,
                bounds,
                validators,
            } => {
                let mut out_v = validators.clone();
                out_v.extend(vs.iter().cloned());
                VertexValue::Float {
                    concrete: None,
                    bounds: bounds.clone(),
                    validators: out_v,
                }
            }
            VertexValue::Number { bounds, validators } => {
                let mut out_v = validators.clone();
                out_v.extend(vs.iter().cloned());
                VertexValue::Number {
                    bounds: bounds.clone(),
                    validators: out_v,
                }
            }
            VertexValue::String {
                concrete: None,
                bounds,
                validators,
            } => {
                let mut out_v = validators.clone();
                out_v.extend(vs.iter().cloned());
                VertexValue::String {
                    concrete: None,
                    bounds: bounds.clone(),
                    validators: out_v,
                }
            }
            VertexValue::Bytes {
                concrete: None,
                bounds,
                validators,
            } => {
                let mut out_v = validators.clone();
                out_v.extend(vs.iter().cloned());
                VertexValue::Bytes {
                    concrete: None,
                    bounds: bounds.clone(),
                    validators: out_v,
                }
            }
            other_val => {
                self.validate_concrete_against_list(CueUnifierValidateConcreteAgainstListArgs {
                    val: other_val,
                    vs,
                    span,
                    ctx,
                })
            }
        }
    }

    #[expect(
        clippy::unused_self,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    fn validate_concrete_against_list(
        &self,
        CueUnifierValidateConcreteAgainstListArgs { val, vs, span, ctx }: CueUnifierValidateConcreteAgainstListArgs<'_, '_, '_>,
    ) -> VertexValue {
        match val {
            VertexValue::List(list) => {
                let elem_ids = list.elems.clone();
                for eid in elem_ids {
                    ctx.eval_vertex_id(eid);
                }
            }
            VertexValue::Struct(st) => {
                let fids: Vec<VertexId> = st.fields.iter().map(|f| f.value).collect();
                for fid in fids {
                    ctx.eval_vertex_id(fid);
                }
            }
            _ => {}
        }

        let mut incomplete = None;
        for v in vs {
            let result = match v
                .evaluator_constraint()
                .and_then(|c| c.downcast_ref::<crate::match_n::MatchN>())
            {
                Some(matcher) => matcher.check(val, span, ctx),
                None => v.validate(&ArenaView::from_value(val, ctx.arena(), ctx.interner())),
            };
            if let Err(e) = result {
                if !e.kind.is_incomplete() {
                    return VertexValue::bottom(e.kind, e.message, span);
                }
                incomplete = Some(e);
            }
        }
        match val {
            VertexValue::List(list) => {
                let mut out_l = (**list).clone();
                for v in vs {
                    out_l.validators.push(Arc::clone(v));
                }
                VertexValue::list_val(out_l)
            }
            VertexValue::Struct(st) => {
                let mut out_s = (**st).clone();
                for v in vs {
                    out_s.validators.push(Arc::clone(v));
                }
                VertexValue::struct_val(out_s)
            }
            _ if let Some(e) = incomplete => VertexValue::bottom(e.kind, e.message, span),
            _ => val.clone(),
        }
    }

    #[expect(
        clippy::similar_names,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    fn unify_structs(
        &self,
        CueUnifierUnifyStructsArgs { sa, sb, span, ctx }: CueUnifierUnifyStructsArgs<'_, '_, '_>,
    ) -> VertexValue {
        let mut combined_validators = sa.validators.clone();
        combined_validators.extend(sb.validators.iter().cloned());

        let mut out = StructData {
            has_pending_fields: sa.has_pending_fields || sb.has_pending_fields,
            has_ellipsis: sa.has_ellipsis || sb.has_ellipsis,
            is_closed: sa.is_closed || sb.is_closed,
            validators: SmallVec::new(),
            ..Default::default()
        };
        for attr in &sa.attrs {
            out.push_attr(attr.clone());
        }
        for attr in &sb.attrs {
            out.push_attr(attr.clone());
        }
        for cs in sa.closed_sets.iter().chain(sb.closed_sets.iter()) {
            if cs.from_enclosing_def
                && let Some(de) = cs.def_env
                && let Some(existing) = out
                    .closed_sets
                    .iter_mut()
                    .find(|e| e.from_enclosing_def && e.def_env == Some(de))
            {
                for &lbl in &cs.allowed_fields {
                    if !existing.allowed_fields.contains(&lbl) {
                        existing.allowed_fields.push(lbl);
                    }
                }
                existing.patterns.extend(cs.patterns.iter().copied());
                continue;
            }
            out.closed_sets.push(cs.clone());
        }
        if out.closed_sets.len() > 1
            && out
                .closed_sets
                .iter()
                .any(|cs| cs.from_enclosing_def && cs.closed_group.is_some())
        {
            let snap = out.closed_sets.clone();
            for cs in &mut out.closed_sets {
                if cs.from_enclosing_def
                    && let Some(cg) = cs.closed_group
                {
                    for sib in &snap {
                        if sib.closed_group == Some(cg) || sib.parent_groups.contains(&cg) {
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
        }
        let sa_groups = collect_struct_parent_groups(sa);
        let sb_groups = collect_struct_parent_groups(sb);
        out.patterns.extend(sa.patterns.iter().cloned());
        out.patterns.extend(sb.patterns.iter().cloned());

        let mut sa_only_indices: SmallVec<[usize; 4]> = SmallVec::new();
        let mut sb_only_indices: SmallVec<[usize; 4]> = SmallVec::new();

        let need_iso_sa = !sb.patterns.is_empty();
        let need_iso_sb = !sa.patterns.is_empty();

        out.fields.reserve(sa.fields.len() + sb.fields.len());
        for fa in &sa.fields {
            let (constraint, value, fb_attrs) = if let Some(fb) = sb.get_field(fa.label) {
                let fa_v = if sa_groups.is_empty() {
                    fa.value
                } else {
                    ctx.propagate_parent_groups(fa.value, &sa_groups, span)
                };
                let fb_v = if sb_groups.is_empty() {
                    fb.value
                } else {
                    ctx.propagate_parent_groups(fb.value, &sb_groups, span)
                };
                let unified_val = ctx.unify_vertices(fa_v, fb_v, span);
                (
                    merge_field_constraint(fa.constraint, fb.constraint),
                    unified_val,
                    Some(&fb.attrs),
                )
            } else {
                let fv = if !sa_groups.is_empty() {
                    ctx.propagate_parent_groups(fa.value, &sa_groups, span)
                } else if need_iso_sa {
                    ctx.clone_vertex(fa.value)
                } else {
                    fa.value
                };
                (fa.constraint, fv, None)
            };
            let slot_idx = out.fields.len();
            out.fields.push(crate::graph::FieldSlot {
                label: fa.label,
                constraint,
                attrs: fa.attrs.clone(),
                value,
                from_embedding: false,
            });
            if let Some(fb_attrs) = fb_attrs {
                for a in fb_attrs {
                    out.push_field_attr(slot_idx, a.clone());
                }
            }
            if fb_attrs.is_none() {
                sa_only_indices.push(slot_idx);
            }
        }
        for fb in &sb.fields {
            if sa.get_field(fb.label).is_none() {
                let fv = if !sb_groups.is_empty() {
                    ctx.propagate_parent_groups(fb.value, &sb_groups, span)
                } else if need_iso_sb {
                    ctx.clone_vertex(fb.value)
                } else {
                    fb.value
                };
                let slot_idx = out.fields.len();
                out.fields.push(crate::graph::FieldSlot {
                    label: fb.label,
                    constraint: fb.constraint,
                    attrs: fb.attrs.clone(),
                    value: fv,
                    from_embedding: false,
                });
                sb_only_indices.push(slot_idx);
            }
        }
        out.rebuild_field_index();

        if !sb.patterns.is_empty() && !sa_only_indices.is_empty() {
            let mut tmp: SmallVec<[FieldSlot; 4]> = sa_only_indices
                .iter()
                .map(|&i| out.fields[i].clone())
                .collect();
            ctx.apply_patterns_to_fields(&sb.patterns, &mut tmp, span);
            for (&orig_idx, updated) in sa_only_indices.iter().zip(tmp) {
                out.fields[orig_idx] = updated;
            }
        }
        if !sa.patterns.is_empty() && !sb_only_indices.is_empty() {
            let mut tmp: SmallVec<[FieldSlot; 4]> = sb_only_indices
                .iter()
                .map(|&i| out.fields[i].clone())
                .collect();
            ctx.apply_patterns_to_fields(&sa.patterns, &mut tmp, span);
            for (&orig_idx, updated) in sb_only_indices.iter().zip(tmp) {
                out.fields[orig_idx] = updated;
            }
        }

        for &os in &sa.origin_structs {
            if !out.origin_structs.contains(&os) {
                out.origin_structs.push(os);
            }
        }
        for &os in &sb.origin_structs {
            if !out.origin_structs.contains(&os) {
                out.origin_structs.push(os);
            }
        }

        if sa.field_chains.is_empty() {
            let labels: SmallVec<[LabelId; 8]> = sa
                .fields
                .iter()
                .filter(|f| f.label.is_regular())
                .map(|f| f.label)
                .collect();
            if !labels.is_empty() {
                out.field_chains.push(crate::graph::FieldChain {
                    file: span.file,
                    pos: span.start,
                    is_explicit: true,
                    is_comp: false,
                    is_for: false,
                    labels,
                });
            }
        } else {
            out.field_chains.extend(sa.field_chains.iter().cloned());
        }
        if sb.field_chains.is_empty() {
            let labels: SmallVec<[LabelId; 8]> = sb
                .fields
                .iter()
                .filter(|f| f.label.is_regular())
                .map(|f| f.label)
                .collect();
            if !labels.is_empty() {
                out.field_chains.push(crate::graph::FieldChain {
                    file: span.file,
                    pos: span.start,
                    is_explicit: true,
                    is_comp: false,
                    is_for: false,
                    labels,
                });
            }
        } else {
            out.field_chains.extend(sb.field_chains.iter().cloned());
        }

        if out.embedded_scalar.is_some() && out.fields.iter().any(|f| f.label.is_regular()) {
            return VertexValue::bottom(
                BottomKind::Conflict,
                "cannot unify scalar value with struct containing regular fields",
                span,
            );
        }

        ctx.check_closedness_on_struct(&mut out, span);
        let res = VertexValue::struct_val(out);
        if combined_validators.is_empty() {
            res
        } else {
            self.validate_concrete_against_list(CueUnifierValidateConcreteAgainstListArgs {
                val: &res,
                vs: &combined_validators,
                span,
                ctx,
            })
        }
    }

    #[expect(
        clippy::similar_names,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    fn unify_lists(
        &self,
        CueUnifierUnifyListsArgs { la, lb, span, ctx }: CueUnifierUnifyListsArgs<'_, '_, '_>,
    ) -> VertexValue {
        let mut combined_validators = la.validators.clone();
        combined_validators.extend(lb.validators.iter().cloned());

        let base = match (la.is_open, lb.is_open) {
            (false, false) => {
                if la.elems.len() != lb.elems.len() {
                    return VertexValue::bottom(
                        BottomKind::Conflict,
                        format!(
                            "incompatible list lengths ({} and {})",
                            la.elems.len(),
                            lb.elems.len()
                        ),
                        span,
                    );
                }
                let elems = la
                    .elems
                    .iter()
                    .zip(lb.elems.iter())
                    .map(|(&ea, &eb)| {
                        lazy_unify_list_elem(LazyUnifyListElemArgs { ea, eb, span, ctx })
                    })
                    .collect();
                VertexValue::list_val(ListData {
                    elems,
                    is_open: false,
                    open_elem: None,
                    validators: SmallVec::new(),
                })
            }
            (false, true) => {
                self.unify_closed_and_open_list(CueUnifierUnifyClosedAndOpenListArgs {
                    closed: la,
                    open: lb,
                    span,
                    ctx,
                })
            }
            (true, false) => {
                self.unify_closed_and_open_list(CueUnifierUnifyClosedAndOpenListArgs {
                    closed: lb,
                    open: la,
                    span,
                    ctx,
                })
            }
            (true, true) => {
                let max_len = la.elems.len().max(lb.elems.len());
                let mut elems = Vec::with_capacity(max_len);
                let tail_a = la
                    .open_elem
                    .unwrap_or_else(|| ctx.arena_mut().alloc_val(VertexValue::Top, span));
                let tail_b = lb
                    .open_elem
                    .unwrap_or_else(|| ctx.arena_mut().alloc_val(VertexValue::Top, span));
                for i in 0..max_len {
                    let ea = la.elems.get(i).copied().unwrap_or(tail_a);
                    let eb = lb.elems.get(i).copied().unwrap_or(tail_b);
                    elems.push(lazy_unify_list_elem(LazyUnifyListElemArgs {
                        ea,
                        eb,
                        span,
                        ctx,
                    }));
                }
                let combined_tail = if tail_a == tail_b {
                    tail_a
                } else if matches!(ctx.arena().vertex(tail_a).value, VertexValue::Top)
                    && ctx.arena().vertex(tail_a).conjuncts.is_empty()
                {
                    tail_b
                } else if matches!(ctx.arena().vertex(tail_b).value, VertexValue::Top)
                    && ctx.arena().vertex(tail_b).conjuncts.is_empty()
                {
                    tail_a
                } else {
                    let tail_env = ctx
                        .arena()
                        .vertex(tail_a)
                        .conjuncts
                        .first()
                        .map(|c| c.env)
                        .or_else(|| ctx.arena().vertex(tail_b).conjuncts.first().map(|c| c.env));
                    if let Some(env) = tail_env {
                        let v = crate::graph::Vertex::new(span);
                        let vid = ctx.arena_mut().alloc_vertex(v);
                        ctx.arena_mut()
                            .vertex_mut(vid)
                            .conjuncts
                            .push(crate::graph::Conjunct {
                                env,
                                source: crate::graph::ConjunctSource::Vertex(tail_a),
                                close_mode: crate::graph::CloseMode::Open,
                                span,
                                caller_env: None,
                            });
                        ctx.arena_mut()
                            .vertex_mut(vid)
                            .conjuncts
                            .push(crate::graph::Conjunct {
                                env,
                                source: crate::graph::ConjunctSource::Vertex(tail_b),
                                close_mode: crate::graph::CloseMode::Open,
                                span,
                                caller_env: None,
                            });
                        vid
                    } else {
                        ctx.unify_vertices(tail_a, tail_b, span)
                    }
                };
                // Only collapse to closed list if already evaluated as hard bottom (e.g. [...int] & [...string])
                let eval_tail_already =
                    !matches!(ctx.arena().vertex(combined_tail).value, VertexValue::Top);
                if !eval_tail_already
                    && !ctx.arena().vertex(tail_a).conjuncts.is_empty()
                    && !ctx.arena().vertex(tail_b).conjuncts.is_empty()
                {
                    // Check for trivial scalar/type tail collapse only when tail isn't a struct/disjunction
                    let ta_scalar = matches!(
                        ctx.arena().vertex(tail_a).value,
                        VertexValue::Int { .. }
                            | VertexValue::Float { .. }
                            | VertexValue::String { .. }
                            | VertexValue::Bytes { .. }
                            | VertexValue::Bool(_)
                            | VertexValue::Null
                    );
                    let tb_scalar = matches!(
                        ctx.arena().vertex(tail_b).value,
                        VertexValue::Int { .. }
                            | VertexValue::Float { .. }
                            | VertexValue::String { .. }
                            | VertexValue::Bytes { .. }
                            | VertexValue::Bool(_)
                            | VertexValue::Null
                    );
                    if ta_scalar && tb_scalar {
                        let ev = ctx.eval_vertex_id(combined_tail);
                        if ctx.arena().vertex(ev).value.is_hard_bottom() {
                            return VertexValue::list_val(ListData {
                                elems,
                                is_open: false,
                                open_elem: None,
                                validators: SmallVec::new(),
                            });
                        }
                    }
                }
                if ctx.arena().vertex(combined_tail).value.is_hard_bottom() {
                    VertexValue::list_val(ListData {
                        elems,
                        is_open: false,
                        open_elem: None,
                        validators: SmallVec::new(),
                    })
                } else {
                    VertexValue::list_val(ListData {
                        elems,
                        is_open: true,
                        open_elem: Some(combined_tail),
                        validators: SmallVec::new(),
                    })
                }
            }
        };

        if base.is_bottom() || combined_validators.is_empty() {
            base
        } else {
            self.validate_concrete_against_list(CueUnifierValidateConcreteAgainstListArgs {
                val: &base,
                vs: &combined_validators,
                span,
                ctx,
            })
        }
    }

    #[expect(
        clippy::unused_self,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    fn unify_closed_and_open_list(
        &self,
        CueUnifierUnifyClosedAndOpenListArgs {
            closed,
            open,
            span,
            ctx,
        }: CueUnifierUnifyClosedAndOpenListArgs<'_, '_, '_>,
    ) -> VertexValue {
        if closed.elems.len() < open.elems.len() {
            return VertexValue::bottom(
                BottomKind::Conflict,
                format!(
                    "incompatible list lengths ({} and at least {})",
                    closed.elems.len(),
                    open.elems.len()
                ),
                span,
            );
        }
        let tail = open
            .open_elem
            .unwrap_or_else(|| ctx.arena_mut().alloc_val(VertexValue::Top, span));
        let mut elems = Vec::with_capacity(closed.elems.len());
        for (i, &ec) in closed.elems.iter().enumerate() {
            let eo = open.elems.get(i).copied().unwrap_or(tail);
            elems.push(lazy_unify_list_elem(LazyUnifyListElemArgs {
                ea: ec,
                eb: eo,
                span,
                ctx,
            }));
        }
        VertexValue::list_val(ListData {
            elems,
            is_open: false,
            open_elem: None,
            validators: SmallVec::new(),
        })
    }
}

struct LazyUnifyListElemArgs<'a0> {
    ea: VertexId,
    eb: VertexId,
    span: Span,
    ctx: &'a0 mut dyn UnifyHelper,
}

fn lazy_unify_list_elem(
    LazyUnifyListElemArgs { ea, eb, span, ctx }: LazyUnifyListElemArgs<'_>,
) -> VertexId {
    if ea == eb {
        return ea;
    }
    if matches!(ctx.arena().vertex(ea).value, VertexValue::Top)
        && ctx.arena().vertex(ea).conjuncts.is_empty()
        && ctx.arena().vertex(ea).state == crate::graph::EvalState::Evaluated
    {
        return eb;
    }
    if matches!(ctx.arena().vertex(eb).value, VertexValue::Top)
        && ctx.arena().vertex(eb).conjuncts.is_empty()
        && ctx.arena().vertex(eb).state == crate::graph::EvalState::Evaluated
    {
        return ea;
    }
    let env = ctx
        .arena()
        .vertex(ea)
        .conjuncts
        .first()
        .or_else(|| ctx.arena().vertex(eb).conjuncts.first())
        .map_or_else(|| crate::graph::EnvId::from_raw(0), |c| c.env);
    let mut conjs = smallvec::SmallVec::new();
    conjs.push(crate::graph::Conjunct {
        env,
        source: crate::graph::ConjunctSource::Vertex(ea),
        close_mode: crate::graph::CloseMode::Open,
        span,
        caller_env: None,
    });
    conjs.push(crate::graph::Conjunct {
        env,
        source: crate::graph::ConjunctSource::Vertex(eb),
        close_mode: crate::graph::CloseMode::Open,
        span,
        caller_env: None,
    });
    let mut v = crate::graph::Vertex::new(span);
    v.lazy_list_pair = true;
    v.conjuncts = conjs;
    ctx.arena_mut().alloc_vertex(v)
}

// ============================================================================
// Shared Lattice Helpers
// ============================================================================

/// Arguments for [`vertex_values_structurally_equal`].
pub struct VertexValuesStructurallyEqualArgs<'a0, 'a1, 'a2> {
    /// The `a` argument.
    pub a: &'a0 VertexValue,
    /// The `b` argument.
    pub b: &'a1 VertexValue,
    /// The `arena` argument.
    pub arena: &'a2 EvalArena,
    /// The `ops` argument.
    pub ops: CueNumericOps,
}

/// Structural equality (`==` semantics) for two [`VertexValue`]s.
/// Returns `None` if either value is incomplete/non-concrete (`==` requires concrete values).
#[must_use]
pub fn vertex_values_structurally_equal(
    VertexValuesStructurallyEqualArgs { a, b, arena, ops }: VertexValuesStructurallyEqualArgs<
        '_,
        '_,
        '_,
    >,
) -> Option<bool> {
    let a = unwrap_default_val(a, arena);
    let b = unwrap_default_val(b, arena);

    if a.is_bottom() || b.is_bottom() {
        return None;
    }

    match (a, b) {
        (VertexValue::Null, VertexValue::Null) => Some(true),
        (VertexValue::Bool(Some(x)), VertexValue::Bool(Some(y))) => Some(x == y),
        (
            VertexValue::Int {
                concrete: Some(ia), ..
            },
            VertexValue::Int {
                concrete: Some(ib), ..
            },
        ) => Some(ia == ib),
        (
            VertexValue::Float {
                concrete: Some(fa), ..
            },
            VertexValue::Float {
                concrete: Some(fb), ..
            },
        ) => Some(fa == fb),
        (
            VertexValue::Int {
                concrete: Some(ia), ..
            },
            VertexValue::Float {
                concrete: Some(fb), ..
            },
        ) => Some(ops.eq_num(&CueNumber::Int(ia.clone()), &CueNumber::Float(fb.clone()))),
        (
            VertexValue::Float {
                concrete: Some(fa), ..
            },
            VertexValue::Int {
                concrete: Some(ib), ..
            },
        ) => Some(ops.eq_num(&CueNumber::Float(fa.clone()), &CueNumber::Int(ib.clone()))),
        (
            VertexValue::String {
                concrete: Some(sa), ..
            },
            VertexValue::String {
                concrete: Some(sb), ..
            },
        ) => Some(sa == sb),
        (
            VertexValue::Bytes {
                concrete: Some(ba), ..
            },
            VertexValue::Bytes {
                concrete: Some(bb), ..
            },
        ) => Some(ba == bb),
        (VertexValue::List(la), VertexValue::List(lb)) => {
            let open_untyped = |l: &ListData| {
                !l.is_open || l.open_elem.is_none_or(|oe| arena.vertex(oe).value.is_top())
            };
            if !open_untyped(la) || !open_untyped(lb) {
                return None;
            }
            if la.elems.len() != lb.elems.len() {
                return Some(false);
            }
            for (&ea, &eb) in la.elems.iter().zip(lb.elems.iter()) {
                let eq = vertex_values_structurally_equal(VertexValuesStructurallyEqualArgs {
                    a: &arena.vertex(ea).value,
                    b: &arena.vertex(eb).value,
                    arena,
                    ops,
                })?;
                if !eq {
                    return Some(false);
                }
            }
            Some(true)
        }
        (VertexValue::Struct(sa), VertexValue::Struct(sb)) => {
            if let Some(sca) = &sa.embedded_scalar {
                return vertex_values_structurally_equal(VertexValuesStructurallyEqualArgs {
                    a: sca,
                    b,
                    arena,
                    ops,
                });
            }
            if let Some(scb) = &sb.embedded_scalar {
                return vertex_values_structurally_equal(VertexValuesStructurallyEqualArgs {
                    a,
                    b: scb,
                    arena,
                    ops,
                });
            }
            let fa: Vec<&FieldSlot> = sa
                .fields
                .iter()
                .filter(|f| f.label.is_regular() && f.constraint == FieldConstraint::None)
                .collect();
            let fb: Vec<&FieldSlot> = sb
                .fields
                .iter()
                .filter(|f| f.label.is_regular() && f.constraint == FieldConstraint::None)
                .collect();
            if fa.len() != fb.len() {
                return Some(false);
            }
            for slot_a in fa {
                let Some(slot_b) = sb.get_field(slot_a.label) else {
                    return Some(false);
                };
                if slot_b.constraint != FieldConstraint::None {
                    return Some(false);
                }
                let eq = vertex_values_structurally_equal(VertexValuesStructurallyEqualArgs {
                    a: &arena.vertex(slot_a.value).value,
                    b: &arena.vertex(slot_b.value).value,
                    arena,
                    ops,
                })?;
                if !eq {
                    return Some(false);
                }
            }
            Some(true)
        }
        _ if is_incomplete_value(a) || is_incomplete_value(b) => None,
        _ => Some(false),
    }
}

#[inline]
#[must_use]
/// Returns the unwrap default val.
pub fn unwrap_default_val<'a>(mut v: &'a VertexValue, arena: &'a EvalArena) -> &'a VertexValue {
    while let VertexValue::Disjunction(d) = v {
        match d.default_vertex {
            Some(dv) => v = &arena.vertex(dv).value,
            None => break,
        }
    }
    v
}

#[inline]
#[must_use]
/// Returns whether incomplete value holds.
pub fn is_incomplete_value(v: &VertexValue) -> bool {
    matches!(
        v,
        VertexValue::Top
            | VertexValue::Bool(None)
            | VertexValue::Int { concrete: None, .. }
            | VertexValue::Float { concrete: None, .. }
            | VertexValue::Number { .. }
            | VertexValue::String { concrete: None, .. }
            | VertexValue::Bytes { concrete: None, .. }
            | VertexValue::Bound(_)
            | VertexValue::Disjunction(_)
            | VertexValue::Validator(_)
            | VertexValue::Builtin(_)
    )
}

/// Checks whether `val` or any non-optional regular child/element contains a hard error bottom.
#[must_use]
pub fn has_hard_bottom_recursive(val: &VertexValue, arena: &EvalArena) -> bool {
    extract_first_hard_bottom(val, arena).is_some()
}

#[must_use]
/// Returns whether any hard or immediate bottom holds.
pub fn has_any_hard_or_immediate_bottom(val: &VertexValue, arena: &EvalArena) -> bool {
    matches!(val, VertexValue::Bottom(_)) || has_hard_bottom_recursive(val, arena)
}

#[must_use]
/// Returns the extract first hard bottom.
pub fn extract_first_hard_bottom(val: &VertexValue, arena: &EvalArena) -> Option<BottomPayload> {
    let mut visited: Option<FxHashSet<usize>> = None;
    extract_first_hard_bottom_inner(ExtractFirstHardBottomInnerArgs {
        val,
        arena,
        visited: &mut visited,
        depth: 0,
    })
}

#[derive(Clone)]
enum HardBottomSegment {
    Field(LabelId),
    Index(usize),
}

fn format_hard_bottom_path(segments: &[HardBottomSegment], interner: &FxInterner) -> String {
    let mut out = String::new();
    for seg in segments {
        match seg {
            HardBottomSegment::Field(lbl) => {
                let name = interner.resolve(*lbl);
                if !out.is_empty() {
                    out.push('.');
                }
                out.push_str(name);
            }
            HardBottomSegment::Index(idx) => {
                use std::fmt::Write as _;
                let _ = write!(out, "[{idx}]");
            }
        }
    }
    out
}

pub(crate) fn extract_deepest_hard_bottom(
    val: &VertexValue,
    arena: &EvalArena,
    interner: Option<&FxInterner>,
) -> Option<(usize, BottomPayload)> {
    let mut visited: Option<FxHashSet<usize>> = None;
    let mut path: SmallVec<[HardBottomSegment; 8]> = SmallVec::new();
    let mut best: Option<BestBottom> = None;
    extract_deepest_hard_bottom_inner(ExtractDeepestHardBottomInnerArgs {
        val,
        arena,
        visited: &mut visited,
        depth: 0,
        path: &mut path,
        best: &mut best,
    });
    best.map(|(depth, segs, mut bot)| {
        if depth > 0
            && !segs.is_empty()
            && let Some(interner) = interner
        {
            let prefix = format_hard_bottom_path(&segs, interner);
            let with_colon = format!("{prefix}: ");
            if !bot.message.starts_with(&with_colon) {
                bot.message = format!("{prefix}: {}", bot.message);
            }
        }
        (depth, bot)
    })
}

struct ExtractDeepestHardBottomInnerArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    val: &'a0 VertexValue,
    arena: &'a1 EvalArena,
    visited: &'a2 mut Option<FxHashSet<usize>>,
    depth: usize,
    path: &'a3 mut SmallVec<[HardBottomSegment; 8]>,
    best: &'a4 mut Option<BestBottom>,
}

fn extract_deepest_hard_bottom_inner(
    ExtractDeepestHardBottomInnerArgs {
        val,
        arena,
        visited,
        depth,
        path,
        best,
    }: ExtractDeepestHardBottomInnerArgs<'_, '_, '_, '_, '_>,
) {
    match val {
        VertexValue::Bottom(b) if b.is_hard_error() => {
            if best.as_ref().is_none_or(|(bd, _, _)| depth > *bd) {
                *best = Some((depth, path.clone(), b.clone()));
            }
        }
        VertexValue::Struct(st) => {
            if depth >= 1 {
                let set = visited.get_or_insert_with(FxHashSet::default);
                if !set.insert(Arc::as_ptr(st) as usize) {
                    return;
                }
            }
            if let Some(sc) = &st.embedded_scalar {
                extract_deepest_hard_bottom_inner(ExtractDeepestHardBottomInnerArgs {
                    val: sc,
                    arena,
                    visited,
                    depth: depth.saturating_add(1),
                    path,
                    best,
                });
            }
            for f in &st.fields {
                if f.constraint == FieldConstraint::Optional {
                    continue;
                }
                let fv = arena.vertex(f.value);
                if (fv.mat_flags & crate::graph::MAT_NO_HARD_BOTTOM) != 0 {
                    continue;
                }
                path.push(HardBottomSegment::Field(f.label));
                extract_deepest_hard_bottom_inner(ExtractDeepestHardBottomInnerArgs {
                    val: &fv.value,
                    arena,
                    visited,
                    depth: depth.saturating_add(1),
                    path,
                    best,
                });
                path.pop();
            }
        }
        VertexValue::List(list) => {
            if depth >= 1 {
                let set = visited.get_or_insert_with(FxHashSet::default);
                if !set.insert(Arc::as_ptr(list) as usize) {
                    return;
                }
            }
            for (idx, &eid) in list.elems.iter().enumerate() {
                let ev = arena.vertex(eid);
                if (ev.mat_flags & crate::graph::MAT_NO_HARD_BOTTOM) != 0 {
                    continue;
                }
                path.push(HardBottomSegment::Index(idx));
                extract_deepest_hard_bottom_inner(ExtractDeepestHardBottomInnerArgs {
                    val: &ev.value,
                    arena,
                    visited,
                    depth: depth.saturating_add(1),
                    path,
                    best,
                });
                path.pop();
            }
        }
        VertexValue::Disjunction(disj) => {
            if let Some(dv) = disj.default_vertex {
                let dvv = arena.vertex(dv);
                if (dvv.mat_flags & crate::graph::MAT_NO_HARD_BOTTOM) == 0 {
                    extract_deepest_hard_bottom_inner(ExtractDeepestHardBottomInnerArgs {
                        val: &dvv.value,
                        arena,
                        visited,
                        depth: depth.saturating_add(1),
                        path,
                        best,
                    });
                }
            }
        }
        _ => {}
    }
}

fn collect_struct_parent_groups(st: &StructData) -> SmallVec<[EnvId; 2]> {
    let mut groups: SmallVec<[EnvId; 2]> = SmallVec::new();
    for cs in &st.closed_sets {
        for &g in &cs.parent_groups {
            if !groups.contains(&g) {
                groups.push(g);
            }
        }
    }
    groups
}

struct ExtractFirstHardBottomInnerArgs<'a0, 'a1, 'a2> {
    val: &'a0 VertexValue,
    arena: &'a1 EvalArena,
    visited: &'a2 mut Option<FxHashSet<usize>>,
    depth: u8,
}

fn extract_first_hard_bottom_inner(
    ExtractFirstHardBottomInnerArgs {
        val,
        arena,
        visited,
        depth,
    }: ExtractFirstHardBottomInnerArgs<'_, '_, '_>,
) -> Option<BottomPayload> {
    match val {
        VertexValue::Bottom(b) if b.is_hard_error() => Some(b.clone()),
        VertexValue::Struct(st) => {
            if depth >= 6 {
                let set = visited.get_or_insert_with(FxHashSet::default);
                if !set.insert(Arc::as_ptr(st) as usize) {
                    return None;
                }
            }
            if let Some(sc) = &st.embedded_scalar
                && let Some(b) = extract_first_hard_bottom_inner(ExtractFirstHardBottomInnerArgs {
                    val: sc,
                    arena,
                    visited,
                    depth: depth.saturating_add(1),
                })
            {
                return Some(b);
            }
            for f in &st.fields {
                if f.constraint == FieldConstraint::Optional {
                    continue;
                }
                let fv = arena.vertex(f.value);
                if (fv.mat_flags & crate::graph::MAT_NO_HARD_BOTTOM) != 0 {
                    continue;
                }
                if let Some(b) = extract_first_hard_bottom_inner(ExtractFirstHardBottomInnerArgs {
                    val: &fv.value,
                    arena,
                    visited,
                    depth: depth.saturating_add(1),
                }) {
                    return Some(b);
                }
            }
            None
        }
        VertexValue::List(list) => {
            if depth >= 6 {
                let set = visited.get_or_insert_with(FxHashSet::default);
                if !set.insert(Arc::as_ptr(list) as usize) {
                    return None;
                }
            }
            for &eid in &list.elems {
                let ev = arena.vertex(eid);
                if (ev.mat_flags & crate::graph::MAT_NO_HARD_BOTTOM) != 0 {
                    continue;
                }
                if let Some(b) = extract_first_hard_bottom_inner(ExtractFirstHardBottomInnerArgs {
                    val: &ev.value,
                    arena,
                    visited,
                    depth: depth.saturating_add(1),
                }) {
                    return Some(b);
                }
            }
            None
        }
        VertexValue::Disjunction(disj) => {
            if let Some(dv) = disj.default_vertex {
                let dvv = arena.vertex(dv);
                if (dvv.mat_flags & crate::graph::MAT_NO_HARD_BOTTOM) != 0 {
                    None
                } else {
                    extract_first_hard_bottom_inner(ExtractFirstHardBottomInnerArgs {
                        val: &dvv.value,
                        arena,
                        visited,
                        depth: depth.saturating_add(1),
                    })
                }
            } else {
                None
            }
        }
        _ => None,
    }
}

#[must_use]
/// Returns the kind label.
pub fn kind_label(v: &VertexValue) -> &'static str {
    match v {
        VertexValue::Top => "_",
        VertexValue::Bottom(_) => "_|_",
        VertexValue::Null => "null",
        VertexValue::Bool(_) => "bool",
        VertexValue::Int { .. } => "int",
        VertexValue::Float { .. } => "float",
        VertexValue::Number { .. } => "number",
        VertexValue::String { .. } => "string",
        VertexValue::Bytes { .. } => "bytes",
        VertexValue::Struct(_) => "struct",
        VertexValue::List(_) => "list",
        VertexValue::Bound(_) => "bound",
        VertexValue::Disjunction(_) => "disjunction",
        VertexValue::Validator(_) => "validator",
        VertexValue::Builtin(_) => "builtin",
    }
}

pub(crate) fn quick_branches_disjoint(a: &VertexValue, b: &VertexValue, arena: &EvalArena) -> bool {
    quick_branches_disjoint_depth(QuickBranchesDisjointDepthArgs {
        a,
        b,
        arena,
        depth: 0,
    })
}

#[inline]
fn is_permanent_hard_bottom(val: &VertexValue) -> bool {
    matches!(
        val,
        VertexValue::Bottom(b) if b.is_hard_error() && b.kind != BottomKind::Cycle
    )
}

#[inline]
fn closed_struct_rejects_field(
    sa: &crate::graph::StructData,
    sb: &crate::graph::StructData,
    label: rscue_core::LabelId,
) -> bool {
    if !sb.is_closed
        || sb.has_ellipsis
        || !sb.patterns.is_empty()
        || !sb.dynamic_fields.is_empty()
        || sb.closed_sets.is_empty()
        || sb.get_field(label).is_some()
    {
        return false;
    }
    sb.closed_sets.iter().all(|cs| {
        !cs.is_open
            && cs.patterns.is_empty()
            && !cs.allowed_fields.contains(&label)
            && (!cs.from_enclosing_def
                || !sa.closed_sets.iter().any(|sa_cs| {
                    (cs.def_env.is_some() && sa_cs.conjunct_env == cs.def_env)
                        || (cs.conjunct_env.is_some() && sa_cs.conjunct_env == cs.conjunct_env)
                        || cs.closed_group.is_some_and(|cg| {
                            sa_cs.closed_group == Some(cg) || sa_cs.parent_groups.contains(&cg)
                        })
                }))
    })
}

struct QuickBranchesDisjointDepthArgs<'a0, 'a1, 'a2> {
    a: &'a0 VertexValue,
    b: &'a1 VertexValue,
    arena: &'a2 EvalArena,
    depth: u8,
}

fn quick_branches_disjoint_depth(
    QuickBranchesDisjointDepthArgs { a, b, arena, depth }: QuickBranchesDisjointDepthArgs<
        '_,
        '_,
        '_,
    >,
) -> bool {
    match (a, b) {
        (VertexValue::Null, VertexValue::Null) => false,
        (VertexValue::Null, other) | (other, VertexValue::Null) => {
            matches!(
                other,
                VertexValue::Bool(_)
                    | VertexValue::Int { .. }
                    | VertexValue::Float { .. }
                    | VertexValue::Number { .. }
                    | VertexValue::String { .. }
                    | VertexValue::Bytes { .. }
                    | VertexValue::List(_)
            ) || matches!(other, VertexValue::Struct(s) if s.embedded_scalar.is_none())
        }

        (VertexValue::Bool(x), VertexValue::Bool(y)) => {
            matches!((x, y), (Some(a), Some(b)) if a != b)
        }
        (VertexValue::Bool(_), other) | (other, VertexValue::Bool(_)) => {
            matches!(
                other,
                VertexValue::Int { .. }
                    | VertexValue::Float { .. }
                    | VertexValue::Number { .. }
                    | VertexValue::String { .. }
                    | VertexValue::Bytes { .. }
                    | VertexValue::List(_)
            ) || matches!(other, VertexValue::Struct(s) if s.embedded_scalar.is_none())
        }

        (VertexValue::Int { concrete: ca, .. }, VertexValue::Int { concrete: cb, .. }) => {
            matches!((ca, cb), (Some(x), Some(y)) if x != y)
        }
        (VertexValue::Float { concrete: ca, .. }, VertexValue::Float { concrete: cb, .. }) => {
            matches!((ca, cb), (Some(x), Some(y)) if x != y)
        }
        (VertexValue::Int { .. }, VertexValue::Float { .. })
        | (VertexValue::Float { .. }, VertexValue::Int { .. }) => true,
        (
            VertexValue::Int { .. } | VertexValue::Float { .. } | VertexValue::Number { .. },
            other,
        )
        | (
            other,
            VertexValue::Int { .. } | VertexValue::Float { .. } | VertexValue::Number { .. },
        ) => {
            matches!(
                other,
                VertexValue::String { .. } | VertexValue::Bytes { .. } | VertexValue::List(_)
            ) || matches!(other, VertexValue::Struct(s) if s.embedded_scalar.is_none())
        }

        (VertexValue::String { concrete: ca, .. }, VertexValue::String { concrete: cb, .. }) => {
            matches!((ca, cb), (Some(x), Some(y)) if x != y)
        }
        (VertexValue::String { .. }, other) | (other, VertexValue::String { .. }) => {
            matches!(other, VertexValue::Bytes { .. } | VertexValue::List(_))
                || matches!(other, VertexValue::Struct(s) if s.embedded_scalar.is_none())
        }

        (VertexValue::Bytes { concrete: ca, .. }, VertexValue::Bytes { concrete: cb, .. }) => {
            matches!((ca, cb), (Some(x), Some(y)) if x != y)
        }
        (VertexValue::Bytes { .. }, other) | (other, VertexValue::Bytes { .. }) => {
            matches!(other, VertexValue::List(_))
                || matches!(other, VertexValue::Struct(s) if s.embedded_scalar.is_none())
        }

        (VertexValue::List(la), VertexValue::List(lb)) => match (la.is_open, lb.is_open) {
            (false, false) => la.elems.len() != lb.elems.len(),
            (false, true) => la.elems.len() < lb.elems.len(),
            (true, false) => lb.elems.len() < la.elems.len(),
            (true, true) => false,
        },
        (VertexValue::List(_), VertexValue::Struct(s))
        | (VertexValue::Struct(s), VertexValue::List(_)) => s.embedded_scalar.is_none(),

        (VertexValue::Struct(sa), VertexValue::Struct(sb))
            if depth < 1
                && sa.embedded_scalar.is_none()
                && sb.embedded_scalar.is_none()
                && sa.validators.is_empty()
                && sb.validators.is_empty() =>
        {
            for fa in &sa.fields {
                if !fa.label.is_regular()
                    || fa.constraint == rscue_parser::FieldConstraint::Optional
                {
                    continue;
                }
                if let Some(fb) = sb.get_field(fa.label) {
                    let vb = arena.vertex(fb.value);
                    if vb.state == crate::graph::EvalState::Evaluated
                        && is_permanent_hard_bottom(&vb.value)
                    {
                        return true;
                    }
                    if fb.constraint == rscue_parser::FieldConstraint::Optional {
                        continue;
                    }
                    let va = arena.vertex(fa.value);
                    if va.state == crate::graph::EvalState::Evaluated
                        && vb.state == crate::graph::EvalState::Evaluated
                        && quick_branches_disjoint_depth(QuickBranchesDisjointDepthArgs {
                            a: &va.value,
                            b: &vb.value,
                            arena,
                            depth: depth + 1,
                        })
                    {
                        return true;
                    }
                } else if closed_struct_rejects_field(sa, sb, fa.label) {
                    return true;
                }
            }
            for fb in &sb.fields {
                if !fb.label.is_regular()
                    || fb.constraint == rscue_parser::FieldConstraint::Optional
                {
                    continue;
                }
                if let Some(fa) = sa.get_field(fb.label) {
                    let va = arena.vertex(fa.value);
                    if va.state == crate::graph::EvalState::Evaluated
                        && is_permanent_hard_bottom(&va.value)
                    {
                        return true;
                    }
                } else if closed_struct_rejects_field(sb, sa, fb.label) {
                    return true;
                }
            }
            false
        }
        _ => false,
    }
}
