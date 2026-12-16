//! Zero-copy `rscue_core::ValueView` implementations over evaluated graph nodes.
//!
//! Provides:
//! - [`ArenaView`]: zero-`Arc`, zero-scalar-allocation borrowed view over `(&EvalArena, &FxInterner, VertexId)`
//!   used when invoking `rscue-stdlib` builtins/validators during evaluation.
//! - [`EvalNode`]: memoized DAG node preserving shared subgraphs without duplication.
//! - [`EvaluatedValue`] / [`EvalValueView`]: owned evaluation output implementing [`ValueView`].

use std::cmp::Ordering;
use std::fmt;
use std::sync::Arc;

use rscue_core::{
    Attr, BottomData, BottomInfo, BottomKind, BoundOp, CueFloat, CueInt, CueNumericOps, Diagnostic,
    FieldInfo, FxInterner, Interner, NumericOps, Span, ValidatorConstraint, ValidatorError,
    ValueKind, ValueView,
};
use rscue_parser::FieldConstraint;
use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};
use smallvec::SmallVec;

use crate::error::BottomPayload;
use crate::graph::{
    BoundConstraint, BoundRhs, DisjunctionData, EvalArena, EvalState, VertexId, VertexValue,
};

// ============================================================================
// Composite Bound + Base-Type Validator (for `ValueView` inspection)
// ============================================================================

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
/// The base kind constraint type.
pub enum BaseKindConstraint {
    /// The any variant.
    Any,
    /// The int variant.
    Int,
    /// The float variant.
    Float,
    /// The number variant.
    Number,
    /// The string variant.
    String,
    /// The bytes variant.
    Bytes,
}

#[derive(Debug)]
struct CompositeConstraint {
    base: BaseKindConstraint,
    bounds: Vec<(BoundOp, MaterializedBoundRhs)>,
    validators: SmallVec<[Arc<dyn ValidatorConstraint>; 2]>,
    desc: String,
}

#[derive(Clone, Debug)]
enum MaterializedBoundRhs {
    Null,
    Bool(bool),
    Int(CueInt),
    Float(CueFloat),
    String(String),
    Bytes(Vec<u8>),
    Node(Arc<EvalNode>),
}

struct CompositeConstraintFromPartsArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    base: BaseKindConstraint,
    bounds: &'a0 [BoundConstraint],
    validators: &'a1 [Arc<dyn ValidatorConstraint>],
    arena: &'a2 EvalArena,
    interner: &'a3 FxInterner,
    memo: &'a4 mut FxHashMap<VertexId, Arc<EvalNode>>,
}

impl CompositeConstraint {
    fn from_parts(
        CompositeConstraintFromPartsArgs {
            base,
            bounds,
            validators,
            arena,
            interner,
            memo,
        }: CompositeConstraintFromPartsArgs<'_, '_, '_, '_, '_>,
    ) -> Self {
        let mut bound_pairs = Vec::with_capacity(bounds.len());
        let mut parts: Vec<String> = Vec::new();
        match base {
            BaseKindConstraint::Int => parts.push("int".to_string()),
            BaseKindConstraint::Float => parts.push("float".to_string()),
            BaseKindConstraint::Number => parts.push("number".to_string()),
            BaseKindConstraint::String => parts.push("string".to_string()),
            BaseKindConstraint::Bytes => parts.push("bytes".to_string()),
            BaseKindConstraint::Any => {}
        }
        for b in bounds {
            let mrhs = match &b.rhs {
                BoundRhs::Null => {
                    parts.push(format!("{}null", b.op));
                    MaterializedBoundRhs::Null
                }
                BoundRhs::Bool(v) => {
                    parts.push(format!("{}{v}", b.op));
                    MaterializedBoundRhs::Bool(*v)
                }
                BoundRhs::Int(i) => {
                    parts.push(format!("{}{i}", b.op));
                    MaterializedBoundRhs::Int(i.clone())
                }
                BoundRhs::Float(f) => {
                    parts.push(format!("{}{}", b.op, format_float_cue(f)));
                    MaterializedBoundRhs::Float(f.clone())
                }
                BoundRhs::String(s) => {
                    parts.push(format!("{}{s:?}", b.op));
                    MaterializedBoundRhs::String(s.clone())
                }
                BoundRhs::Bytes(bs) => {
                    parts.push(format!("{}{bs:?}", b.op));
                    MaterializedBoundRhs::Bytes(bs.clone())
                }
                BoundRhs::Vertex(vid) => {
                    let node = freeze_vertex(FreezeVertexArgs {
                        id: *vid,
                        arena,
                        interner,
                        memo,
                    });
                    parts.push(format!("{}{:?}", b.op, node.kind()));
                    MaterializedBoundRhs::Node(node)
                }
            };
            bound_pairs.push((b.op, mrhs));
        }
        for v in validators {
            parts.push(v.describe());
        }
        Self {
            base,
            bounds: bound_pairs,
            validators: validators.iter().cloned().collect(),
            desc: parts.join(" & "),
        }
    }
}

impl ValidatorConstraint for CompositeConstraint {
    fn name(&self) -> &str {
        if self.validators.len() == 1
            && self.bounds.is_empty()
            && self.base == BaseKindConstraint::Any
        {
            self.validators[0].name()
        } else {
            "constraint"
        }
    }

    fn expected_kind(&self) -> ValueKind {
        match self.base {
            BaseKindConstraint::Int => ValueKind::Int,
            BaseKindConstraint::Float => ValueKind::Float,
            BaseKindConstraint::Number => ValueKind::Number,
            BaseKindConstraint::String => ValueKind::String,
            BaseKindConstraint::Bytes => ValueKind::Bytes,
            BaseKindConstraint::Any => self
                .validators
                .first()
                .map_or(ValueKind::Top, |v| v.expected_kind()),
        }
    }

    fn validate(&self, value: &dyn ValueView) -> Result<(), ValidatorError> {
        let k = value.kind();
        match self.base {
            BaseKindConstraint::Int if k != ValueKind::Int => {
                return Err(ValidatorError::conflict(format!(
                    "mismatched types {k:?} and int"
                )));
            }
            BaseKindConstraint::Float if k != ValueKind::Float => {
                return Err(ValidatorError::conflict(format!(
                    "mismatched types {k:?} and float"
                )));
            }
            BaseKindConstraint::Number
                if !matches!(k, ValueKind::Int | ValueKind::Float | ValueKind::Number) =>
            {
                return Err(ValidatorError::conflict(format!(
                    "mismatched types {k:?} and number"
                )));
            }
            BaseKindConstraint::String if k != ValueKind::String => {
                return Err(ValidatorError::conflict(format!(
                    "mismatched types {k:?} and string"
                )));
            }
            BaseKindConstraint::Bytes if k != ValueKind::Bytes => {
                return Err(ValidatorError::conflict(format!(
                    "mismatched types {k:?} and bytes"
                )));
            }
            _ => {}
        }
        if !value.is_concrete() {
            return Err(ValidatorError::incomplete(
                "incomplete value for constraint",
            ));
        }
        let ops = CueNumericOps::default();
        for (op, rhs) in &self.bounds {
            check_materialized_bound(CheckMaterializedBoundArgs {
                op: *op,
                rhs,
                val: value,
                ops,
            })?;
        }
        for v in &self.validators {
            v.validate(value)?;
        }
        Ok(())
    }

    fn describe(&self) -> String {
        self.desc.clone()
    }
}

struct CheckMaterializedBoundArgs<'a0, 'a1> {
    op: BoundOp,
    rhs: &'a0 MaterializedBoundRhs,
    val: &'a1 dyn ValueView,
    ops: CueNumericOps,
}

fn check_materialized_bound(
    CheckMaterializedBoundArgs { op, rhs, val, ops }: CheckMaterializedBoundArgs<'_, '_>,
) -> Result<(), ValidatorError> {
    match op {
        BoundOp::Ne => {
            let equal = match (rhs, val.kind()) {
                (MaterializedBoundRhs::Null, ValueKind::Null) => true,
                (MaterializedBoundRhs::Null, _) => return Ok(()),
                (MaterializedBoundRhs::Bool(b), ValueKind::Bool) => val.as_bool() == Some(*b),
                (MaterializedBoundRhs::Int(i), ValueKind::Int | ValueKind::Float) => {
                    let Some(vn) = val.as_number() else {
                        return Err(ValidatorError::incomplete("non-concrete number"));
                    };
                    ops.eq_num(&vn, &rscue_core::CueNumber::Int(i.clone()))
                }
                (MaterializedBoundRhs::Float(f), ValueKind::Int | ValueKind::Float) => {
                    let Some(vn) = val.as_number() else {
                        return Err(ValidatorError::incomplete("non-concrete number"));
                    };
                    ops.eq_num(&vn, &rscue_core::CueNumber::Float(f.clone()))
                }
                (MaterializedBoundRhs::String(s), ValueKind::String) => {
                    val.as_str() == Some(s.as_str())
                }
                (MaterializedBoundRhs::Bytes(b), ValueKind::Bytes) => {
                    val.as_bytes() == Some(b.as_slice())
                }
                (MaterializedBoundRhs::Node(expected), _) => {
                    views_structurally_equal(expected.as_ref(), val, ops)
                }
                _ => {
                    return Err(ValidatorError::conflict("mismatched types for != bound"));
                }
            };
            if equal {
                Err(ValidatorError::conflict("value violates != bound"))
            } else {
                Ok(())
            }
        }
        BoundOp::Lt | BoundOp::Le | BoundOp::Gt | BoundOp::Ge => {
            let ord = match rhs {
                MaterializedBoundRhs::Int(i) => {
                    let Some(vn) = val.as_number() else {
                        return Err(ValidatorError::conflict(
                            "expected number for numeric bound",
                        ));
                    };
                    ops.cmp_num(&vn, &rscue_core::CueNumber::Int(i.clone()))
                }
                MaterializedBoundRhs::Float(f) => {
                    let Some(vn) = val.as_number() else {
                        return Err(ValidatorError::conflict(
                            "expected number for numeric bound",
                        ));
                    };
                    ops.cmp_num(&vn, &rscue_core::CueNumber::Float(f.clone()))
                }
                MaterializedBoundRhs::String(s) => {
                    let Some(vs) = val.as_str() else {
                        return Err(ValidatorError::conflict("expected string for string bound"));
                    };
                    vs.cmp(s.as_str())
                }
                MaterializedBoundRhs::Bytes(b) => {
                    let Some(vb) = val.as_bytes() else {
                        return Err(ValidatorError::conflict("expected bytes for bytes bound"));
                    };
                    vb.cmp(b.as_slice())
                }
                _ => return Err(ValidatorError::conflict("invalid ordered bound")),
            };
            let ok = match op {
                BoundOp::Lt => ord == Ordering::Less,
                BoundOp::Le => ord != Ordering::Greater,
                BoundOp::Gt => ord == Ordering::Greater,
                BoundOp::Ge => ord != Ordering::Less,
                _ => unreachable!(),
            };
            if ok {
                Ok(())
            } else {
                Err(ValidatorError::conflict(format!("value out of bound {op}")))
            }
        }
        BoundOp::Match | BoundOp::NotMatch => {
            let MaterializedBoundRhs::String(pat) = rhs else {
                return Err(ValidatorError::conflict("regex bound requires string"));
            };
            let Some(vs) = val.as_str() else {
                return Err(ValidatorError::conflict(
                    "regex bound requires string target",
                ));
            };
            let m = crate::graph::cached_regex_match(pat, vs)
                .map_err(|e| ValidatorError::new(BottomKind::EvalError, e))?;
            let ok = if op == BoundOp::Match { m } else { !m };
            if ok {
                Ok(())
            } else {
                Err(ValidatorError::conflict(format!(
                    "value {vs:?} does not match {op} {pat:?}"
                )))
            }
        }
    }
}

fn views_structurally_equal(a: &dyn ValueView, b: &dyn ValueView, ops: CueNumericOps) -> bool {
    if a.kind() != b.kind() {
        if let (Some(na), Some(nb)) = (a.as_number(), b.as_number()) {
            return ops.eq_num(&na, &nb);
        }
        return false;
    }
    match a.kind() {
        ValueKind::Null => true,
        ValueKind::Bool => a.as_bool() == b.as_bool(),
        ValueKind::Int | ValueKind::Float => a
            .as_number()
            .zip(b.as_number())
            .is_some_and(|(na, nb)| ops.eq_num(&na, &nb)),
        ValueKind::String => a.as_str() == b.as_str(),
        ValueKind::Bytes => a.as_bytes() == b.as_bytes(),
        ValueKind::List => {
            if a.list_len() != b.list_len() || a.list_is_open() != b.list_is_open() {
                return false;
            }
            (0..a.list_len()).all(|i| {
                a.list_elem(i)
                    .zip(b.list_elem(i))
                    .is_some_and(|(ea, eb)| views_structurally_equal(ea, eb, ops))
            })
        }
        ValueKind::Struct => {
            let fa: Vec<_> = (0..a.struct_len())
                .filter_map(|i| a.struct_field(i))
                .filter(|(info, _)| info.is_exported_data() && !info.is_optional)
                .collect();
            let fb_count = (0..b.struct_len())
                .filter_map(|i| b.struct_field(i))
                .filter(|(info, _)| info.is_exported_data() && !info.is_optional)
                .count();
            if fa.len() != fb_count {
                return false;
            }
            fa.iter().all(|(info, va)| {
                b.lookup_field(&info.label)
                    .is_some_and(|vb| views_structurally_equal(*va, vb, ops))
            })
        }
        _ => false,
    }
}

fn format_float_cue(f: &CueFloat) -> String {
    let mut s = f.to_plain_string();
    if !s.contains(['.', 'e', 'E']) {
        s.push_str(".0");
    }
    s
}

// ============================================================================
// Frozen Memoized DAG Node (`EvalNode` / `EvaluatedValue` / `EvalValueView`)
// ============================================================================

/// Evaluated, DAG-shared CUE node implementing [`ValueView`] directly with zero cloning on inspection.
#[derive(Clone, Debug)]
pub enum EvalNode {
    /// The top variant.
    Top,
    /// The bottom variant.
    Bottom(BottomData),
    /// The null variant.
    Null,
    /// The bool variant.
    Bool(Option<bool>),
    /// The int variant.
    Int(Option<CueInt>),
    /// The float variant.
    Float(Option<CueFloat>),
    /// The number variant.
    Number,
    /// The string variant.
    String(Option<String>),
    /// The bytes variant.
    Bytes(Option<Vec<u8>>),
    /// The struct variant.
    Struct {
        /// The fields.
        fields: Vec<(FieldInfo, Arc<Self>)>,
        /// The field index.
        field_index: Option<FxHashMap<String, usize>>,
        /// The patterns.
        patterns: Vec<(Arc<Self>, Arc<Self>)>,
        /// The attrs.
        attrs: Vec<Attr>,
        /// The is closed.
        is_closed: bool,
        /// The has pending fields.
        has_pending_fields: bool,
    },
    /// The list variant.
    List {
        /// The elems.
        elems: Vec<Arc<Self>>,
        /// Where each element comes from in the source.
        elem_spans: Vec<Span>,
        /// The reference expression each element comes from.
        elem_references: Vec<Span>,
        /// The is open.
        is_open: bool,
        /// The open elem.
        open_elem: Option<Arc<Self>>,
    },
    /// The bound variant.
    Bound {
        /// The bounds.
        bounds: Vec<(BoundOp, Arc<Self>)>,
    },
    /// The disjunction variant.
    Disjunction {
        /// The variants.
        variants: Vec<(bool, Arc<Self>)>,
        /// The default node.
        default_node: Option<Arc<Self>>,
    },
    /// The validator variant.
    Validator {
        /// The constraint.
        constraint: Arc<dyn ValidatorConstraint>,
        /// The bounds.
        bounds: Vec<(BoundOp, Arc<Self>)>,
    },
}

struct EvalNodeBoundRhsToNodeArgs<'a0, 'a1, 'a2, 'a3> {
    rhs: &'a0 BoundRhs,
    arena: &'a1 EvalArena,
    interner: &'a2 FxInterner,
    memo: &'a3 mut FxHashMap<VertexId, Arc<EvalNode>>,
}

impl EvalNode {
    fn bound_rhs_to_node(
        EvalNodeBoundRhsToNodeArgs {
            rhs,
            arena,
            interner,
            memo,
        }: EvalNodeBoundRhsToNodeArgs<'_, '_, '_, '_>,
    ) -> Arc<Self> {
        match rhs {
            BoundRhs::Null => Arc::new(Self::Null),
            BoundRhs::Bool(b) => Arc::new(Self::Bool(Some(*b))),
            BoundRhs::Int(i) => Arc::new(Self::Int(Some(i.clone()))),
            BoundRhs::Float(f) => Arc::new(Self::Float(Some(f.clone()))),
            BoundRhs::String(s) => Arc::new(Self::String(Some(s.clone()))),
            BoundRhs::Bytes(b) => Arc::new(Self::Bytes(Some(b.clone()))),
            BoundRhs::Vertex(vid) => freeze_vertex(FreezeVertexArgs {
                id: *vid,
                arena,
                interner,
                memo,
            }),
        }
    }
}

impl ValueView for EvalNode {
    #[inline]
    fn kind(&self) -> ValueKind {
        match self {
            Self::Top => ValueKind::Top,
            Self::Bottom(_) => ValueKind::Bottom,
            Self::Null => ValueKind::Null,
            Self::Bool(_) => ValueKind::Bool,
            Self::Int(_) => ValueKind::Int,
            Self::Float(_) => ValueKind::Float,
            Self::Number => ValueKind::Number,
            Self::String(_) => ValueKind::String,
            Self::Bytes(_) => ValueKind::Bytes,
            Self::Struct { .. } => ValueKind::Struct,
            Self::List { .. } => ValueKind::List,
            Self::Bound { .. } => ValueKind::Bound,
            Self::Disjunction { .. } => ValueKind::Disjunction,
            Self::Validator { .. } => ValueKind::Validator,
        }
    }

    fn is_concrete(&self) -> bool {
        #[expect(
            clippy::match_same_arms,
            reason = "kept for readability or API shape; see the lint's documentation"
        )]
        fn is_concrete_memo(node: &EvalNode, memo: &mut FxHashMap<usize, bool>) -> bool {
            match node {
                EvalNode::Null => true,
                EvalNode::Bool(Some(_))
                | EvalNode::Int(Some(_))
                | EvalNode::Float(Some(_))
                | EvalNode::String(Some(_))
                | EvalNode::Bytes(Some(_)) => true,
                EvalNode::Struct {
                    has_pending_fields: true,
                    ..
                } => false,
                EvalNode::Struct { fields, .. } => {
                    let key = std::ptr::from_ref::<EvalNode>(node) as usize;
                    if let Some(&cached) = memo.get(&key) {
                        return cached;
                    }
                    memo.insert(key, false);
                    let ok = fields
                        .iter()
                        .filter(|(info, _)| info.is_exported_data())
                        .all(|(info, val)| !info.is_required && is_concrete_memo(val, memo));
                    memo.insert(key, ok);
                    ok
                }
                EvalNode::List { elems, is_open, .. } => {
                    if *is_open {
                        return false;
                    }
                    let key = std::ptr::from_ref::<EvalNode>(node) as usize;
                    if let Some(&cached) = memo.get(&key) {
                        return cached;
                    }
                    memo.insert(key, false);
                    let ok = elems.iter().all(|e| is_concrete_memo(e, memo));
                    memo.insert(key, ok);
                    ok
                }
                EvalNode::Top
                | EvalNode::Bottom(_)
                | EvalNode::Bool(None)
                | EvalNode::Int(None)
                | EvalNode::Float(None)
                | EvalNode::Number
                | EvalNode::String(None)
                | EvalNode::Bytes(None)
                | EvalNode::Bound { .. }
                | EvalNode::Disjunction { .. }
                | EvalNode::Validator { .. } => false,
            }
        }
        match self {
            Self::Null
            | Self::Bool(Some(_))
            | Self::Int(Some(_))
            | Self::Float(Some(_))
            | Self::String(Some(_))
            | Self::Bytes(Some(_)) => true,
            Self::Struct { .. } | Self::List { .. } => {
                let mut memo = FxHashMap::default();
                is_concrete_memo(self, &mut memo)
            }
            Self::Top
            | Self::Bottom(_)
            | Self::Bool(None)
            | Self::Int(None)
            | Self::Float(None)
            | Self::Number
            | Self::String(None)
            | Self::Bytes(None)
            | Self::Bound { .. }
            | Self::Disjunction { .. }
            | Self::Validator { .. } => false,
        }
    }

    #[inline]
    fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => *b,
            _ => None,
        }
    }

    #[inline]
    fn as_int(&self) -> Option<&CueInt> {
        match self {
            Self::Int(Some(i)) => Some(i),
            _ => None,
        }
    }

    #[inline]
    fn as_float(&self) -> Option<&CueFloat> {
        match self {
            Self::Float(Some(f)) => Some(f),
            _ => None,
        }
    }

    #[inline]
    fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(Some(s)) => Some(s.as_str()),
            _ => None,
        }
    }

    #[inline]
    fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Bytes(Some(b)) => Some(b.as_slice()),
            _ => None,
        }
    }

    #[inline]
    fn bottom_info(&self) -> Option<BottomInfo<'_>> {
        match self {
            Self::Bottom(b) => Some(b.as_info()),
            _ => None,
        }
    }

    #[inline]
    fn struct_len(&self) -> usize {
        match self {
            Self::Struct { fields, .. } => fields.len(),
            _ => 0,
        }
    }

    #[inline]
    fn struct_field(&self, index: usize) -> Option<(FieldInfo, &dyn ValueView)> {
        match self {
            Self::Struct { fields, .. } => fields
                .get(index)
                .map(|(info, val)| (info.clone(), val.as_ref() as &dyn ValueView)),
            _ => None,
        }
    }

    #[inline]
    fn lookup_field(&self, name: &str) -> Option<&dyn ValueView> {
        match self {
            Self::Struct {
                fields,
                field_index,
                ..
            } => {
                if let Some(map) = field_index {
                    map.get(name)
                        .and_then(|&idx| fields.get(idx))
                        .map(|(_, val)| val.as_ref() as &dyn ValueView)
                } else {
                    fields
                        .iter()
                        .find(|(info, _)| info.label == name)
                        .map(|(_, val)| val.as_ref() as &dyn ValueView)
                }
            }
            _ => None,
        }
    }

    #[inline]
    fn struct_attrs(&self) -> &[Attr] {
        match self {
            Self::Struct { attrs, .. } => attrs,
            _ => &[],
        }
    }

    #[inline]
    fn struct_has_pending_fields(&self) -> bool {
        matches!(
            self,
            Self::Struct {
                has_pending_fields: true,
                ..
            }
        )
    }

    fn struct_is_closed(&self) -> bool {
        match self {
            Self::Struct { is_closed, .. } => *is_closed,
            _ => false,
        }
    }

    #[inline]
    fn pattern_constraint_len(&self) -> usize {
        match self {
            Self::Struct { patterns, .. } => patterns.len(),
            _ => 0,
        }
    }

    #[inline]
    fn pattern_constraint(&self, index: usize) -> Option<(&dyn ValueView, &dyn ValueView)> {
        match self {
            Self::Struct { patterns, .. } => patterns
                .get(index)
                .map(|(p, v)| (p.as_ref() as &dyn ValueView, v.as_ref() as &dyn ValueView)),
            _ => None,
        }
    }

    #[inline]
    fn list_len(&self) -> usize {
        match self {
            Self::List { elems, .. } => elems.len(),
            _ => 0,
        }
    }

    #[inline]
    fn list_elem_span(&self, index: usize) -> Span {
        match self {
            Self::List { elem_spans, .. } => {
                elem_spans.get(index).copied().unwrap_or_else(Span::dummy)
            }
            _ => Span::dummy(),
        }
    }
    fn list_elem_reference(&self, index: usize) -> Span {
        match self {
            Self::List {
                elem_references, ..
            } => elem_references
                .get(index)
                .copied()
                .unwrap_or_else(Span::dummy),
            _ => Span::dummy(),
        }
    }
    fn list_elem(&self, index: usize) -> Option<&dyn ValueView> {
        match self {
            Self::List { elems, .. } => elems.get(index).map(|v| v.as_ref() as &dyn ValueView),
            _ => None,
        }
    }

    #[inline]
    fn list_is_open(&self) -> bool {
        match self {
            Self::List { is_open, .. } => *is_open,
            _ => false,
        }
    }

    #[inline]
    fn list_open_elem(&self) -> Option<&dyn ValueView> {
        match self {
            Self::List { open_elem, .. } => {
                open_elem.as_ref().map(|v| v.as_ref() as &dyn ValueView)
            }
            _ => None,
        }
    }

    #[inline]
    fn bound_len(&self) -> usize {
        match self {
            Self::Bound { bounds } | Self::Validator { bounds, .. } => bounds.len(),
            _ => 0,
        }
    }

    #[inline]
    fn bound_at(&self, index: usize) -> Option<(BoundOp, &dyn ValueView)> {
        match self {
            Self::Bound { bounds } | Self::Validator { bounds, .. } => bounds
                .get(index)
                .map(|(op, val)| (*op, val.as_ref() as &dyn ValueView)),
            _ => None,
        }
    }

    #[inline]
    fn disjunction_len(&self) -> usize {
        match self {
            Self::Disjunction { variants, .. } => variants.len(),
            _ => 0,
        }
    }

    #[inline]
    fn disjunction_variant(&self, index: usize) -> Option<(bool, &dyn ValueView)> {
        match self {
            Self::Disjunction { variants, .. } => variants
                .get(index)
                .map(|(def, v)| (*def, v.as_ref() as &dyn ValueView)),
            _ => None,
        }
    }

    #[inline]
    fn default_view(&self) -> Option<&dyn ValueView> {
        match self {
            Self::Disjunction { default_node, .. } => {
                default_node.as_ref().map(|v| v.as_ref() as &dyn ValueView)
            }
            _ => None,
        }
    }

    #[inline]
    fn validator(&self) -> Option<&dyn ValidatorConstraint> {
        match self {
            Self::Validator { constraint, .. } => Some(constraint.as_ref()),
            _ => None,
        }
    }
}

/// Borrowed [`ValueView`] handle wrapping an [`EvalNode`].
#[derive(Copy, Clone, Debug)]
pub struct EvalValueView<'a> {
    node: &'a EvalNode,
}

impl<'a> EvalValueView<'a> {
    #[inline]
    #[must_use]
    /// Returns the fn.
    pub const fn new(node: &'a EvalNode) -> Self {
        Self { node }
    }

    #[inline]
    #[must_use]
    /// Returns the fn.
    pub const fn inner(self) -> &'a EvalNode {
        self.node
    }
}

impl ValueView for EvalValueView<'_> {
    #[inline]
    fn kind(&self) -> ValueKind {
        self.node.kind()
    }
    #[inline]
    fn is_concrete(&self) -> bool {
        self.node.is_concrete()
    }
    #[inline]
    fn as_bool(&self) -> Option<bool> {
        self.node.as_bool()
    }
    #[inline]
    fn as_int(&self) -> Option<&CueInt> {
        self.node.as_int()
    }
    #[inline]
    fn as_float(&self) -> Option<&CueFloat> {
        self.node.as_float()
    }
    #[inline]
    fn as_str(&self) -> Option<&str> {
        self.node.as_str()
    }
    #[inline]
    fn as_bytes(&self) -> Option<&[u8]> {
        self.node.as_bytes()
    }
    #[inline]
    fn bottom_info(&self) -> Option<BottomInfo<'_>> {
        self.node.bottom_info()
    }
    #[inline]
    fn struct_len(&self) -> usize {
        self.node.struct_len()
    }
    #[inline]
    fn struct_field(&self, index: usize) -> Option<(FieldInfo, &dyn ValueView)> {
        self.node.struct_field(index)
    }
    #[inline]
    fn lookup_field(&self, name: &str) -> Option<&dyn ValueView> {
        self.node.lookup_field(name)
    }
    #[inline]
    fn struct_attrs(&self) -> &[Attr] {
        self.node.struct_attrs()
    }
    #[inline]
    fn struct_has_pending_fields(&self) -> bool {
        self.node.struct_has_pending_fields()
    }
    #[inline]
    fn struct_is_closed(&self) -> bool {
        self.node.struct_is_closed()
    }
    #[inline]
    fn pattern_constraint_len(&self) -> usize {
        self.node.pattern_constraint_len()
    }
    #[inline]
    fn pattern_constraint(&self, index: usize) -> Option<(&dyn ValueView, &dyn ValueView)> {
        self.node.pattern_constraint(index)
    }
    #[inline]
    fn list_len(&self) -> usize {
        self.node.list_len()
    }
    #[inline]
    fn list_elem(&self, index: usize) -> Option<&dyn ValueView> {
        self.node.list_elem(index)
    }
    #[inline]
    fn list_elem_span(&self, index: usize) -> Span {
        self.node.list_elem_span(index)
    }
    #[inline]
    fn list_elem_reference(&self, index: usize) -> Span {
        self.node.list_elem_reference(index)
    }
    #[inline]
    fn list_is_open(&self) -> bool {
        self.node.list_is_open()
    }
    #[inline]
    fn list_open_elem(&self) -> Option<&dyn ValueView> {
        self.node.list_open_elem()
    }
    #[inline]
    fn bound_len(&self) -> usize {
        self.node.bound_len()
    }
    #[inline]
    fn bound_at(&self, index: usize) -> Option<(BoundOp, &dyn ValueView)> {
        self.node.bound_at(index)
    }
    #[inline]
    fn disjunction_len(&self) -> usize {
        self.node.disjunction_len()
    }
    #[inline]
    fn disjunction_variant(&self, index: usize) -> Option<(bool, &dyn ValueView)> {
        self.node.disjunction_variant(index)
    }
    #[inline]
    fn default_view(&self) -> Option<&dyn ValueView> {
        self.node.default_view()
    }
    #[inline]
    fn validator(&self) -> Option<&dyn ValidatorConstraint> {
        self.node.validator()
    }
}

/// Complete evaluated CUE value returned by [`crate::CueEvaluator`] / [`crate::EvalSession`],
/// directly implementing [`ValueView`] with zero cloning when inspected by `rscue-export` or `rscue-stdlib`.
#[derive(Clone, Debug)]
pub struct EvaluatedValue {
    root: Arc<EvalNode>,
    diagnostics: Vec<Diagnostic>,
}

impl EvaluatedValue {
    #[must_use]
    /// Creates a new instance.
    pub fn new(root: Arc<EvalNode>, diagnostics: Vec<Diagnostic>) -> Self {
        Self { root, diagnostics }
    }

    #[inline]
    #[must_use]
    /// Converts to view.
    pub fn as_view(&self) -> EvalValueView<'_> {
        EvalValueView::new(&self.root)
    }

    #[inline]
    #[must_use]
    /// Returns the root node.
    pub fn root_node(&self) -> &EvalNode {
        &self.root
    }

    #[inline]
    #[must_use]
    /// Returns the diagnostics.
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }

    #[inline]
    #[must_use]
    /// Returns whether errors holds.
    pub fn has_errors(&self) -> bool {
        self.diagnostics
            .iter()
            .any(|d| d.severity == rscue_core::Severity::Error)
            || self.is_bottom()
    }

    /// Recursively collects all hard bottom errors reachable in non-optional exported/hidden fields.
    #[must_use]
    pub fn collect_errors(&self) -> Vec<BottomInfo<'_>> {
        let mut out = Vec::new();
        let mut visited = FxHashSet::default();
        collect_node_errors(&self.root, &mut visited, &mut out);
        out
    }
}

fn collect_node_errors<'a>(
    node: &'a EvalNode,
    visited: &mut FxHashSet<usize>,
    out: &mut Vec<BottomInfo<'a>>,
) {
    match node {
        EvalNode::Bottom(b) if !b.kind.is_incomplete() => {
            out.push(b.as_info());
        }
        EvalNode::Struct { fields, .. } => {
            if !visited.insert(std::ptr::from_ref::<EvalNode>(node) as usize) {
                return;
            }
            for (info, child) in fields {
                if info.is_optional {
                    continue;
                }
                collect_node_errors(child, visited, out);
            }
        }
        EvalNode::List { elems, .. } => {
            if !visited.insert(std::ptr::from_ref::<EvalNode>(node) as usize) {
                return;
            }
            for elem in elems {
                collect_node_errors(elem, visited, out);
            }
        }
        EvalNode::Disjunction {
            default_node: Some(def),
            ..
        } => {
            if !visited.insert(std::ptr::from_ref::<EvalNode>(node) as usize) {
                return;
            }
            collect_node_errors(def, visited, out);
        }
        _ => {}
    }
}

impl ValueView for EvaluatedValue {
    #[inline]
    fn kind(&self) -> ValueKind {
        self.root.kind()
    }
    #[inline]
    fn is_concrete(&self) -> bool {
        self.root.is_concrete()
    }
    #[inline]
    fn as_bool(&self) -> Option<bool> {
        self.root.as_bool()
    }
    #[inline]
    fn as_int(&self) -> Option<&CueInt> {
        self.root.as_int()
    }
    #[inline]
    fn as_float(&self) -> Option<&CueFloat> {
        self.root.as_float()
    }
    #[inline]
    fn as_str(&self) -> Option<&str> {
        self.root.as_str()
    }
    #[inline]
    fn as_bytes(&self) -> Option<&[u8]> {
        self.root.as_bytes()
    }
    #[inline]
    fn bottom_info(&self) -> Option<BottomInfo<'_>> {
        self.root.bottom_info()
    }
    #[inline]
    fn struct_len(&self) -> usize {
        self.root.struct_len()
    }
    #[inline]
    fn struct_field(&self, index: usize) -> Option<(FieldInfo, &dyn ValueView)> {
        self.root.struct_field(index)
    }
    #[inline]
    fn lookup_field(&self, name: &str) -> Option<&dyn ValueView> {
        self.root.lookup_field(name)
    }
    #[inline]
    fn struct_attrs(&self) -> &[Attr] {
        self.root.struct_attrs()
    }
    #[inline]
    fn struct_has_pending_fields(&self) -> bool {
        self.root.struct_has_pending_fields()
    }
    #[inline]
    fn struct_is_closed(&self) -> bool {
        self.root.struct_is_closed()
    }
    #[inline]
    fn pattern_constraint_len(&self) -> usize {
        self.root.pattern_constraint_len()
    }
    #[inline]
    fn pattern_constraint(&self, index: usize) -> Option<(&dyn ValueView, &dyn ValueView)> {
        self.root.pattern_constraint(index)
    }
    #[inline]
    fn list_len(&self) -> usize {
        self.root.list_len()
    }
    #[inline]
    fn list_elem(&self, index: usize) -> Option<&dyn ValueView> {
        self.root.list_elem(index)
    }
    #[inline]
    fn list_elem_span(&self, index: usize) -> Span {
        self.root.list_elem_span(index)
    }
    #[inline]
    fn list_elem_reference(&self, index: usize) -> Span {
        self.root.list_elem_reference(index)
    }
    #[inline]
    fn list_is_open(&self) -> bool {
        self.root.list_is_open()
    }
    #[inline]
    fn list_open_elem(&self) -> Option<&dyn ValueView> {
        self.root.list_open_elem()
    }
    #[inline]
    fn bound_len(&self) -> usize {
        self.root.bound_len()
    }
    #[inline]
    fn bound_at(&self, index: usize) -> Option<(BoundOp, &dyn ValueView)> {
        self.root.bound_at(index)
    }
    #[inline]
    fn disjunction_len(&self) -> usize {
        self.root.disjunction_len()
    }
    #[inline]
    fn disjunction_variant(&self, index: usize) -> Option<(bool, &dyn ValueView)> {
        self.root.disjunction_variant(index)
    }
    #[inline]
    fn default_view(&self) -> Option<&dyn ValueView> {
        self.root.default_view()
    }
    #[inline]
    fn validator(&self) -> Option<&dyn ValidatorConstraint> {
        self.root.validator()
    }
}

/// Arguments for [`freeze_vertex`].
pub struct FreezeVertexArgs<'a0, 'a1, 'a2> {
    /// The `id` argument.
    pub id: VertexId,
    /// The `arena` argument.
    pub arena: &'a0 EvalArena,
    /// The `interner` argument.
    pub interner: &'a1 FxInterner,
    /// The `memo` argument.
    pub memo: &'a2 mut FxHashMap<VertexId, Arc<EvalNode>>,
}

/// Converts a finalized `VertexId` in `EvalArena` into a memoized [`Arc<EvalNode>`] DAG.
#[must_use]
pub fn freeze_vertex(
    FreezeVertexArgs {
        id,
        arena,
        interner,
        memo,
    }: FreezeVertexArgs<'_, '_, '_>,
) -> Arc<EvalNode> {
    freeze_vertex_impl(FreezeVertexImplArgs {
        id,
        arena,
        interner,
        memo,
        export_only: false,
    })
}

/// Like [`freeze_vertex`], but keeps only what data exporters need.
///
/// That is what data exporters (JSON/YAML/text) and export
/// validation inspect: optional-field values are replaced with `_` and struct pattern
/// constraints are dropped. Field metadata (labels, optionality) is preserved.
///
/// `memo` must not be shared with [`freeze_vertex`] calls.
#[must_use]
pub fn freeze_vertex_for_export(
    FreezeVertexArgs {
        id,
        arena,
        interner,
        memo,
    }: FreezeVertexArgs<'_, '_, '_>,
) -> Arc<EvalNode> {
    freeze_vertex_impl(FreezeVertexImplArgs {
        id,
        arena,
        interner,
        memo,
        export_only: true,
    })
}

/// The source span of a vertex, what Go's `cue.Value.Pos()` reports: the only
/// conjunct's source, else the last conjunct that has one.
fn vertex_origin_span(vertex: &crate::graph::Vertex) -> Span {
    if !vertex.origin.is_dummy() {
        return vertex.origin;
    }
    vertex
        .conjuncts
        .iter()
        .map(|conjunct| conjunct.span)
        .rfind(|span| !span.is_dummy())
        .unwrap_or(vertex.span)
}

/// Arguments for [`freeze_value`].
pub struct FreezeValueArgs<'a0, 'a1, 'a2, 'a3> {
    /// The `val` argument.
    pub val: &'a0 VertexValue,
    /// The `arena` argument.
    pub arena: &'a1 EvalArena,
    /// The `interner` argument.
    pub interner: &'a2 FxInterner,
    /// The `memo` argument.
    pub memo: &'a3 mut FxHashMap<VertexId, Arc<EvalNode>>,
}

/// Freezes value.
#[must_use]
pub fn freeze_value(
    FreezeValueArgs {
        val,
        arena,
        interner,
        memo,
    }: FreezeValueArgs<'_, '_, '_, '_>,
) -> Arc<EvalNode> {
    freeze_value_impl(FreezeValueImplArgs {
        val,
        arena,
        interner,
        memo,
        export_only: false,
    })
}

struct FreezeVertexImplArgs<'a0, 'a1, 'a2> {
    id: VertexId,
    arena: &'a0 EvalArena,
    interner: &'a1 FxInterner,
    memo: &'a2 mut FxHashMap<VertexId, Arc<EvalNode>>,
    export_only: bool,
}

fn freeze_vertex_impl(
    FreezeVertexImplArgs {
        id,
        arena,
        interner,
        memo,
        export_only,
    }: FreezeVertexImplArgs<'_, '_, '_>,
) -> Arc<EvalNode> {
    if let Some(cached) = memo.get(&id) {
        return Arc::clone(cached);
    }
    // Insert temporary placeholder to guard against unexpected cycles during freezing.
    let placeholder = Arc::new(EvalNode::Top);
    memo.insert(id, placeholder);

    let vertex = arena.vertex(id);
    let node = if vertex.state == EvalState::Unstarted && vertex.conjuncts.is_empty() {
        Arc::new(EvalNode::Top)
    } else {
        freeze_value_impl(FreezeValueImplArgs {
            val: &vertex.value,
            arena,
            interner,
            memo,
            export_only,
        })
    };
    memo.insert(id, Arc::clone(&node));
    node
}

struct FreezeValueImplArgs<'a0, 'a1, 'a2, 'a3> {
    val: &'a0 VertexValue,
    arena: &'a1 EvalArena,
    interner: &'a2 FxInterner,
    memo: &'a3 mut FxHashMap<VertexId, Arc<EvalNode>>,
    export_only: bool,
}

fn freeze_value_impl(
    FreezeValueImplArgs {
        val,
        arena,
        interner,
        memo,
        export_only,
    }: FreezeValueImplArgs<'_, '_, '_, '_>,
) -> Arc<EvalNode> {
    let node = match val {
        VertexValue::Top => EvalNode::Top,
        VertexValue::Bottom(b) => EvalNode::Bottom(b.to_bottom_data()),
        VertexValue::Null => EvalNode::Null,
        VertexValue::Bool(b) => EvalNode::Bool(*b),
        VertexValue::Int {
            concrete,
            bounds,
            validators,
        } => {
            if let Some(i) = concrete {
                EvalNode::Int(Some(i.clone()))
            } else if bounds.is_empty() && validators.is_empty() {
                EvalNode::Int(None)
            } else {
                let bound_nodes = bounds
                    .iter()
                    .map(|b| {
                        (
                            b.op,
                            EvalNode::bound_rhs_to_node(EvalNodeBoundRhsToNodeArgs {
                                rhs: &b.rhs,
                                arena,
                                interner,
                                memo,
                            }),
                        )
                    })
                    .collect();
                let constraint = Arc::new(CompositeConstraint::from_parts(
                    CompositeConstraintFromPartsArgs {
                        base: BaseKindConstraint::Int,
                        bounds,
                        validators,
                        arena,
                        interner,
                        memo,
                    },
                ));
                EvalNode::Validator {
                    constraint,
                    bounds: bound_nodes,
                }
            }
        }
        VertexValue::Float {
            concrete,
            bounds,
            validators,
        } => {
            if let Some(f) = concrete {
                EvalNode::Float(Some(f.clone()))
            } else if bounds.is_empty() && validators.is_empty() {
                EvalNode::Float(None)
            } else {
                let bound_nodes = bounds
                    .iter()
                    .map(|b| {
                        (
                            b.op,
                            EvalNode::bound_rhs_to_node(EvalNodeBoundRhsToNodeArgs {
                                rhs: &b.rhs,
                                arena,
                                interner,
                                memo,
                            }),
                        )
                    })
                    .collect();
                let constraint = Arc::new(CompositeConstraint::from_parts(
                    CompositeConstraintFromPartsArgs {
                        base: BaseKindConstraint::Float,
                        bounds,
                        validators,
                        arena,
                        interner,
                        memo,
                    },
                ));
                EvalNode::Validator {
                    constraint,
                    bounds: bound_nodes,
                }
            }
        }
        VertexValue::Number { bounds, validators } => {
            if bounds.is_empty() && validators.is_empty() {
                EvalNode::Number
            } else if validators.is_empty() {
                let bound_nodes = bounds
                    .iter()
                    .map(|b| {
                        (
                            b.op,
                            EvalNode::bound_rhs_to_node(EvalNodeBoundRhsToNodeArgs {
                                rhs: &b.rhs,
                                arena,
                                interner,
                                memo,
                            }),
                        )
                    })
                    .collect();
                EvalNode::Bound {
                    bounds: bound_nodes,
                }
            } else {
                let bound_nodes = bounds
                    .iter()
                    .map(|b| {
                        (
                            b.op,
                            EvalNode::bound_rhs_to_node(EvalNodeBoundRhsToNodeArgs {
                                rhs: &b.rhs,
                                arena,
                                interner,
                                memo,
                            }),
                        )
                    })
                    .collect();
                let constraint = Arc::new(CompositeConstraint::from_parts(
                    CompositeConstraintFromPartsArgs {
                        base: BaseKindConstraint::Number,
                        bounds,
                        validators,
                        arena,
                        interner,
                        memo,
                    },
                ));
                EvalNode::Validator {
                    constraint,
                    bounds: bound_nodes,
                }
            }
        }
        VertexValue::String {
            concrete,
            bounds,
            validators,
        } => {
            if let Some(s) = concrete {
                EvalNode::String(Some(s.clone()))
            } else if bounds.is_empty() && validators.is_empty() {
                EvalNode::String(None)
            } else {
                let bound_nodes = bounds
                    .iter()
                    .map(|b| {
                        (
                            b.op,
                            EvalNode::bound_rhs_to_node(EvalNodeBoundRhsToNodeArgs {
                                rhs: &b.rhs,
                                arena,
                                interner,
                                memo,
                            }),
                        )
                    })
                    .collect();
                let constraint = Arc::new(CompositeConstraint::from_parts(
                    CompositeConstraintFromPartsArgs {
                        base: BaseKindConstraint::String,
                        bounds,
                        validators,
                        arena,
                        interner,
                        memo,
                    },
                ));
                EvalNode::Validator {
                    constraint,
                    bounds: bound_nodes,
                }
            }
        }
        VertexValue::Bytes {
            concrete,
            bounds,
            validators,
        } => {
            if let Some(b) = concrete {
                EvalNode::Bytes(Some(b.clone()))
            } else if bounds.is_empty() && validators.is_empty() {
                EvalNode::Bytes(None)
            } else {
                let bound_nodes = bounds
                    .iter()
                    .map(|b| {
                        (
                            b.op,
                            EvalNode::bound_rhs_to_node(EvalNodeBoundRhsToNodeArgs {
                                rhs: &b.rhs,
                                arena,
                                interner,
                                memo,
                            }),
                        )
                    })
                    .collect();
                let constraint = Arc::new(CompositeConstraint::from_parts(
                    CompositeConstraintFromPartsArgs {
                        base: BaseKindConstraint::Bytes,
                        bounds,
                        validators,
                        arena,
                        interner,
                        memo,
                    },
                ));
                EvalNode::Validator {
                    constraint,
                    bounds: bound_nodes,
                }
            }
        }
        VertexValue::Struct(st) => {
            if let Some(scalar) = &st.embedded_scalar {
                if let Some(b) = crate::lattice::extract_first_hard_bottom(val, arena) {
                    return Arc::new(EvalNode::Bottom(b.to_bottom_data()));
                }
                return freeze_value_impl(FreezeValueImplArgs {
                    val: scalar,
                    arena,
                    interner,
                    memo,
                    export_only,
                });
            }
            let mut fields = Vec::with_capacity(st.fields.len());
            let mut field_index = if !export_only && st.fields.len() > 8 {
                Some(FxHashMap::with_capacity_and_hasher(
                    st.fields.len(),
                    FxBuildHasher,
                ))
            } else {
                None
            };
            let order = if st.field_chains.len() > 1 && st.export_order.len() != st.fields.len() {
                st.compute_export_order(interner)
            } else {
                Vec::new()
            };
            let iter_order = if order.is_empty() {
                &st.export_order
            } else {
                &order
            };
            let top_node = export_only.then(|| Arc::new(EvalNode::Top));
            for (idx, slot) in st.iter_export_fields_with(iter_order).enumerate() {
                let label_str = interner.resolve(slot.label).to_string();
                let kind = slot.label.kind();
                let is_optional = slot.constraint == FieldConstraint::Optional;
                let is_definition = kind.is_definition();
                let is_hidden = kind.is_hidden();
                if let Some(ref mut map) = field_index {
                    map.entry(label_str.clone()).or_insert(idx);
                }
                let info = FieldInfo {
                    label: label_str,
                    label_id: Some(slot.label),
                    label_kind: kind,
                    is_optional,
                    is_required: slot.constraint == FieldConstraint::Required,
                    is_definition,
                    is_hidden,
                    attrs: if export_only {
                        Vec::new()
                    } else {
                        slot.attrs.iter().map(|a| (**a).clone()).collect()
                    },
                    span: vertex_origin_span(arena.vertex(slot.value)),
                    reference: arena.vertex(slot.value).reference,
                };
                let child = if let Some(ref top) = top_node
                    && (info.is_optional
                        || ((is_definition || is_hidden)
                            && (arena.vertex(slot.value).mat_flags
                                & crate::graph::MAT_NO_HARD_BOTTOM)
                                != 0))
                {
                    Arc::clone(top)
                } else {
                    freeze_vertex_impl(FreezeVertexImplArgs {
                        id: slot.value,
                        arena,
                        interner,
                        memo,
                        export_only,
                    })
                };
                fields.push((info, child));
            }
            let pattern_count = if export_only { 0 } else { st.patterns.len() };
            let mut patterns = Vec::with_capacity(pattern_count);
            for pat in &st.patterns[..pattern_count] {
                let pat_node = freeze_vertex(FreezeVertexArgs {
                    id: pat.pattern,
                    arena,
                    interner,
                    memo,
                });
                let val_node = Arc::new(EvalNode::Top);
                patterns.push((pat_node, val_node));
            }
            EvalNode::Struct {
                fields,
                field_index,
                patterns,
                attrs: if export_only {
                    Vec::new()
                } else {
                    st.attrs.clone()
                },
                is_closed: st.is_closed && !st.has_ellipsis,
                has_pending_fields: st.has_pending_fields,
            }
        }
        VertexValue::List(list) => {
            let elem_spans = list
                .elems
                .iter()
                .map(|&eid| vertex_origin_span(arena.vertex(eid)))
                .collect();
            let elem_references = list
                .elems
                .iter()
                .map(|&eid| arena.vertex(eid).reference)
                .collect();
            let elems = list
                .elems
                .iter()
                .map(|&eid| {
                    freeze_vertex_impl(FreezeVertexImplArgs {
                        id: eid,
                        arena,
                        interner,
                        memo,
                        export_only,
                    })
                })
                .collect();
            let open_elem = list.open_elem.map(|oe| {
                freeze_vertex_impl(FreezeVertexImplArgs {
                    id: oe,
                    arena,
                    interner,
                    memo,
                    export_only,
                })
            });
            EvalNode::List {
                elems,
                elem_spans,
                elem_references,
                is_open: list.is_open,
                open_elem,
            }
        }
        VertexValue::Bound(bdata) => {
            let bound_nodes = bdata
                .constraints
                .iter()
                .map(|b| {
                    (
                        b.op,
                        EvalNode::bound_rhs_to_node(EvalNodeBoundRhsToNodeArgs {
                            rhs: &b.rhs,
                            arena,
                            interner,
                            memo,
                        }),
                    )
                })
                .collect();
            if bdata.validators.is_empty() {
                EvalNode::Bound {
                    bounds: bound_nodes,
                }
            } else {
                let constraint = Arc::new(CompositeConstraint::from_parts(
                    CompositeConstraintFromPartsArgs {
                        base: BaseKindConstraint::Any,
                        bounds: &bdata.constraints,
                        validators: &bdata.validators,
                        arena,
                        interner,
                        memo,
                    },
                ));
                EvalNode::Validator {
                    constraint,
                    bounds: bound_nodes,
                }
            }
        }
        VertexValue::Disjunction(disj) => {
            let variants = disj
                .variants
                .iter()
                .map(|b| {
                    (
                        b.is_default,
                        freeze_vertex_impl(FreezeVertexImplArgs {
                            id: b.vertex,
                            arena,
                            interner,
                            memo,
                            export_only,
                        }),
                    )
                })
                .collect();
            let default_node = disj.default_vertex.map(|dv| {
                freeze_vertex_impl(FreezeVertexImplArgs {
                    id: dv,
                    arena,
                    interner,
                    memo,
                    export_only,
                })
            });
            EvalNode::Disjunction {
                variants,
                default_node,
            }
        }
        VertexValue::Validator(vs) => {
            if vs.len() == 1 {
                EvalNode::Validator {
                    constraint: Arc::clone(&vs[0]),
                    bounds: Vec::new(),
                }
            } else {
                let constraint = Arc::new(CompositeConstraint::from_parts(
                    CompositeConstraintFromPartsArgs {
                        base: BaseKindConstraint::Any,
                        bounds: &[],
                        validators: vs,
                        arena,
                        interner,
                        memo,
                    },
                ));
                EvalNode::Validator {
                    constraint,
                    bounds: Vec::new(),
                }
            }
        }
        VertexValue::Builtin(crate::graph::BuiltinTarget::StdlibFn(b)) => {
            if let Some(zv) = b.zero_arg_validator() {
                EvalNode::Validator {
                    constraint: zv,
                    bounds: Vec::new(),
                }
            } else {
                EvalNode::Bottom(BottomData::new(
                    BottomKind::Incomplete,
                    "cannot export uncalled builtin function",
                ))
            }
        }
        VertexValue::Builtin(_) => EvalNode::Bottom(BottomData::new(
            BottomKind::Incomplete,
            "cannot export uncalled package or builtin reference",
        )),
    };
    Arc::new(node)
}

// ============================================================================
// Zero-Arc Borrowed ArenaView<'a> for In-Evaluation Stdlib Calls
// ============================================================================

/// Zero-`Arc` borrowed view over `EvalArena` used when passing values into `rscue-stdlib`.
///
/// For all scalars (`Top`, `Bottom`, `Null`, `Bool`, `Int`, `Float`, `Number`, `String`,
/// `Bytes`, `Validator`), constructs on the stack with **zero** heap allocation.
pub enum ArenaView<'a> {
    /// The top variant.
    Top,
    /// The bottom variant.
    Bottom {
        /// The kind.
        kind: BottomKind,
        /// The message.
        message: &'a str,
        /// The span.
        span: Span,
    },
    /// The null variant.
    Null,
    /// The bool variant.
    Bool(Option<bool>),
    /// The int variant.
    Int(Option<&'a CueInt>),
    /// The float variant.
    Float(Option<&'a CueFloat>),
    /// The number variant.
    Number,
    /// The string variant.
    String(Option<&'a str>),
    /// The bytes variant.
    Bytes(Option<&'a [u8]>),
    /// The struct variant.
    Struct {
        /// The fields.
        fields: Vec<(FieldInfo, Self)>,
        /// The attrs.
        attrs: &'a [Attr],
        /// The is closed.
        is_closed: bool,
        /// The has pending fields.
        has_pending_fields: bool,
    },
    /// The list variant.
    List {
        /// The elems.
        elems: Vec<Self>,
        /// The is open.
        is_open: bool,
        /// The open elem.
        open_elem: Option<Box<Self>>,
    },
    /// The bound variant.
    Bound {
        /// The bounds.
        bounds: SmallVec<[(BoundOp, Box<Self>); 4]>,
    },
    /// The disjunction variant.
    Disjunction {
        /// The variants.
        variants: SmallVec<[(bool, Box<Self>); 4]>,
        /// The default view.
        default_view: Option<Box<Self>>,
    },
    /// The validator variant.
    Validator(&'a dyn ValidatorConstraint),
    /// The owned node variant.
    OwnedNode(Arc<EvalNode>),
}

impl<'a> ArenaView<'a> {
    /// Builds a zero-`Arc` borrowed [`ArenaView`] from a [`VertexId`].
    #[must_use]
    pub fn from_vertex(id: VertexId, arena: &'a EvalArena, interner: &'a FxInterner) -> Self {
        Self::from_value(&arena.vertex(id).value, arena, interner)
    }

    #[must_use]
    /// Creates a value from value.
    pub fn from_value(
        val: &'a VertexValue,
        arena: &'a EvalArena,
        interner: &'a FxInterner,
    ) -> Self {
        match val {
            VertexValue::Top => Self::Top,
            VertexValue::Bottom(b) => Self::Bottom {
                kind: b.kind,
                message: &b.message,
                span: b.span,
            },
            VertexValue::Null => Self::Null,
            VertexValue::Bool(b) => Self::Bool(*b),
            VertexValue::Int {
                concrete: Some(i), ..
            } => Self::Int(Some(i)),
            VertexValue::Int {
                concrete: None,
                bounds,
                validators,
            } => {
                if bounds.is_empty() && validators.is_empty() {
                    Self::Int(None)
                } else {
                    let mut memo = FxHashMap::default();
                    Self::OwnedNode(freeze_value(FreezeValueArgs {
                        val,
                        arena,
                        interner,
                        memo: &mut memo,
                    }))
                }
            }
            VertexValue::Float {
                concrete: Some(f), ..
            } => Self::Float(Some(f)),
            VertexValue::Float {
                concrete: None,
                bounds,
                validators,
            } => {
                if bounds.is_empty() && validators.is_empty() {
                    Self::Float(None)
                } else {
                    let mut memo = FxHashMap::default();
                    Self::OwnedNode(freeze_value(FreezeValueArgs {
                        val,
                        arena,
                        interner,
                        memo: &mut memo,
                    }))
                }
            }
            VertexValue::Number { bounds, validators } => {
                if bounds.is_empty() && validators.is_empty() {
                    Self::Number
                } else {
                    let mut memo = FxHashMap::default();
                    Self::OwnedNode(freeze_value(FreezeValueArgs {
                        val,
                        arena,
                        interner,
                        memo: &mut memo,
                    }))
                }
            }
            VertexValue::String {
                concrete: Some(s), ..
            } => Self::String(Some(s.as_str())),
            VertexValue::String {
                concrete: None,
                bounds,
                validators,
            } => {
                if bounds.is_empty() && validators.is_empty() {
                    Self::String(None)
                } else {
                    let mut memo = FxHashMap::default();
                    Self::OwnedNode(freeze_value(FreezeValueArgs {
                        val,
                        arena,
                        interner,
                        memo: &mut memo,
                    }))
                }
            }
            VertexValue::Bytes {
                concrete: Some(b), ..
            } => Self::Bytes(Some(b.as_slice())),
            VertexValue::Bytes {
                concrete: None,
                bounds,
                validators,
            } => {
                if bounds.is_empty() && validators.is_empty() {
                    Self::Bytes(None)
                } else {
                    let mut memo = FxHashMap::default();
                    Self::OwnedNode(freeze_value(FreezeValueArgs {
                        val,
                        arena,
                        interner,
                        memo: &mut memo,
                    }))
                }
            }
            VertexValue::Struct(st) => {
                if let Some(scalar) = &st.embedded_scalar {
                    if let Some(b) = crate::lattice::extract_first_hard_bottom(val, arena) {
                        return Self::OwnedNode(Arc::new(EvalNode::Bottom(b.to_bottom_data())));
                    }
                    return Self::from_value(scalar, arena, interner);
                }
                let mut fields = Vec::with_capacity(st.fields.len());
                let order = if st.field_chains.len() > 1 && st.export_order.len() != st.fields.len()
                {
                    st.compute_export_order(interner)
                } else {
                    Vec::new()
                };
                let iter_order = if order.is_empty() {
                    &st.export_order
                } else {
                    &order
                };
                for slot in st.iter_export_fields_with(iter_order) {
                    let kind = slot.label.kind();
                    let info = FieldInfo {
                        label: interner.resolve(slot.label).to_string(),
                        label_id: Some(slot.label),
                        label_kind: kind,
                        is_optional: slot.constraint == FieldConstraint::Optional,
                        is_required: slot.constraint == FieldConstraint::Required,
                        is_definition: kind.is_definition(),
                        is_hidden: kind.is_hidden(),
                        attrs: slot.attrs.iter().map(|a| (**a).clone()).collect(),
                        span: vertex_origin_span(arena.vertex(slot.value)),
                        reference: arena.vertex(slot.value).reference,
                    };
                    fields.push((info, Self::from_vertex(slot.value, arena, interner)));
                }
                Self::Struct {
                    fields,
                    attrs: &st.attrs,
                    is_closed: st.is_closed && !st.has_ellipsis,
                    has_pending_fields: st.has_pending_fields,
                }
            }
            VertexValue::List(list) => {
                let elems = list
                    .elems
                    .iter()
                    .map(|&eid| Self::from_vertex(eid, arena, interner))
                    .collect();
                let open_elem = list
                    .open_elem
                    .map(|oe| Box::new(Self::from_vertex(oe, arena, interner)));
                Self::List {
                    elems,
                    is_open: list.is_open,
                    open_elem,
                }
            }
            VertexValue::Bound(bdata) => {
                if !bdata.validators.is_empty() {
                    let mut memo = FxHashMap::default();
                    return Self::OwnedNode(freeze_value(FreezeValueArgs {
                        val,
                        arena,
                        interner,
                        memo: &mut memo,
                    }));
                }
                let bounds = bdata
                    .constraints
                    .iter()
                    .map(|b| {
                        (
                            b.op,
                            Box::new(Self::from_bound_rhs(&b.rhs, arena, interner)),
                        )
                    })
                    .collect();
                Self::Bound { bounds }
            }
            VertexValue::Disjunction(disj) => Self::from_disjunction(disj, arena, interner),
            VertexValue::Validator(vs) => {
                if vs.len() == 1 {
                    Self::Validator(vs[0].as_ref())
                } else {
                    let mut memo = FxHashMap::default();
                    Self::OwnedNode(freeze_value(FreezeValueArgs {
                        val,
                        arena,
                        interner,
                        memo: &mut memo,
                    }))
                }
            }
            VertexValue::Builtin(crate::graph::BuiltinTarget::StdlibFn(b)) => {
                if let Some(zv) = b.zero_arg_validator() {
                    let mut memo = FxHashMap::default();
                    Self::OwnedNode(freeze_value(FreezeValueArgs {
                        val: &VertexValue::Validator(vec![zv]),
                        arena,
                        interner,
                        memo: &mut memo,
                    }))
                } else {
                    Self::Bottom {
                        kind: BottomKind::Incomplete,
                        message: "uncalled builtin function",
                        span: Span::dummy(),
                    }
                }
            }
            VertexValue::Builtin(_) => Self::Bottom {
                kind: BottomKind::Incomplete,
                message: "uncalled builtin reference",
                span: Span::dummy(),
            },
        }
    }

    fn from_disjunction(
        disj: &'a DisjunctionData,
        arena: &'a EvalArena,
        interner: &'a FxInterner,
    ) -> Self {
        let variants = disj
            .variants
            .iter()
            .map(|b| {
                (
                    b.is_default,
                    Box::new(Self::from_vertex(b.vertex, arena, interner)),
                )
            })
            .collect();
        let default_view = disj
            .default_vertex
            .map(|dv| Box::new(Self::from_vertex(dv, arena, interner)));
        Self::Disjunction {
            variants,
            default_view,
        }
    }

    fn from_bound_rhs(rhs: &'a BoundRhs, arena: &'a EvalArena, interner: &'a FxInterner) -> Self {
        match rhs {
            BoundRhs::Null => Self::Null,
            BoundRhs::Bool(b) => Self::Bool(Some(*b)),
            BoundRhs::Int(i) => Self::Int(Some(i)),
            BoundRhs::Float(f) => Self::Float(Some(f)),
            BoundRhs::String(s) => Self::String(Some(s.as_str())),
            BoundRhs::Bytes(b) => Self::Bytes(Some(b.as_slice())),
            BoundRhs::Vertex(vid) => Self::from_vertex(*vid, arena, interner),
        }
    }
}

impl fmt::Debug for ArenaView<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ArenaView({:?})", self.kind())
    }
}

impl ValueView for ArenaView<'_> {
    fn kind(&self) -> ValueKind {
        match self {
            Self::Top => ValueKind::Top,
            Self::Bottom { .. } => ValueKind::Bottom,
            Self::Null => ValueKind::Null,
            Self::Bool(_) => ValueKind::Bool,
            Self::Int(_) => ValueKind::Int,
            Self::Float(_) => ValueKind::Float,
            Self::Number => ValueKind::Number,
            Self::String(_) => ValueKind::String,
            Self::Bytes(_) => ValueKind::Bytes,
            Self::Struct { .. } => ValueKind::Struct,
            Self::List { .. } => ValueKind::List,
            Self::Bound { .. } => ValueKind::Bound,
            Self::Disjunction { .. } => ValueKind::Disjunction,
            Self::Validator(_) => ValueKind::Validator,
            Self::OwnedNode(n) => n.kind(),
        }
    }

    #[expect(
        clippy::match_same_arms,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    fn is_concrete(&self) -> bool {
        match self {
            Self::Null => true,
            Self::Bool(Some(_))
            | Self::Int(Some(_))
            | Self::Float(Some(_))
            | Self::String(Some(_))
            | Self::Bytes(Some(_)) => true,
            Self::Struct {
                has_pending_fields: true,
                ..
            } => false,
            Self::Struct { fields, .. } => fields
                .iter()
                .filter(|(info, _)| info.is_exported_data())
                .all(|(info, v)| !info.is_required && v.is_concrete()),
            Self::List { elems, is_open, .. } => {
                !is_open && elems.iter().all(ValueView::is_concrete)
            }
            Self::OwnedNode(n) => n.is_concrete(),
            _ => false,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => *b,
            Self::OwnedNode(n) => n.as_bool(),
            _ => None,
        }
    }

    fn as_int(&self) -> Option<&CueInt> {
        match self {
            Self::Int(Some(i)) => Some(i),
            Self::OwnedNode(n) => n.as_int(),
            _ => None,
        }
    }

    fn as_float(&self) -> Option<&CueFloat> {
        match self {
            Self::Float(Some(f)) => Some(f),
            Self::OwnedNode(n) => n.as_float(),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(Some(s)) => Some(s),
            Self::OwnedNode(n) => n.as_str(),
            _ => None,
        }
    }

    fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Bytes(Some(b)) => Some(b),
            Self::OwnedNode(n) => n.as_bytes(),
            _ => None,
        }
    }

    fn bottom_info(&self) -> Option<BottomInfo<'_>> {
        match self {
            Self::Bottom {
                kind,
                message,
                span,
            } => Some(BottomInfo {
                kind: *kind,
                message: std::borrow::Cow::Borrowed(message),
                span: *span,
                code: None,
            }),
            Self::OwnedNode(n) => n.bottom_info(),
            _ => None,
        }
    }

    fn struct_len(&self) -> usize {
        match self {
            Self::Struct { fields, .. } => fields.len(),
            Self::OwnedNode(n) => n.struct_len(),
            _ => 0,
        }
    }

    fn struct_field(&self, index: usize) -> Option<(FieldInfo, &dyn ValueView)> {
        match self {
            Self::Struct { fields, .. } => fields
                .get(index)
                .map(|(info, val)| (info.clone(), val as &dyn ValueView)),
            Self::OwnedNode(n) => n.struct_field(index),
            _ => None,
        }
    }

    fn struct_attrs(&self) -> &[Attr] {
        match self {
            Self::Struct { attrs, .. } => attrs,
            Self::OwnedNode(n) => n.struct_attrs(),
            _ => &[],
        }
    }

    fn struct_has_pending_fields(&self) -> bool {
        match self {
            Self::Struct {
                has_pending_fields, ..
            } => *has_pending_fields,
            Self::OwnedNode(n) => n.struct_has_pending_fields(),
            _ => false,
        }
    }

    fn struct_is_closed(&self) -> bool {
        match self {
            Self::Struct { is_closed, .. } => *is_closed,
            Self::OwnedNode(n) => n.struct_is_closed(),
            _ => false,
        }
    }

    fn list_len(&self) -> usize {
        match self {
            Self::List { elems, .. } => elems.len(),
            Self::OwnedNode(n) => n.list_len(),
            _ => 0,
        }
    }

    fn list_elem_span(&self, index: usize) -> Span {
        match self {
            Self::OwnedNode(n) => n.list_elem_span(index),
            _ => Span::dummy(),
        }
    }

    fn list_elem_reference(&self, index: usize) -> Span {
        match self {
            Self::OwnedNode(n) => n.list_elem_reference(index),
            _ => Span::dummy(),
        }
    }

    fn list_elem(&self, index: usize) -> Option<&dyn ValueView> {
        match self {
            Self::List { elems, .. } => elems.get(index).map(|v| v as &dyn ValueView),
            Self::OwnedNode(n) => n.list_elem(index),
            _ => None,
        }
    }

    fn list_is_open(&self) -> bool {
        match self {
            Self::List { is_open, .. } => *is_open,
            Self::OwnedNode(n) => n.list_is_open(),
            _ => false,
        }
    }

    fn list_open_elem(&self) -> Option<&dyn ValueView> {
        match self {
            Self::List { open_elem, .. } => open_elem.as_deref().map(|v| v as &dyn ValueView),
            Self::OwnedNode(n) => n.list_open_elem(),
            _ => None,
        }
    }

    fn bound_len(&self) -> usize {
        match self {
            Self::Bound { bounds } => bounds.len(),
            Self::OwnedNode(n) => n.bound_len(),
            _ => 0,
        }
    }

    fn bound_at(&self, index: usize) -> Option<(BoundOp, &dyn ValueView)> {
        match self {
            Self::Bound { bounds } => bounds
                .get(index)
                .map(|(op, val)| (*op, val.as_ref() as &dyn ValueView)),
            Self::OwnedNode(n) => n.bound_at(index),
            _ => None,
        }
    }

    fn disjunction_len(&self) -> usize {
        match self {
            Self::Disjunction { variants, .. } => variants.len(),
            Self::OwnedNode(n) => n.disjunction_len(),
            _ => 0,
        }
    }

    fn disjunction_variant(&self, index: usize) -> Option<(bool, &dyn ValueView)> {
        match self {
            Self::Disjunction { variants, .. } => variants
                .get(index)
                .map(|(d, v)| (*d, v.as_ref() as &dyn ValueView)),
            Self::OwnedNode(n) => n.disjunction_variant(index),
            _ => None,
        }
    }

    fn default_view(&self) -> Option<&dyn ValueView> {
        match self {
            Self::Disjunction { default_view, .. } => {
                default_view.as_deref().map(|v| v as &dyn ValueView)
            }
            Self::OwnedNode(n) => n.default_view(),
            _ => None,
        }
    }

    fn validator(&self) -> Option<&dyn ValidatorConstraint> {
        match self {
            Self::Validator(v) => Some(*v),
            Self::OwnedNode(n) => n.validator(),
            _ => None,
        }
    }
}

/// Arguments for [`materialized_to_vertex_value`].
pub struct MaterializedToVertexValueArgs<'a0, 'a1> {
    /// The `mv` argument.
    pub mv: rscue_core::MaterializedValue,
    /// The `arena` argument.
    pub arena: &'a0 mut EvalArena,
    /// The `interner` argument.
    pub interner: &'a1 mut FxInterner,
    /// The `span` argument.
    pub span: Span,
}

/// Converts a [`rscue_core::MaterializedValue`] returned by `rscue-stdlib` into an arena [`VertexValue`].
#[must_use]
pub fn materialized_to_vertex_value(
    MaterializedToVertexValueArgs {
        mv,
        arena,
        interner,
        span,
    }: MaterializedToVertexValueArgs<'_, '_>,
) -> VertexValue {
    use rscue_core::{LabelKind, MaterializedValue};
    match mv {
        MaterializedValue::Top => VertexValue::Top,
        MaterializedValue::Bottom(b) => VertexValue::Bottom(BottomPayload::new(
            b.kind,
            b.message,
            if b.span.is_dummy() { span } else { b.span },
        )),
        MaterializedValue::Null => VertexValue::Null,
        MaterializedValue::Bool(b) => VertexValue::Bool(b),
        MaterializedValue::Int(Some(i)) => VertexValue::int(i),
        MaterializedValue::Int(None) => VertexValue::int_type(),
        MaterializedValue::Float(Some(f)) => VertexValue::float(f),
        MaterializedValue::Float(None) => VertexValue::float_type(),
        MaterializedValue::Number => VertexValue::number_type(),
        MaterializedValue::String(Some(s)) => VertexValue::string(s),
        MaterializedValue::String(None) => VertexValue::string_type(),
        MaterializedValue::Bytes(Some(b)) => VertexValue::bytes(b),
        MaterializedValue::Bytes(None) => VertexValue::bytes_type(),
        MaterializedValue::Struct(ms) => {
            let mut st = crate::graph::StructData {
                is_closed: ms.is_closed,
                ..Default::default()
            };
            for attr in ms.attrs {
                st.push_attr(attr);
            }
            for (_, (info, child_mv)) in ms.fields {
                let kind = info.label_kind;
                let lid = info
                    .label_id
                    .unwrap_or_else(|| interner.intern_label(&info.label, kind, None));
                let constraint = if info.is_optional {
                    FieldConstraint::Optional
                } else if info.is_required {
                    FieldConstraint::Required
                } else {
                    FieldConstraint::None
                };
                let child_val = materialized_to_vertex_value(MaterializedToVertexValueArgs {
                    mv: child_mv,
                    arena,
                    interner,
                    span,
                });
                let child_vid = arena.alloc_val(child_val, span);
                let slot_idx = st.ensure_field(lid, constraint, || child_vid);
                for a in info.attrs {
                    st.push_field_attr(slot_idx, Arc::new(a));
                }
                let _ = kind == LabelKind::Regular;
            }
            VertexValue::struct_val(st)
        }
        MaterializedValue::List(ml) => {
            let elems = ml
                .elements
                .into_iter()
                .map(|elem| {
                    let ev = materialized_to_vertex_value(MaterializedToVertexValueArgs {
                        mv: elem,
                        arena,
                        interner,
                        span,
                    });
                    arena.alloc_val(ev, span)
                })
                .collect();
            let open_elem = ml.open_elem.map(|oe| {
                let ov = materialized_to_vertex_value(MaterializedToVertexValueArgs {
                    mv: *oe,
                    arena,
                    interner,
                    span,
                });
                arena.alloc_val(ov, span)
            });
            VertexValue::list_val(crate::graph::ListData {
                elems,
                is_open: ml.is_open,
                open_elem,
                validators: SmallVec::new(),
            })
        }
        MaterializedValue::Bound(bounds) => {
            let mut out = SmallVec::new();
            for (op, rhs_mv) in bounds {
                let rhs_vv = materialized_to_vertex_value(MaterializedToVertexValueArgs {
                    mv: rhs_mv,
                    arena,
                    interner,
                    span,
                });
                let rhs_vid = arena.alloc_val(rhs_vv.clone(), span);
                if let Some(br) = BoundRhs::from_value(&rhs_vv, Some(rhs_vid)) {
                    out.push(BoundConstraint { op, rhs: br, span });
                }
            }
            VertexValue::bound_val(crate::graph::BoundData {
                constraints: out,
                validators: SmallVec::new(),
            })
        }
        MaterializedValue::Disjunction {
            variants,
            default_index,
        } => {
            let mut branches = SmallVec::new();
            let mut default_vertex = None;
            let mut has_marked = false;
            for (idx, v) in variants.into_iter().enumerate() {
                if v.is_default {
                    has_marked = true;
                }
                let vv = materialized_to_vertex_value(MaterializedToVertexValueArgs {
                    mv: v.value,
                    arena,
                    interner,
                    span,
                });
                let vid = arena.alloc_val(vv, span);
                if default_index == Some(idx) {
                    default_vertex = Some(vid);
                }
                branches.push(crate::graph::DisjunctBranch {
                    is_default: v.is_default,
                    vertex: vid,
                });
            }
            VertexValue::disj_val(DisjunctionData {
                variants: branches,
                default_vertex,
                has_marked_default: has_marked,
            })
        }
        MaterializedValue::Validator(v) => VertexValue::Validator(vec![v]),
    }
}

/// Arguments for [`validate_with_constraint`].
pub struct ValidateWithConstraintArgs<'a0, 'a1, 'a2, 'a3> {
    /// The `constraint` argument.
    pub constraint: &'a0 dyn ValidatorConstraint,
    /// The `val` argument.
    pub val: &'a1 VertexValue,
    /// The `arena` argument.
    pub arena: &'a2 EvalArena,
    /// The `interner` argument.
    pub interner: &'a3 FxInterner,
    /// The `span` argument.
    pub span: Span,
}

/// Helper to create a direct [`ArenaView`] from a [`VertexValue`] for validator calls.
///
/// # Errors
///
/// Returns an error if validate with constraint fails.
#[inline]
pub fn validate_with_constraint(
    ValidateWithConstraintArgs {
        constraint,
        val,
        arena,
        interner,
        span,
    }: ValidateWithConstraintArgs<'_, '_, '_, '_>,
) -> Result<(), BottomPayload> {
    let view = ArenaView::from_value(val, arena, interner);
    constraint
        .validate(&view)
        .map_err(|e| BottomPayload::new(e.kind, e.message, span))
}
