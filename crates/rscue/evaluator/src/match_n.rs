//! The matchN validator needs the live evaluation graph to unify arbitrary schemas.
use std::sync::Arc;

use rscue_core::{
    BottomKind, CueInt, CueNumericOps, Span, ValidatorConstraint, ValidatorError, ValueView,
};
use rscue_parser::FieldConstraint;
use rustc_hash::FxHashSet;

use crate::graph::{EvalArena, VertexId, VertexValue};
use crate::lattice::{
    VertexValuesStructurallyEqualArgs, has_any_hard_or_immediate_bottom,
    vertex_values_structurally_equal,
};
use crate::traits::UnifyHelper;

#[derive(Debug)]
pub struct MatchN {
    description: Box<str>,
    count: VertexId,
    schemas: VertexId,
}

impl ValidatorConstraint for MatchN {
    fn evaluator_constraint(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn name(&self) -> &str {
        "matchN"
    }

    fn describe(&self) -> String {
        self.description.to_string()
    }

    fn validate(&self, _: &dyn ValueView) -> Result<(), ValidatorError> {
        Err(ValidatorError::incomplete(
            "matchN requires an evaluation context",
        ))
    }
}

/// Arguments for [`constraint`].
pub struct ConstraintArgs<'a0, 'a1, 'a2> {
    /// The `args` argument.
    pub args: &'a0 [VertexId],
    /// The `arena` argument.
    pub arena: &'a1 EvalArena,
    /// The `span` argument.
    pub span: Span,
    /// The `source` argument.
    pub source: Option<&'a2 str>,
}

pub fn constraint(
    ConstraintArgs {
        args,
        arena,
        span,
        source,
    }: ConstraintArgs<'_, '_, '_>,
) -> VertexValue {
    let [count, schemas] = args else {
        return VertexValue::bottom(BottomKind::EvalError, "matchN expects 2 arguments", span);
    };
    for &arg in args {
        let value = &arena.vertex(arg).value;
        if value.is_bottom() {
            return value.clone();
        }
    }
    let VertexValue::List(_) = &arena.vertex(*schemas).value else {
        return VertexValue::bottom(
            BottomKind::EvalError,
            "matchN expects a list of schemas",
            span,
        );
    };
    VertexValue::Validator(vec![Arc::new(MatchN {
        description: source.unwrap_or("matchN").into(),
        count: *count,
        schemas: *schemas,
    })])
}

impl MatchN {
    pub(crate) fn check(
        &self,
        value: &VertexValue,
        span: Span,
        ctx: &mut dyn UnifyHelper,
    ) -> Result<(), ValidatorError> {
        // A recursive reference to this same probe adds no further constraint.
        // Descending into a different child must still check the schema afresh.
        let arena = ctx.arena();
        for &(count, schemas, subject) in &arena.active_matches {
            if count != self.count || schemas != self.schemas {
                continue;
            }
            let old = &arena.vertex(subject).value;
            let same = match (old, value) {
                (VertexValue::Struct(a), VertexValue::Struct(b)) => Arc::ptr_eq(a, b),
                (VertexValue::List(a), VertexValue::List(b)) => Arc::ptr_eq(a, b),
                _ => {
                    vertex_values_structurally_equal(VertexValuesStructurallyEqualArgs {
                        a: old,
                        b: value,
                        arena,
                        ops: CueNumericOps::default(),
                    }) == Some(true)
                }
            };
            if same {
                return Ok(());
            }
        }
        let VertexValue::List(list) = &arena.vertex(self.schemas).value else {
            return Err(ValidatorError::incomplete(
                "matchN expects a list of schemas",
            ));
        };
        let list = Arc::clone(list);
        // Probe each schema independently. Never merge its fields into the output.
        let subject = ctx.arena_mut().alloc_val(value.clone(), span);
        ctx.arena_mut()
            .active_matches
            .push((self.count, self.schemas, subject));
        let mut matched = 0u64;
        for &schema in &list.elems {
            if compatible(CompatibleArgs {
                value: subject,
                schema,
                span,
                ctx,
            }) {
                matched += 1;
            }
        }
        let actual = ctx
            .arena_mut()
            .alloc_val(VertexValue::int(CueInt::from(matched)), span);
        let valid = compatible(CompatibleArgs {
            value: actual,
            schema: self.count,
            span,
            ctx,
        });
        ctx.arena_mut().active_matches.pop();
        if valid {
            Ok(())
        } else {
            Err(ValidatorError::conflict(format!(
                "does not satisfy {}: {matched} matched",
                self.description
            )))
        }
    }
}

struct CompatibleArgs<'a0> {
    value: VertexId,
    schema: VertexId,
    span: Span,
    ctx: &'a0 mut dyn UnifyHelper,
}

fn compatible(
    CompatibleArgs {
        value,
        schema,
        span,
        ctx,
    }: CompatibleArgs<'_>,
) -> bool {
    let result = ctx.unify_vertices(value, schema, span);
    ctx.eval_vertex_id(result);
    ctx.materialize_for_disjunction_check(result);
    let arena = ctx.arena();
    let val = &arena.vertex(result).value;
    !has_any_hard_or_immediate_bottom(val, arena)
        && !has_required(val, arena, &mut FxHashSet::default())
}

fn has_required(val: &VertexValue, arena: &EvalArena, seen: &mut FxHashSet<VertexId>) -> bool {
    let mut child = |id| seen.insert(id) && has_required(&arena.vertex(id).value, arena, seen);
    match val {
        VertexValue::Struct(st) => st.fields.iter().any(|f| match f.constraint {
            FieldConstraint::Optional => false,
            FieldConstraint::Required => true,
            FieldConstraint::None => child(f.value),
        }),
        VertexValue::List(list) => list.elems.iter().copied().any(child),
        _ => false,
    }
}
