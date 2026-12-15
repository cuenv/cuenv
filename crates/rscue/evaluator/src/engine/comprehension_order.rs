//! A guard can see a concrete default, or a loop a partial collection,
//! before a sibling comprehension contributes to the same field. Waiting
//! for known producers avoids committing a yield we would have to retract.
use rscue_core::LabelId;
use rscue_hir::{
    HirArena, HirClause, HirExpr, HirExprId, HirFieldId, HirStructId, HirVisitor, ResolvedRef,
    UniverseSymbol,
};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use super::{
    ConjunctSource, EnvId, EvalArena, PendingComp, SlotSource, VertexId, VertexValue,
    walk_env_depth,
};

type Indices = SmallVec<[usize; 4]>;
type Producers = FxHashMap<LabelId, SmallVec<[(usize, HirFieldId); 2]>>;

#[derive(Clone, Copy)]
pub(super) enum Step {
    Key(usize),
    Comp(usize),
}

/// Arguments for [`pending`].
pub(super) struct PendingArgs<'a0, 'a1, 'a2> {
    /// The `comps` argument.
    pub(super) comps: &'a0 [PendingComp],
    /// The `target` argument.
    pub(super) target: VertexId,
    /// The `hir` argument.
    pub(super) hir: &'a1 HirArena,
    /// The `arena` argument.
    pub(super) arena: &'a2 EvalArena,
}

pub(super) fn pending(
    PendingArgs {
        comps,
        target,
        hir,
        arena,
    }: PendingArgs<'_, '_, '_>,
) -> SmallVec<[(Step, bool); 4]> {
    let mut steps = SmallVec::<[(Step, bool); 4]>::new();
    let VertexValue::Struct(st) = &arena.vertex(target).value else {
        return steps;
    };
    for (i, field) in st.dynamic_fields.iter().enumerate() {
        if field.resolved_key.is_none() {
            steps.push((Step::Key(i), false));
        }
    }
    let keys = steps.len();
    for (i, comp) in comps.iter().enumerate() {
        if !comp.done {
            steps.push((Step::Comp(i), false));
        }
    }
    if steps.len() < 2 || steps.len() == keys {
        return steps;
    }

    let mut producers = Producers::default();
    let mut expands = vec![false; steps.len()];
    for (i, &(step, _)) in steps.iter().enumerate() {
        let Step::Comp(idx) = step else { continue };
        let comp = hir.comprehension(comps[idx].comp_id);
        for body in [Some(comp.body), comp.fallback.map(|fb| fb.body)]
            .into_iter()
            .flatten()
        {
            if let HirExpr::Struct { struct_id, .. } = hir.expr(body) {
                let body = hir.hir_struct(*struct_id);
                expands[i] |= !body.dynamic_fields.is_empty()
                    || !body.comprehensions.is_empty()
                    || !body.embeddings.is_empty();
                for &field in hir.field_list(body.fields) {
                    producers
                        .entry(hir.field(field).label)
                        .or_default()
                        .push((i, field));
                }
            }
        }
    }
    let is_late = |step: Step| matches!(step, Step::Comp(c) if comps[c].has_bottom_test);
    let mut consumers = vec![Indices::new(); steps.len()];
    let mut waiting = vec![0usize; steps.len()];
    let mut ready = Indices::new();
    let mut readers = Indices::new();
    let mut late = Indices::new();
    for (i, (step, reads_field)) in steps.iter_mut().enumerate() {
        let step = *step;
        let mut inputs = Inputs {
            target,
            arena,
            env: match step {
                Step::Comp(idx) => comps[idx].env,
                Step::Key(idx) => st.dynamic_fields[idx].env,
            },
            local_scopes: 0,
            nested_literal: false,
            reads_field: false,
            producers: &producers,
            dependencies: Indices::new(),
            expressions: SmallVec::new(),
        };
        match step {
            Step::Comp(idx) => {
                let comp = hir.comprehension(comps[idx].comp_id);
                for &clause in hir.clause_list(comp.clauses) {
                    inputs.visit_clause(hir, clause);
                    if matches!(
                        hir.clause(clause),
                        HirClause::For { .. }
                            | HirClause::Let { .. }
                            | HirClause::Try {
                                binding: Some(_),
                                ..
                            }
                    ) {
                        inputs.local_scopes += 1;
                    }
                }
            }
            Step::Key(idx) => inputs.visit_expr(hir, st.dynamic_fields[idx].key_expr),
        }
        // Follow intermediary fields and lets without recursing on reference cycles.
        let mut seen = FxHashSet::default();
        inputs.local_scopes = 0;
        while let Some((env, source)) = inputs.expressions.pop() {
            if seen.insert((env, source)) {
                inputs.env = env;
                match source {
                    Source::Expr(expr) => inputs.visit_expr(hir, expr),
                    Source::Struct(id) => inputs.visit_struct(hir, id),
                }
            }
        }
        *reads_field = inputs.reads_field;
        for writer in inputs.dependencies {
            if writer != i {
                consumers[writer].push(i);
                waiting[i] += 1;
            }
        }
        if is_late(step) {
            late.push(i);
        } else if waiting[i] == 0 {
            if *reads_field && !expands[i] && matches!(step, Step::Comp(_)) {
                readers.push(i);
            } else {
                ready.push(i);
            }
        }
    }
    // Expand independent yields first, including computed labels that the
    // static graph cannot predict. Keep source order within each group.
    ready.extend(readers);
    // Test for absence after ordinary producers. Cyclic groups use
    // fixed-point evaluation.
    let mut cursor = 0;
    loop {
        if cursor == ready.len() {
            if late.is_empty() {
                break;
            }
            ready.extend(late.drain(..).filter(|&i| waiting[i] == 0));
            continue;
        }
        for &consumer in &consumers[ready[cursor]] {
            waiting[consumer] -= 1;
            if waiting[consumer] == 0 && (!is_late(steps[consumer].0) || late.is_empty()) {
                ready.push(consumer);
            }
        }
        cursor += 1;
    }
    ready.extend((0..steps.len()).filter(|&i| waiting[i] != 0));
    ready.into_iter().map(|i| steps[i]).collect()
}

// A write to a.results cannot change a.items. Only rule out a dependency
// when the literal's structure proves the two paths disjoint.
fn affects(hir: &HirArena, field: HirFieldId, selectors: &[LabelId]) -> bool {
    let Some((&next, rest)) = selectors.split_last() else {
        return true;
    };
    hir.field_conjuncts(hir.field(field).conjuncts)
        .iter()
        .any(|c| {
            let HirExpr::Struct { struct_id, .. } = hir.expr(c.value) else {
                return true;
            };
            let st = hir.hir_struct(*struct_id);
            !st.embeddings.is_empty()
                || !st.dynamic_fields.is_empty()
                || !st.comprehensions.is_empty()
                || !st.patterns.is_empty()
                || hir
                    .field_list(st.fields)
                    .iter()
                    .any(|&f| hir.field(f).label == next && affects(hir, f, rest))
        })
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Source {
    Expr(HirExprId),
    Struct(HirStructId),
}

struct Inputs<'a> {
    target: VertexId,
    arena: &'a EvalArena,
    env: EnvId,
    local_scopes: u16,
    nested_literal: bool,
    reads_field: bool,
    producers: &'a Producers,
    dependencies: Indices,
    expressions: SmallVec<[(EnvId, Source); 4]>,
}

impl HirVisitor for Inputs<'_> {
    fn visit_struct(&mut self, hir: &HirArena, id: HirStructId) {
        // A selector can read through a literal such as cfg: {ok: enabled}.
        // Follow its references to enclosing fields, ignoring local bindings.
        let nested = std::mem::replace(&mut self.nested_literal, true);
        self.local_scopes += 1;
        for &f in hir.field_list(hir.hir_struct(id).fields) {
            self.visit_field(hir, f);
        }
        self.local_scopes -= 1;
        self.nested_literal = nested;
    }

    fn visit_expr(&mut self, hir: &HirArena, mut expr: HirExprId) {
        let mut selectors = SmallVec::<[LabelId; 2]>::new();
        while let HirExpr::Selector { base, label, .. } = hir.expr(expr) {
            selectors.push(*label);
            expr = *base;
        }
        let reference = match hir.expr(expr) {
            HirExpr::Ref {
                reference: ResolvedRef::Universe(UniverseSymbol::SelfValue),
                ..
            } => {
                if self.nested_literal {
                    return;
                }
                // An unqualified self (including a let bound to self) can
                // observe any sibling. A selector restricts that dependency.
                let Some(label) = selectors.pop() else {
                    self.reads_field = true;
                    for writers in self.producers.values() {
                        self.dependencies.extend(writers.iter().map(|&(i, _)| i));
                    }
                    return;
                };
                ResolvedRef::Field {
                    depth: self.local_scopes,
                    label,
                }
            }
            HirExpr::Ref { reference, .. } => *reference,
            HirExpr::List { .. } => {
                let nested = std::mem::replace(&mut self.nested_literal, true);
                rscue_hir::walk_expr(self, hir, expr);
                self.nested_literal = nested;
                return;
            }
            HirExpr::Struct { struct_id, .. } => return self.visit_struct(hir, *struct_id),
            HirExpr::Comprehension { .. } => return,
            _ => return rscue_hir::walk_expr(self, hir, expr),
        };
        let (ResolvedRef::Field { depth, .. }
        | ResolvedRef::Let { depth, .. }
        | ResolvedRef::Alias { depth, .. }) = reference
        else {
            return;
        };
        let Some(env) = depth
            .checked_sub(self.local_scopes)
            .and_then(|d| walk_env_depth(self.env, d, self.arena))
        else {
            return;
        };
        let frame = self.arena.env(env);
        if frame.vertex != Some(self.target) {
            return;
        }
        let reference = if let ResolvedRef::Alias { slot, .. } = reference {
            let Some((
                _,
                SlotSource::FieldValue {
                    struct_vertex,
                    label,
                },
            )) = frame.aliases.iter().find(|(id, _)| *id == slot)
            else {
                return;
            };
            if *struct_vertex != self.target {
                return;
            }
            ResolvedRef::Field {
                depth,
                label: *label,
            }
        } else {
            reference
        };
        match reference {
            ResolvedRef::Field { label, .. } => {
                self.reads_field = true;
                if let Some(writers) = self.producers.get(&label) {
                    for &(writer, field) in writers {
                        if affects(hir, field, &selectors) {
                            self.dependencies.push(writer);
                        }
                    }
                }
                if let VertexValue::Struct(st) = &self.arena.vertex(self.target).value
                    && let Some(field) = st.get_field(label)
                {
                    for conjunct in &self.arena.vertex(field.value).conjuncts {
                        let source = match conjunct.source {
                            ConjunctSource::Expr(expr) => Source::Expr(expr),
                            ConjunctSource::Struct(id) => Source::Struct(id),
                            _ => continue,
                        };
                        self.expressions.push((conjunct.env, source));
                    }
                }
            }
            ResolvedRef::Let { slot, .. } => {
                if let Some((_, SlotSource::LetExpr { expr, .. })) =
                    frame.lets.iter().find(|(id, _)| *id == slot)
                {
                    self.expressions.push((env, Source::Expr(*expr)));
                }
            }
            _ => {}
        }
    }
}
