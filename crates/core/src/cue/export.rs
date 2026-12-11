//! Value inspection, validation, projection, and exact-number JSON export over `rscue`.

use super::paths::{ParsedCuePath, PathSelector, ProjectionPath, module_relative};
use rscue_core::{
    BottomKind, InMemorySourceMap, LabelId, SourceFile, SourceMap, Span, ValueKind, ValueView,
};
use rscue_evaluator::{
    ConjunctSource, EnvId, EvalArena, EvalPackageEntry, EvaluatedValue, ResolvedImportEntry,
    SlotSource, StructData, VertexId, VertexValue,
};
use rscue_export::{DynExporter, JsonExporter, JsonOptions};
use rscue_hir::{HirArena, HirBinaryOp, HirExpr, HirExprId, HirStructId, ResolvedRef};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

/// Optional evaluator arena context used to classify invalid `inputs.<n>` operands.
#[derive(Clone, Copy)]
pub struct EvalArenaInfo<'ctx> {
    /// Compiled HIR arena.
    pub hir: &'ctx HirArena,
    /// Evaluated arena.
    pub arena: &'ctx EvalArena,
    /// Root vertex of the evaluated instance.
    pub root_vertex: VertexId,
    /// Registered evaluation packages (for resolving cross-package imports).
    pub packages: &'ctx [EvalPackageEntry],
}

/// Context for formatting CUE errors with module-root-relative file positions.
pub struct ErrorFormatContext<'ctx> {
    /// Source map holding parsed source files.
    pub source_map: &'ctx InMemorySourceMap,
    /// Module root directory used to relativize positions.
    pub module_root: &'ctx Path,
    /// Optional evaluated arena info for classifying invalid input operands.
    pub eval_info: Option<EvalArenaInfo<'ctx>>,
}

/// Format a [`Span`] as `./<rel_file>:<line>:<col>` (or absolute if outside `module_root`).
#[must_use]
pub fn format_span(ctx: &ErrorFormatContext<'_>, span: Span) -> Option<String> {
    if span.is_dummy() {
        return None;
    }
    let file = ctx.source_map.get_file(span.file)?;
    let line_col = file.line_col(span.start);
    let path = Path::new(file.path());
    let display = module_relative(ctx.module_root, path).map_or_else(
        || file.path().to_owned(),
        |rel| {
            if rel == "." {
                ".".to_owned()
            } else {
                format!("./{rel}")
            }
        },
    );
    Some(format!("{display}:{}:{}", line_col.line, line_col.col))
}

/// Format a CUE field segment in error messages, quoting labels that are not bare identifiers.
fn format_path_segment(label: &str) -> String {
    if is_cue_identifier(label) {
        label.to_owned()
    } else {
        serde_json::to_string(label).unwrap_or_else(|_| format!("\"{label}\""))
    }
}

fn is_cue_identifier(label: &str) -> bool {
    let mut chars = label.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_' || first == '#' || first == '$') {
        return false;
    }
    chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '$')
}

fn join_field_path(prefix: &str, label: &str) -> String {
    let segment = format_path_segment(label);
    if prefix.is_empty() {
        segment
    } else {
        format!("{prefix}.{segment}")
    }
}

fn not_allowed_field_text(path: &str, message: &str) -> String {
    if message.is_empty() {
        return "field not allowed".to_owned();
    }
    if let Some(field_name) = message
        .strip_prefix("field '")
        .and_then(|rest| rest.strip_suffix("' not allowed"))
    {
        let segment = format_path_segment(field_name);
        let matches_leaf = path == segment
            || path
                .strip_suffix(&segment)
                .is_some_and(|prefix| prefix.ends_with('.'));
        if matches_leaf {
            return "field not allowed".to_owned();
        }
    }
    message.to_owned()
}

fn convert_bracket_indices(segment: &str) -> Option<String> {
    let mut out = String::with_capacity(segment.len());
    let bytes = segment.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
            if end == start || end >= bytes.len() || bytes[end] != b']' {
                return None;
            }
            if !out.is_empty() && !out.ends_with('.') {
                out.push('.');
            }
            out.push_str(&segment[start..end]);
            i = end + 1;
            if i < bytes.len() && bytes[i] == b'.' {
                out.push('.');
                i += 1;
            }
        } else {
            let ch = segment[i..].chars().next()?;
            if !(ch.is_ascii_alphanumeric() || matches!(ch, '_' | '#' | '$' | '.' | '-')) {
                return None;
            }
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    (!out.is_empty()).then_some(out)
}

fn normalize_lifted_path(path: &str, message: &str) -> (String, String) {
    let mut full_path = path.to_owned();
    let mut rest = message;
    while let Some((head, tail)) = rest.split_once(": ") {
        if head.is_empty() || head.bytes().any(|b| b.is_ascii_whitespace()) {
            break;
        }
        let Some(converted) = convert_bracket_indices(head) else {
            break;
        };
        if full_path.is_empty() {
            full_path = converted;
        } else {
            full_path.push('.');
            full_path.push_str(&converted);
        }
        rest = tail;
    }
    (full_path, rest.to_owned())
}

#[derive(Clone, Copy)]
enum InputNodeKind {
    Task,
    Group,
}

fn format_task_or_group_input_error(
    full_path: &str,
    info: Option<EvalArenaInfo<'_>>,
) -> Option<(String, String)> {
    let eval_info = info?;
    let segments: Vec<&str> = full_path.split('.').collect();
    let inputs_pos = segments.iter().enumerate().find_map(|(idx, seg)| {
        let next = segments.get(idx + 1)?;
        (*seg == "inputs" && !next.is_empty() && next.bytes().all(|b| b.is_ascii_digit()))
            .then_some(idx)
    })?;
    let prefix_segments = &segments[..=inputs_pos + 1];
    let classifier = OperandClassifier(eval_info);
    let target = classifier.lookup_arena_from(eval_info.root_vertex, prefix_segments)?;
    let kind = match target {
        InputTarget::Vertex(elem_vid) => classifier.classify_vertex(elem_vid, 0),
        InputTarget::HirExpr { expr_id, env_id } => classifier.classify_expr(expr_id, env_id, 0),
    }?;
    let input_path = prefix_segments.join(".");
    let message = match kind {
        InputNodeKind::Group => "conflicting values {type:\"group\"} and string".to_owned(),
        InputNodeKind::Task => "conflicting values {command:\"\"} and string".to_owned(),
    };
    Some((input_path, message))
}

enum InputTarget {
    Vertex(VertexId),
    HirExpr { expr_id: HirExprId, env_id: EnvId },
}

struct OperandClassifier<'ctx>(EvalArenaInfo<'ctx>);

impl OperandClassifier<'_> {
    fn lookup_arena_from(&self, current: VertexId, segments: &[&str]) -> Option<InputTarget> {
        if segments.is_empty() {
            return Some(InputTarget::Vertex(current));
        }
        let vertex = self.0.arena.vertex(current);
        if let Some(found) = self.lookup_vertex_value(&vertex.value, segments) {
            return Some(found);
        }
        for conjunct in &vertex.conjuncts {
            let found = match &conjunct.source {
                ConjunctSource::Value(val) => self.lookup_vertex_value(val, segments),
                ConjunctSource::Vertex(target_vid) => self.lookup_arena_from(*target_vid, segments),
                ConjunctSource::Expr(expr_id) => {
                    self.lookup_hir_from(*expr_id, conjunct.env, segments)
                }
                ConjunctSource::Struct(struct_id) => {
                    self.lookup_hir_struct_from(*struct_id, conjunct.env, segments)
                }
            };
            if found.is_some() {
                return found;
            }
        }
        None
    }

    fn lookup_vertex_value(&self, value: &VertexValue, segments: &[&str]) -> Option<InputTarget> {
        let (segment, rest) = segments.split_first()?;
        match value {
            VertexValue::Struct(st) => {
                let slot = st.fields.iter().find(|slot| {
                    slot.label.is_regular()
                        && slot.constraint != rscue_parser::FieldConstraint::Optional
                        && self.0.hir.label(slot.label) == *segment
                })?;
                self.lookup_arena_from(slot.value, rest)
            }
            VertexValue::List(list) => {
                let idx = segment.parse::<usize>().ok()?;
                let elem = *list.elems.get(idx)?;
                self.lookup_arena_from(elem, rest)
            }
            VertexValue::Disjunction(disj) => {
                if let Some(def_vid) = disj.default_vertex
                    && let Some(found) = self.lookup_arena_from(def_vid, segments)
                {
                    return Some(found);
                }
                disj.variants
                    .iter()
                    .find_map(|branch| self.lookup_arena_from(branch.vertex, segments))
            }
            _ => None,
        }
    }

    fn lookup_hir_from(
        &self,
        expr_id: HirExprId,
        env_id: EnvId,
        segments: &[&str],
    ) -> Option<InputTarget> {
        let Some((segment, rest)) = segments.split_first() else {
            return Some(InputTarget::HirExpr { expr_id, env_id });
        };
        match self.0.hir.expr(expr_id) {
            HirExpr::List { elems, .. } => {
                let idx = segment.parse::<usize>().ok()?;
                let elem_expr = *self.0.hir.expr_list(*elems).get(idx)?;
                self.lookup_hir_from(elem_expr, env_id, rest)
            }
            HirExpr::Struct { struct_id, .. } => {
                self.lookup_hir_struct_from(*struct_id, env_id, segments)
            }
            HirExpr::Binary {
                op: HirBinaryOp::And,
                lhs,
                rhs,
                ..
            } => self
                .lookup_hir_from(*lhs, env_id, segments)
                .or_else(|| self.lookup_hir_from(*rhs, env_id, segments)),
            HirExpr::Ref { .. } | HirExpr::Selector { .. } | HirExpr::ValueAlias { .. } => {
                let target_vid = self.resolve_expr_to_vertex(expr_id, env_id, 0)?;
                self.lookup_arena_from(target_vid, segments)
            }
            _ => None,
        }
    }

    fn lookup_hir_struct_from(
        &self,
        struct_id: HirStructId,
        env_id: EnvId,
        segments: &[&str],
    ) -> Option<InputTarget> {
        let (segment, rest) = segments.split_first()?;
        let hir_st = self.0.hir.hir_struct(struct_id);
        for &field_id in self.0.hir.field_list(hir_st.fields) {
            let field = self.0.hir.field(field_id);
            if field.label.is_regular()
                && field.constraint != rscue_parser::FieldConstraint::Optional
                && self.0.hir.label(field.label) == *segment
            {
                for conj in self.0.hir.field_conjuncts(field.conjuncts) {
                    if let Some(found) = self.lookup_hir_from(conj.value, env_id, rest) {
                        return Some(found);
                    }
                }
            }
        }
        for &emb_expr in self.0.hir.expr_list(hir_st.embeddings) {
            if let Some(found) = self.lookup_hir_from(emb_expr, env_id, segments) {
                return Some(found);
            }
        }
        None
    }
    fn classify_vertex(&self, vid: VertexId, depth: usize) -> Option<InputNodeKind> {
        if depth > 16 {
            return None;
        }
        let vertex = self.0.arena.vertex(vid);
        if let Some(kind) = self.classify_vertex_value(&vertex.value, depth) {
            return Some(kind);
        }
        for conjunct in &vertex.conjuncts {
            let found = match &conjunct.source {
                ConjunctSource::Vertex(target_vid) => self.classify_vertex(*target_vid, depth + 1),
                ConjunctSource::Expr(expr_id) => {
                    self.classify_expr(*expr_id, conjunct.env, depth + 1)
                }
                ConjunctSource::Struct(struct_id) => {
                    self.classify_hir_struct(*struct_id, conjunct.env, depth + 1)
                }
                ConjunctSource::Value(val) => self.classify_vertex_value(val, depth + 1),
            };
            if found.is_some() {
                return found;
            }
        }
        None
    }

    fn classify_vertex_value(&self, value: &VertexValue, depth: usize) -> Option<InputNodeKind> {
        if depth > 16 {
            return None;
        }
        match value {
            VertexValue::Struct(st) => self.classify_struct_data(st, depth + 1),
            VertexValue::Disjunction(disj) => disj
                .default_vertex
                .and_then(|vid| self.classify_vertex(vid, depth + 1))
                .or_else(|| {
                    disj.variants
                        .iter()
                        .find_map(|branch| self.classify_vertex(branch.vertex, depth + 1))
                }),
            _ => None,
        }
    }

    fn classify_struct_data(&self, st: &StructData, depth: usize) -> Option<InputNodeKind> {
        if depth > 16 {
            return None;
        }
        let mut has_command_or_script = false;
        let mut ref_kind = None;
        for slot in &st.fields {
            if !slot.label.is_regular()
                || slot.constraint == rscue_parser::FieldConstraint::Optional
            {
                continue;
            }
            let name = self.0.hir.label(slot.label);
            if name == "type" && self.vertex_has_string(slot.value, "group", depth + 1) {
                return Some(InputNodeKind::Group);
            }
            if name == "cuenvRef" {
                let detected = self.classify_cuenv_ref_vertex(slot.value, depth + 1);
                if detected.is_some() {
                    if matches!(detected, Some(InputNodeKind::Group)) {
                        return detected;
                    }
                    ref_kind = detected;
                }
            }
            if name == "command" || name == "script" {
                has_command_or_script = true;
            }
        }
        if has_command_or_script {
            Some(InputNodeKind::Task)
        } else {
            ref_kind
        }
    }

    fn classify_cuenv_ref_vertex(&self, vid: VertexId, depth: usize) -> Option<InputNodeKind> {
        if depth > 16 {
            return None;
        }
        let vertex = self.0.arena.vertex(vid);
        if let VertexValue::Struct(st) = &vertex.value {
            for slot in &st.fields {
                if slot.label.is_regular() && self.0.hir.label(slot.label) == "kind" {
                    if self.vertex_has_string(slot.value, "group", depth + 1) {
                        return Some(InputNodeKind::Group);
                    }
                    if self.vertex_has_string(slot.value, "task", depth + 1) {
                        return Some(InputNodeKind::Task);
                    }
                }
            }
        }
        for conjunct in &vertex.conjuncts {
            if let ConjunctSource::Vertex(target_vid) = &conjunct.source
                && let Some(kind) = self.classify_cuenv_ref_vertex(*target_vid, depth + 1)
            {
                return Some(kind);
            }
        }
        None
    }

    fn vertex_has_string(&self, vid: VertexId, expected: &str, depth: usize) -> bool {
        if depth > 16 {
            return false;
        }
        let vertex = self.0.arena.vertex(vid);
        if let VertexValue::String {
            concrete: Some(val),
            ..
        } = &vertex.value
            && val == expected
        {
            return true;
        }
        vertex
            .conjuncts
            .iter()
            .any(|conjunct| match &conjunct.source {
                ConjunctSource::Value(val) => matches!(
                    val.as_ref(),
                    VertexValue::String {
                        concrete: Some(s),
                        ..
                    } if s == expected
                ),
                ConjunctSource::Vertex(target_vid) => {
                    self.vertex_has_string(*target_vid, expected, depth + 1)
                }
                ConjunctSource::Expr(expr_id) => match self.0.hir.expr(*expr_id) {
                    HirExpr::String { value, .. } => self.0.hir.str(*value) == expected,
                    _ => self
                        .resolve_expr_to_vertex(*expr_id, conjunct.env, depth + 1)
                        .is_some_and(|target| self.vertex_has_string(target, expected, depth + 1)),
                },
                ConjunctSource::Struct(_) => false,
            })
    }

    fn classify_hir_struct(
        &self,
        struct_id: HirStructId,
        env_id: EnvId,
        depth: usize,
    ) -> Option<InputNodeKind> {
        if depth > 16 {
            return None;
        }
        let hir_st = self.0.hir.hir_struct(struct_id);
        let mut has_command_or_script = false;
        for &field_id in self.0.hir.field_list(hir_st.fields) {
            let field = self.0.hir.field(field_id);
            if !field.label.is_regular()
                || field.constraint == rscue_parser::FieldConstraint::Optional
            {
                continue;
            }
            let name = self.0.hir.label(field.label);
            if name == "type"
                && self
                    .0
                    .hir
                    .field_conjuncts(field.conjuncts)
                    .iter()
                    .any(|conj| {
                        matches!(
                            self.0.hir.expr(conj.value),
                            HirExpr::String { value, .. } if self.0.hir.str(*value) == "group"
                        )
                    })
            {
                return Some(InputNodeKind::Group);
            }
            if name == "command" || name == "script" {
                has_command_or_script = true;
            }
        }
        if has_command_or_script {
            return Some(InputNodeKind::Task);
        }
        for &emb_expr in self.0.hir.expr_list(hir_st.embeddings) {
            if let Some(kind) = self.classify_expr(emb_expr, env_id, depth + 1) {
                return Some(kind);
            }
        }
        None
    }

    fn classify_expr(
        &self,
        expr_id: HirExprId,
        env_id: EnvId,
        depth: usize,
    ) -> Option<InputNodeKind> {
        if depth > 16 {
            return None;
        }
        if let Some(target_vid) = self.resolve_expr_to_vertex(expr_id, env_id, depth + 1)
            && let Some(kind) = self.classify_vertex(target_vid, depth + 1)
        {
            return Some(kind);
        }
        match self.0.hir.expr(expr_id) {
            HirExpr::Struct { struct_id, .. } => {
                self.classify_hir_struct(*struct_id, env_id, depth + 1)
            }
            HirExpr::Binary {
                op: HirBinaryOp::And,
                lhs,
                rhs,
                ..
            } => self
                .classify_expr(*lhs, env_id, depth + 1)
                .or_else(|| self.classify_expr(*rhs, env_id, depth + 1)),
            _ => None,
        }
    }

    fn resolve_expr_to_vertex(
        &self,
        expr_id: HirExprId,
        env_id: EnvId,
        depth: usize,
    ) -> Option<VertexId> {
        if depth > 16 {
            return None;
        }
        match self.0.hir.expr(expr_id) {
            HirExpr::Ref { reference, .. } => resolve_ref_to_vertex(self.0, *reference, env_id),
            HirExpr::Selector { base, label, .. } => {
                let base_vid = self.resolve_expr_to_vertex(*base, env_id, depth + 1)?;
                self.select_field_vertex(base_vid, *label, depth + 1)
            }
            HirExpr::ValueAlias { expr, .. } => {
                self.resolve_expr_to_vertex(*expr, env_id, depth + 1)
            }
            _ => None,
        }
    }

    fn select_field_vertex(
        &self,
        base_vid: VertexId,
        label: LabelId,
        depth: usize,
    ) -> Option<VertexId> {
        if depth > 16 {
            return None;
        }
        match &self.0.arena.vertex(base_vid).value {
            VertexValue::Struct(st) => st
                .get_field(label)
                .or_else(|| {
                    let target_name = self.0.hir.label(label);
                    st.fields
                        .iter()
                        .find(|slot| self.0.hir.label(slot.label) == target_name)
                })
                .map(|slot| slot.value),
            VertexValue::Disjunction(disj) => {
                if let Some(def_vid) = disj.default_vertex
                    && let Some(found) = self.select_field_vertex(def_vid, label, depth + 1)
                {
                    return Some(found);
                }
                disj.variants
                    .iter()
                    .find_map(|branch| self.select_field_vertex(branch.vertex, label, depth + 1))
            }
            _ => None,
        }
    }
}

fn resolve_ref_to_vertex(
    info: EvalArenaInfo<'_>,
    reference: ResolvedRef,
    env_id: EnvId,
) -> Option<VertexId> {
    let walk_up = |mut current: EnvId, steps: u16| -> Option<EnvId> {
        for _ in 0..steps {
            current = info.arena.env(current).parent?;
        }
        Some(current)
    };
    let resolve_slot = |source: &SlotSource| -> Option<VertexId> {
        match source {
            SlotSource::Vertex(vid) => Some(*vid),
            SlotSource::LetExpr { cached, .. } => *cached,
            SlotSource::FieldValue {
                struct_vertex,
                label,
            } => {
                let VertexValue::Struct(st) = &info.arena.vertex(*struct_vertex).value else {
                    return None;
                };
                st.get_field(*label).map(|slot| slot.value)
            }
            _ => None,
        }
    };
    match reference {
        ResolvedRef::Field {
            depth: up, label, ..
        } => {
            let target_env = walk_up(env_id, up)?;
            let owner_vid = info.arena.env(target_env).vertex?;
            let VertexValue::Struct(st) = &info.arena.vertex(owner_vid).value else {
                return None;
            };
            st.get_field(label).map(|slot| slot.value)
        }
        ResolvedRef::Let {
            depth: up, slot, ..
        } => {
            let target_env = walk_up(env_id, up)?;
            let (_, source) = info
                .arena
                .env(target_env)
                .lets
                .iter()
                .find(|(s, _)| *s == slot)?;
            resolve_slot(source)
        }
        ResolvedRef::Alias {
            depth: up, slot, ..
        } => {
            let target_env = walk_up(env_id, up)?;
            let (_, source) = info
                .arena
                .env(target_env)
                .aliases
                .iter()
                .find(|(s, _)| *s == slot)?;
            resolve_slot(source)
        }
        ResolvedRef::Import { import_id } => {
            let imp = *info.hir.import_by_raw(import_id);
            let base_path = info.hir.str(imp.import_path);
            let lookup_key = match imp.pkg_qualifier {
                Some(q) => format!("{base_path}:{}", info.hir.str(q)),
                None => base_path.to_owned(),
            };
            let mut cur = env_id;
            loop {
                let frame = info.arena.env(cur);
                if let Some(pkg_idx) = frame.eval_pkg
                    && let Some(pkg) = info.packages.get(pkg_idx)
                    && let Some(entry) = pkg
                        .import_targets
                        .get(&lookup_key)
                        .or_else(|| pkg.import_targets.get(base_path))
                    && let ResolvedImportEntry::Package(target_idx) = entry
                {
                    return info.packages.get(*target_idx).map(|p| p.root_vertex);
                }
                cur = frame.parent?;
            }
        }
        ResolvedRef::Universe(_) => None,
    }
}

/// Collect all hard evaluation errors (`Conflict`, `NotAllowedField`, `UserError`,
/// `StructuralCycle`, `EvalError`) from regular, hidden, and definition fields.
///
/// Incomplete values (`int`, `string`, `BottomKind::Incomplete`, reference cycles) are
/// allowed here and exported as `null` unless validated by `concrete_paths`.
#[must_use]
pub fn collect_hard_errors(value: &EvaluatedValue, ctx: &ErrorFormatContext<'_>) -> Vec<String> {
    let mut collector = HardErrorCollector {
        ctx,
        errors: Vec::new(),
    };
    collector.walk(value, "", 0);
    collector.errors
}

struct HardErrorCollector<'ctx> {
    ctx: &'ctx ErrorFormatContext<'ctx>,
    errors: Vec<String>,
}

impl HardErrorCollector<'_> {
    fn walk(&mut self, value: &dyn ValueView, path: &str, depth: usize) {
        if depth > 64 {
            return;
        }
        match value.kind() {
            ValueKind::Bottom => {
                if let Some(info) = value.bottom_info() {
                    if info.kind.is_incomplete() || info.kind == BottomKind::Cycle {
                        return;
                    }
                    let (full_path, raw_msg) = normalize_lifted_path(path, &info.message);
                    let (final_path, text) = if let Some(override_pair) =
                        format_task_or_group_input_error(&full_path, self.ctx.eval_info)
                    {
                        override_pair
                    } else if info.kind == BottomKind::NotAllowedField {
                        let msg = not_allowed_field_text(&full_path, &raw_msg);
                        (full_path, msg)
                    } else {
                        (full_path, raw_msg)
                    };
                    let mut entry = if final_path.is_empty() {
                        text
                    } else {
                        format!("{final_path}: {text}")
                    };
                    if let Some(pos) = format_span(self.ctx, info.span) {
                        let _ = write!(entry, ":\n    {pos}");
                    }
                    self.errors.push(entry);
                }
            }
            ValueKind::Struct => {
                let len = value.struct_len();
                for index in 0..len {
                    let Some((info, child)) = value.struct_field(index) else {
                        continue;
                    };
                    if info.is_optional {
                        continue;
                    }
                    let child_path = join_field_path(path, &info.label);
                    self.walk(child, &child_path, depth + 1);
                }
            }
            ValueKind::List => {
                let len = value.list_len();
                for index in 0..len {
                    if let Some(elem) = value.list_elem(index) {
                        let child_path = if path.is_empty() {
                            index.to_string()
                        } else {
                            format!("{path}.{index}")
                        };
                        self.walk(elem, &child_path, depth + 1);
                    }
                }
            }
            ValueKind::Disjunction => {
                if let Some(def) = value.default_view() {
                    self.walk(def, path, depth + 1);
                }
            }
            _ => {}
        }
    }
}

/// Look up a [`ParsedCuePath`] on a [`ValueView`], resolving disjunction defaults along the way.
#[must_use]
pub fn lookup_path<'val>(
    root: &'val dyn ValueView,
    selectors: &[PathSelector],
) -> Option<&'val dyn ValueView> {
    let mut current = resolve_default_step(root)?;
    for selector in selectors {
        match selector {
            PathSelector::Field(name) => {
                if current.kind() != ValueKind::Struct {
                    return None;
                }
                let mut found = None;
                for index in 0..current.struct_len() {
                    if let Some((info, child)) = current.struct_field(index)
                        && info.is_exported_data()
                        && info.label == *name
                    {
                        found = Some(child);
                        break;
                    }
                }
                current = resolve_default_step(found?)?;
            }
            PathSelector::Index(idx) => {
                if current.kind() != ValueKind::List {
                    return None;
                }
                let elem = current.list_elem(*idx)?;
                current = resolve_default_step(elem)?;
            }
        }
    }
    Some(current)
}

/// Check if a regular non-optional field path exists in `root`.
#[must_use]
pub fn regular_path_exists(root: &dyn ValueView, labels: &[String]) -> bool {
    let selectors: Vec<PathSelector> = labels
        .iter()
        .map(|label| PathSelector::Field(label.clone()))
        .collect();
    lookup_path(root, &selectors).is_some()
}

/// Validate that every caller-named `concrete_paths` entry exists and is fully concrete and final.
pub fn validate_concrete_paths(
    root: &EvaluatedValue,
    paths: &[ParsedCuePath],
    ctx: &ErrorFormatContext<'_>,
) -> std::result::Result<(), Vec<String>> {
    let mut errors = Vec::new();
    for concrete in paths {
        let Some(field) = lookup_path(root, &concrete.selectors) else {
            errors.push(format!("{}: concrete path does not exist", concrete.text));
            continue;
        };
        let mut validator = ConcreteValidator {
            ctx,
            root_text: &concrete.text,
            errors: Vec::new(),
        };
        validator.validate(field, &concrete.text);
        errors.extend(validator.errors);
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

struct ConcreteValidator<'ctx> {
    ctx: &'ctx ErrorFormatContext<'ctx>,
    root_text: &'ctx str,
    errors: Vec<String>,
}

impl ConcreteValidator<'_> {
    fn validate(&mut self, value: &dyn ValueView, path: &str) {
        match value.kind() {
            ValueKind::Bottom => {
                let message = value.bottom_info().map_or_else(
                    || "_|_".to_owned(),
                    |info| {
                        let text = if info.kind == BottomKind::NotAllowedField {
                            not_allowed_field_text(path, &info.message)
                        } else {
                            info.message.into_owned()
                        };
                        match format_span(self.ctx, info.span) {
                            Some(pos) => format!("{text}:\n    {pos}"),
                            None => text,
                        }
                    },
                );
                self.push_error(path, &message);
            }
            ValueKind::Null => {}
            ValueKind::Bool => {
                if value.as_bool().is_none() {
                    self.push_error(path, "incomplete value bool");
                }
            }
            ValueKind::Int => {
                if value.as_int().is_none() {
                    self.push_error(path, "incomplete value int");
                }
            }
            ValueKind::Float => {
                if value.as_float().is_none() {
                    self.push_error(path, "incomplete value float");
                }
            }
            ValueKind::Number => {
                self.push_error(path, "incomplete value number");
            }
            ValueKind::String => {
                if value.as_str().is_none() {
                    self.push_error(path, "incomplete value string");
                }
            }
            ValueKind::Bytes => {
                if value.as_bytes().is_none() {
                    self.push_error(path, "incomplete value bytes");
                }
            }
            ValueKind::Top => {
                self.push_error(path, "incomplete value _");
            }
            ValueKind::Bound => {
                self.push_error(path, "incomplete value bound");
            }
            ValueKind::Validator => {
                let desc = value
                    .validator()
                    .map_or_else(|| "validator".to_owned(), |v| v.describe());
                self.push_error(path, &format!("incomplete value {desc}"));
            }
            ValueKind::Disjunction => match value.default_view() {
                Some(def) => self.validate(def, path),
                None => self.push_error(path, "incomplete value disjunction"),
            },
            ValueKind::Struct => {
                let len = value.struct_len();
                for index in 0..len {
                    let Some((info, child)) = value.struct_field(index) else {
                        continue;
                    };
                    if info.is_optional || info.is_definition {
                        continue;
                    }
                    let child_path = join_field_path(path, &info.label);
                    if info.is_required {
                        self.push_error(
                            &child_path,
                            &format!("incomplete field {}: required field is missing", info.label),
                        );
                        continue;
                    }
                    if info.is_hidden {
                        // Hidden fields may be incomplete, only check hard bottoms.
                        let mut hard = HardErrorCollector {
                            ctx: self.ctx,
                            errors: Vec::new(),
                        };
                        hard.walk(child, &child_path, 0);
                        for err in hard.errors {
                            self.errors.push(format!("{}: {err}", self.root_text));
                        }
                        continue;
                    }
                    self.validate(child, &child_path);
                }
            }
            ValueKind::List => {
                if value.list_is_open() {
                    self.push_error(path, "incomplete list length");
                    return;
                }
                let len = value.list_len();
                for index in 0..len {
                    if let Some(elem) = value.list_elem(index) {
                        let child_path = if path.is_empty() {
                            index.to_string()
                        } else {
                            format!("{path}.{index}")
                        };
                        self.validate(elem, &child_path);
                    }
                }
            }
        }
    }

    fn push_error(&mut self, path: &str, message: &str) {
        if path == self.root_text {
            self.errors.push(format!("{path}: {message}"));
        } else {
            self.errors
                .push(format!("{}: {path}: {message}", self.root_text));
        }
    }
}

/// Export an evaluated CUE value as compact JSON text with exact numbers and lenient incomplete handling.
#[must_use]
pub fn export_lenient_json(value: &dyn ValueView) -> String {
    JsonExporter::new(JsonOptions::compact().with_lenient(true))
        .export_dyn_to_string(value)
        .unwrap_or_else(|_| "null".to_owned())
}

/// Export only the requested `export_paths` of `value`, preserving nesting and exact numbers.
#[must_use]
pub fn export_projected_json(value: &dyn ValueView, paths: &[ProjectionPath]) -> String {
    let mut ordered: Vec<&ProjectionPath> = paths.iter().collect();
    ordered.sort_by_key(|projection| projection.labels.len());

    let mut tree = ProjectedNode::Object(BTreeMap::new());
    for projection in ordered {
        let selectors: Vec<PathSelector> = projection
            .labels
            .iter()
            .map(|label| PathSelector::Field(label.clone()))
            .collect();
        let Some(field) = lookup_path(value, &selectors) else {
            continue;
        };
        let leaf_json = export_lenient_json(field);
        insert_projected(&mut tree, &projection.labels, leaf_json);
    }

    let mut out = String::new();
    write_projected_node(&tree, &mut out);
    out
}

/// Return the entries of `paths` that exist as regular fields in `value`.
#[must_use]
pub fn present_paths(value: &dyn ValueView, paths: &[ProjectionPath]) -> Vec<String> {
    let mut found = Vec::new();
    for projection in paths {
        if regular_path_exists(value, &projection.labels) {
            found.push(projection.text.clone());
        }
    }
    found
}

/// Export a strictly concrete value (used for `evaluate_cue_file` and `instance_sources_with` fields).
pub fn export_strict_json(
    value: &dyn ValueView,
    ctx: &ErrorFormatContext<'_>,
) -> std::result::Result<String, Vec<String>> {
    let mut validator = ConcreteValidator {
        ctx,
        root_text: "",
        errors: Vec::new(),
    };
    validator.validate(value, "");
    if !validator.errors.is_empty() {
        return Err(validator.errors);
    }
    Ok(export_lenient_json(value))
}

fn resolve_default_step(mut value: &dyn ValueView) -> Option<&dyn ValueView> {
    let mut depth = 0usize;
    while value.kind() == ValueKind::Disjunction {
        depth += 1;
        if depth > 64 {
            return None;
        }
        value = value.default_view()?;
    }
    Some(value)
}

enum ProjectedNode {
    Object(BTreeMap<String, Self>),
    Leaf(String),
}

fn insert_projected(node: &mut ProjectedNode, labels: &[String], leaf_json: String) {
    let Some((first, rest)) = labels.split_first() else {
        return;
    };
    let ProjectedNode::Object(map) = node else {
        return;
    };
    if rest.is_empty() {
        map.entry(first.clone())
            .or_insert(ProjectedNode::Leaf(leaf_json));
        return;
    }
    let child = map
        .entry(first.clone())
        .or_insert_with(|| ProjectedNode::Object(BTreeMap::new()));
    insert_projected(child, rest, leaf_json);
}

fn write_projected_node(node: &ProjectedNode, out: &mut String) {
    match node {
        ProjectedNode::Leaf(raw) => out.push_str(raw),
        ProjectedNode::Object(map) => {
            out.push('{');
            for (index, (key, child)) in map.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                if let Ok(encoded) = serde_json::to_string(key) {
                    out.push_str(&encoded);
                } else {
                    out.push_str("\"\"");
                }
                out.push(':');
                write_projected_node(child, out);
            }
            out.push('}');
        }
    }
}
