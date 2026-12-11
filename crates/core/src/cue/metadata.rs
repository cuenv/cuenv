//! Source location metadata (`with_meta`) and reference path extraction (`with_references`).

use super::paths::{make_meta_key, module_relative, relative_slash_path};
use super::types::FieldMeta;
use rscue_core::{InMemorySourceMap, Interner, SourceFile, SourceMap, Span, Spanned};
use rscue_evaluator::{
    Conjunct, ConjunctSource, EnvId, EvalArena, SlotSource, VertexId, VertexValue,
};
use rscue_hir::{HirArena, HirBinaryOp, HirExpr, HirExprId, ResolvedRef};
use rscue_parser::ast::{
    AstArena, Decl, EmbeddingKind, Expr, ExprId, FieldId, FieldLabelKind, File, Selector,
};
use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::HashMap;
use std::path::Path;

/// Inputs for extracting field metadata and reference paths from an evaluated instance.
pub struct MetaExtractionContext<'ctx> {
    /// Module root directory used to relativize filenames.
    pub module_root: &'ctx Path,
    /// Directory of the evaluated instance.
    pub instance_dir: &'ctx Path,
    /// Instance key in `ModuleResult` (e.g. `"."`, `"apps/api"`, `"apps/api:cuenv"`).
    pub instance_key: &'ctx str,
    /// Source map holding all loaded files.
    pub source_map: &'ctx InMemorySourceMap,
    /// Parsed AST files belonging to this instance (in load order).
    pub parsed_files: &'ctx [(&'ctx File, &'ctx AstArena)],
    /// Compiled HIR arena.
    pub hir: &'ctx HirArena,
    /// Evaluated arena after `eval_package`.
    pub arena: &'ctx EvalArena,
    /// Evaluated root vertex of the instance.
    pub root_vertex: VertexId,
}

/// Extract caller field binding locations (`directory`, `filename`, `line`) from AST files.
#[must_use]
pub fn extract_field_meta(ctx: &MetaExtractionContext<'_>) -> HashMap<String, FieldMeta> {
    let mut positions = HashMap::new();
    let dir = relative_slash_path(ctx.module_root, ctx.instance_dir);

    for &(file, arena) in ctx.parsed_files {
        let Some(source_file) = ctx.source_map.get_file(file.file_id) else {
            continue;
        };
        let rel_path = relative_filename(ctx.module_root, source_file.path());
        let mut walker = AstFieldMetaWalker {
            arena,
            source_file,
            rel_path: &rel_path,
            dir: &dir,
            instance_key: ctx.instance_key,
            positions: &mut positions,
        };
        for &decl_id in arena.decl_list(file.decls) {
            match arena.decl(decl_id) {
                Decl::Field(field_id) => walker.walk_field(*field_id, ""),
                Decl::Embedding(emb) => {
                    if let EmbeddingKind::Expr(expr_id) = emb.kind {
                        walker.walk_expr(expr_id, "");
                    }
                }
                _ => {}
            }
        }
    }

    positions
}

struct AstFieldMetaWalker<'walk> {
    arena: &'walk AstArena,
    source_file: &'walk dyn SourceFile,
    rel_path: &'walk str,
    dir: &'walk str,
    instance_key: &'walk str,
    positions: &'walk mut HashMap<String, FieldMeta>,
}

impl AstFieldMetaWalker<'_> {
    fn walk_field(&mut self, field_id: FieldId, prefix: &str) {
        let field = self.arena.field(field_id);
        let labels = self.arena.field_labels(field.labels);
        let mut current_path = prefix.to_owned();
        for label in labels {
            let Some(name) = label_to_name(&label.kind, self.arena) else {
                return;
            };
            if current_path.is_empty() {
                current_path = name;
            } else {
                current_path.push('.');
                current_path.push_str(&name);
            }
            let line =
                usize::try_from(self.source_file.line_col(label.span.start).line).unwrap_or(1);
            let meta_key = make_meta_key(self.instance_key, &current_path);
            self.positions.insert(
                meta_key,
                FieldMeta {
                    directory: self.dir.to_owned(),
                    filename: self.rel_path.to_owned(),
                    line,
                    ..FieldMeta::default()
                },
            );
        }
        self.walk_expr(field.value, &current_path);
    }

    fn walk_expr(&mut self, expr_id: ExprId, field_path: &str) {
        match self.arena.expr(expr_id) {
            Expr::Struct(st) => {
                for &decl_id in self.arena.decl_list(st.decls) {
                    match self.arena.decl(decl_id) {
                        Decl::Field(child_id) => self.walk_field(*child_id, field_path),
                        Decl::Embedding(emb) => {
                            if let EmbeddingKind::Expr(inner) = emb.kind {
                                self.walk_expr(inner, field_path);
                            }
                        }
                        _ => {}
                    }
                }
            }
            Expr::List(list) => {
                for (index, &elem) in self.arena.expr_list(list.elems).iter().enumerate() {
                    let index_path = format!("{field_path}[{index}]");
                    self.walk_expr(elem, &index_path);
                }
            }
            Expr::Binary { lhs, rhs, .. } => {
                self.walk_expr(*lhs, field_path);
                self.walk_expr(*rhs, field_path);
            }
            Expr::Unary { expr, .. } => {
                self.walk_expr(*expr, field_path);
            }
            Expr::Paren { inner, .. } => {
                self.walk_expr(*inner, field_path);
            }
            _ => {}
        }
    }
}

/// Extract definition source positions (`definition_directory`, `definition_filename`,
/// `definition_line`) by walking evaluated vertices in `ctx.arena`.
#[must_use]
pub fn extract_value_definition_meta(
    ctx: &MetaExtractionContext<'_>,
) -> HashMap<String, FieldMeta> {
    let mut positions = HashMap::new();
    let mut visited = FxHashSet::default();
    let mut collector = ValueDefCollector {
        ctx,
        positions: &mut positions,
        visited: &mut visited,
    };
    collector.walk(ctx.root_vertex, "");
    positions
}

struct ValueDefCollector<'ctx> {
    ctx: &'ctx MetaExtractionContext<'ctx>,
    positions: &'ctx mut HashMap<String, FieldMeta>,
    visited: &'ctx mut FxHashSet<(VertexId, String)>,
}

impl ValueDefCollector<'_> {
    fn walk(&mut self, vid: VertexId, field_path: &str) {
        if !self.visited.insert((vid, field_path.to_owned())) {
            return;
        }
        let vertex = self.ctx.arena.vertex(vid);
        if vertex.value.is_bottom() {
            return;
        }
        if !field_path.is_empty()
            && let Some(meta) = self.definition_meta_for_vertex(vid)
        {
            let key = make_meta_key(self.ctx.instance_key, field_path);
            self.positions.insert(key, meta);
        }
        match &vertex.value {
            VertexValue::Struct(st) => {
                for slot in &st.fields {
                    if !slot.label.is_regular()
                        || slot.constraint == rscue_parser::FieldConstraint::Optional
                    {
                        continue;
                    }
                    let label = self.ctx.hir.label(slot.label);
                    if label.starts_with('_') {
                        continue;
                    }
                    let child_path = if field_path.is_empty() {
                        label.to_owned()
                    } else {
                        format!("{field_path}.{label}")
                    };
                    self.walk(slot.value, &child_path);
                }
            }
            VertexValue::List(list) => {
                for (index, &elem_vid) in list.elems.iter().enumerate() {
                    let child_path = format!("{field_path}[{index}]");
                    self.walk(elem_vid, &child_path);
                }
            }
            VertexValue::Disjunction(disj) => {
                if let Some(def_vid) = disj.default_vertex {
                    self.walk(def_vid, field_path);
                }
            }
            _ => {}
        }
    }

    fn definition_meta_for_vertex(&self, vid: VertexId) -> Option<FieldMeta> {
        let span = self.origin_span(vid, 0)?;
        span_to_definition_meta(self.ctx, span)
    }

    fn origin_span(&self, vid: VertexId, depth: usize) -> Option<Span> {
        if depth > 16 {
            return None;
        }
        if let Some(span) = self.concrete_origin_span(vid, 0) {
            return Some(span);
        }
        let vertex = self.ctx.arena.vertex(vid);
        // Fall back to non-concrete HIR expression/struct spans and finally conjunct/vertex spans.
        for conjunct in &vertex.conjuncts {
            if let ConjunctSource::Vertex(target_vid) = conjunct.source
                && let Some(span) = self.origin_span(target_vid, depth + 1)
            {
                return Some(span);
            }
        }
        for conjunct in &vertex.conjuncts {
            if let ConjunctSource::Expr(expr_id) = conjunct.source {
                let expr = self.ctx.hir.expr(expr_id);
                if !matches!(expr, HirExpr::Ref { .. } | HirExpr::Selector { .. }) {
                    let span = expr.span();
                    if !span.is_dummy() {
                        return Some(span);
                    }
                }
            } else if let ConjunctSource::Struct(struct_id) = conjunct.source {
                let span = self.ctx.hir.hir_struct(struct_id).span;
                if !span.is_dummy() {
                    return Some(span);
                }
            }
        }
        for conjunct in &vertex.conjuncts {
            if let ConjunctSource::Expr(expr_id) = conjunct.source {
                let span = self.ctx.hir.expr(expr_id).span();
                if !span.is_dummy() {
                    return Some(span);
                }
            }
            if !conjunct.span.is_dummy() {
                return Some(conjunct.span);
            }
        }
        (!vertex.span.is_dummy()).then_some(vertex.span)
    }

    fn concrete_origin_span(&self, vid: VertexId, depth: usize) -> Option<Span> {
        if depth > 16 {
            return None;
        }
        let vertex = self.ctx.arena.vertex(vid);
        for conjunct in &vertex.conjuncts {
            let span = match &conjunct.source {
                ConjunctSource::Vertex(target_vid) => {
                    self.concrete_origin_span(*target_vid, depth + 1)
                }
                ConjunctSource::Expr(expr_id) => {
                    self.hir_expr_concrete_span(*expr_id, conjunct.env, depth + 1)
                }
                ConjunctSource::Struct(struct_id) => {
                    let span = self.ctx.hir.hir_struct(*struct_id).span;
                    (!span.is_dummy()).then_some(span)
                }
                ConjunctSource::Value(_) => None,
            };
            if span.is_some() {
                return span;
            }
        }
        None
    }

    fn hir_expr_concrete_span(
        &self,
        expr_id: HirExprId,
        env_id: EnvId,
        depth: usize,
    ) -> Option<Span> {
        if depth > 16 {
            return None;
        }
        match self.ctx.hir.expr(expr_id) {
            HirExpr::Ref { reference, .. } => {
                self.resolved_ref_concrete_span(*reference, env_id, depth + 1)
            }
            HirExpr::Selector { base, label, .. } => {
                let base_vid = self.hir_expr_target_vertex(*base, env_id, depth + 1)?;
                let VertexValue::Struct(st) = &self.ctx.arena.vertex(base_vid).value else {
                    return None;
                };
                let slot = st.get_field(*label)?;
                self.concrete_origin_span(slot.value, depth + 1)
            }
            HirExpr::ValueAlias { expr, .. } => {
                self.hir_expr_concrete_span(*expr, env_id, depth + 1)
            }
            HirExpr::Binary {
                op: HirBinaryOp::And,
                lhs,
                rhs,
                ..
            } => self
                .hir_expr_concrete_span(*lhs, env_id, depth + 1)
                .or_else(|| self.hir_expr_concrete_span(*rhs, env_id, depth + 1)),
            expr @ (HirExpr::Null(_)
            | HirExpr::Bool { .. }
            | HirExpr::Int { .. }
            | HirExpr::Float { .. }
            | HirExpr::String { .. }
            | HirExpr::Bytes { .. }
            | HirExpr::Interpolate { .. }
            | HirExpr::List { .. }
            | HirExpr::Struct { .. }) => {
                let span = expr.span();
                (!span.is_dummy()).then_some(span)
            }
            _ => None,
        }
    }

    fn resolved_ref_concrete_span(
        &self,
        reference: ResolvedRef,
        env_id: EnvId,
        depth: usize,
    ) -> Option<Span> {
        if depth > 16 {
            return None;
        }
        match reference {
            ResolvedRef::Field {
                depth: up, label, ..
            } => {
                let target_env = walk_env_up(self.ctx.arena, env_id, up)?;
                let owner_vid = self.ctx.arena.env(target_env).vertex?;
                let VertexValue::Struct(st) = &self.ctx.arena.vertex(owner_vid).value else {
                    return None;
                };
                let slot = st.get_field(label)?;
                self.concrete_origin_span(slot.value, depth + 1)
            }
            ResolvedRef::Let {
                depth: up, slot, ..
            } => {
                let target_env = walk_env_up(self.ctx.arena, env_id, up)?;
                let (_, source) = self
                    .ctx
                    .arena
                    .env(target_env)
                    .lets
                    .iter()
                    .find(|(s, _)| *s == slot)?;
                self.slot_source_concrete_span(source, target_env, depth + 1)
            }
            ResolvedRef::Alias {
                depth: up, slot, ..
            } => {
                let target_env = walk_env_up(self.ctx.arena, env_id, up)?;
                let (_, source) = self
                    .ctx
                    .arena
                    .env(target_env)
                    .aliases
                    .iter()
                    .find(|(s, _)| *s == slot)?;
                self.slot_source_concrete_span(source, target_env, depth + 1)
            }
            ResolvedRef::Import { .. } | ResolvedRef::Universe(_) => None,
        }
    }

    fn slot_source_concrete_span(
        &self,
        source: &SlotSource,
        env_id: EnvId,
        depth: usize,
    ) -> Option<Span> {
        if depth > 16 {
            return None;
        }
        match source {
            SlotSource::LetExpr { expr, cached, .. } => self
                .hir_expr_concrete_span(*expr, env_id, depth + 1)
                .or_else(|| cached.and_then(|vid| self.concrete_origin_span(vid, depth + 1))),
            SlotSource::Vertex(vid) => self.concrete_origin_span(*vid, depth + 1),
            SlotSource::FieldValue {
                struct_vertex,
                label,
            } => {
                let VertexValue::Struct(st) = &self.ctx.arena.vertex(*struct_vertex).value else {
                    return None;
                };
                let slot = st.get_field(*label)?;
                self.concrete_origin_span(slot.value, depth + 1)
            }
            _ => None,
        }
    }

    fn hir_expr_target_vertex(
        &self,
        expr_id: HirExprId,
        env_id: EnvId,
        depth: usize,
    ) -> Option<VertexId> {
        if depth > 16 {
            return None;
        }
        match self.ctx.hir.expr(expr_id) {
            HirExpr::Ref { reference, .. } => {
                self.resolved_ref_target_vertex(*reference, env_id, depth + 1)
            }
            HirExpr::Selector { base, label, .. } => {
                let base_vid = self.hir_expr_target_vertex(*base, env_id, depth + 1)?;
                let VertexValue::Struct(st) = &self.ctx.arena.vertex(base_vid).value else {
                    return None;
                };
                st.get_field(*label).map(|slot| slot.value)
            }
            HirExpr::ValueAlias { expr, .. } => {
                self.hir_expr_target_vertex(*expr, env_id, depth + 1)
            }
            _ => None,
        }
    }

    fn resolved_ref_target_vertex(
        &self,
        reference: ResolvedRef,
        env_id: EnvId,
        depth: usize,
    ) -> Option<VertexId> {
        if depth > 16 {
            return None;
        }
        match reference {
            ResolvedRef::Field {
                depth: up, label, ..
            } => {
                let target_env = walk_env_up(self.ctx.arena, env_id, up)?;
                let owner_vid = self.ctx.arena.env(target_env).vertex?;
                let VertexValue::Struct(st) = &self.ctx.arena.vertex(owner_vid).value else {
                    return None;
                };
                st.get_field(label).map(|slot| slot.value)
            }
            ResolvedRef::Let {
                depth: up, slot, ..
            } => {
                let target_env = walk_env_up(self.ctx.arena, env_id, up)?;
                let (_, source) = self
                    .ctx
                    .arena
                    .env(target_env)
                    .lets
                    .iter()
                    .find(|(s, _)| *s == slot)?;
                self.slot_source_target_vertex(source)
            }
            ResolvedRef::Alias {
                depth: up, slot, ..
            } => {
                let target_env = walk_env_up(self.ctx.arena, env_id, up)?;
                let (_, source) = self
                    .ctx
                    .arena
                    .env(target_env)
                    .aliases
                    .iter()
                    .find(|(s, _)| *s == slot)?;
                self.slot_source_target_vertex(source)
            }
            ResolvedRef::Import { .. } | ResolvedRef::Universe(_) => None,
        }
    }

    fn slot_source_target_vertex(&self, source: &SlotSource) -> Option<VertexId> {
        match source {
            SlotSource::Vertex(vid) => Some(*vid),
            SlotSource::LetExpr { cached, .. } => *cached,
            SlotSource::FieldValue {
                struct_vertex,
                label,
            } => {
                let VertexValue::Struct(st) = &self.ctx.arena.vertex(*struct_vertex).value else {
                    return None;
                };
                st.get_field(*label).map(|slot| slot.value)
            }
            _ => None,
        }
    }
}

fn span_to_definition_meta(ctx: &MetaExtractionContext<'_>, span: Span) -> Option<FieldMeta> {
    let source_file = ctx.source_map.get_file(span.file)?;
    let rel_path = relative_filename(ctx.module_root, source_file.path());
    let dir = Path::new(&rel_path).parent().map_or_else(
        || ".".to_owned(),
        |p| {
            let s = p.to_string_lossy().replace('\\', "/");
            if s.is_empty() { ".".to_owned() } else { s }
        },
    );
    let line = usize::try_from(source_file.line_col(span.start).line).unwrap_or(1);
    Some(FieldMeta {
        definition_directory: dir,
        definition_filename: rel_path,
        definition_line: line,
        ..FieldMeta::default()
    })
}

/// Extract reference paths (`meta[key].reference`) by walking evaluated vertices
/// (resolving through `let` bindings, aliases, hidden fields, and definitions)
/// and falling back to AST reference extraction.
#[must_use]
pub fn extract_references(ctx: &MetaExtractionContext<'_>) -> HashMap<String, String> {
    let mut refs: HashMap<String, String> = HashMap::new();

    // First build a map of every VertexId -> canonical path inside this instance,
    // so references resolved via EvalArena/EnvFrame map back to canonical paths.
    let mut vertex_paths: FxHashMap<VertexId, String> = FxHashMap::default();
    let mut indexer = VertexPathIndexer {
        ctx,
        out: &mut vertex_paths,
    };
    indexer.index(ctx.root_vertex, "");

    // Walk evaluated vertices to extract canonical reference paths from conjuncts.
    let mut walker = EvalRefWalker {
        ctx,
        vertex_paths: &vertex_paths,
        refs: &mut refs,
        visited: FxHashSet::default(),
    };
    walker.visit(ctx.root_vertex, "");

    // AST fallback for any references not resolved from evaluated conjuncts.
    let ast_refs = extract_references_from_ast(ctx);
    for (key, value) in ast_refs {
        refs.entry(key).or_insert(value);
    }

    refs.retain(|_, value| !value.is_empty());
    refs
}

struct VertexPathIndexer<'ctx> {
    ctx: &'ctx MetaExtractionContext<'ctx>,
    out: &'ctx mut FxHashMap<VertexId, String>,
}

impl VertexPathIndexer<'_> {
    fn index(&mut self, vid: VertexId, field_path: &str) {
        if !field_path.is_empty() && self.out.contains_key(&vid) {
            return;
        }
        if !field_path.is_empty() {
            self.out.insert(vid, field_path.to_owned());
        }
        let vertex = self.ctx.arena.vertex(vid);
        match &vertex.value {
            VertexValue::Struct(st) => {
                for slot in &st.fields {
                    if slot.constraint == rscue_parser::FieldConstraint::Optional
                        || slot.label.is_definition()
                    {
                        continue;
                    }
                    let label = self.ctx.hir.label(slot.label);
                    let child_path = if field_path.is_empty() {
                        label.to_owned()
                    } else {
                        format!("{field_path}.{label}")
                    };
                    self.index(slot.value, &child_path);
                }
            }
            VertexValue::List(list) => {
                for (index, &elem_vid) in list.elems.iter().enumerate() {
                    let child_path = format!("{field_path}[{index}]");
                    self.index(elem_vid, &child_path);
                }
            }
            VertexValue::Disjunction(disj) => {
                if let Some(def_vid) = disj.default_vertex {
                    self.index(def_vid, field_path);
                }
            }
            _ => {}
        }
    }
}

struct EvalRefWalker<'ctx> {
    ctx: &'ctx MetaExtractionContext<'ctx>,
    vertex_paths: &'ctx FxHashMap<VertexId, String>,
    refs: &'ctx mut HashMap<String, String>,
    visited: FxHashSet<(VertexId, String)>,
}

impl EvalRefWalker<'_> {
    fn visit(&mut self, vid: VertexId, field_path: &str) {
        if !self.visited.insert((vid, field_path.to_owned())) {
            return;
        }
        let vertex = self.ctx.arena.vertex(vid);
        if vertex.value.is_bottom() {
            return;
        }

        if !field_path.is_empty()
            && let Some(ref_path) = self.vertex_reference(vid)
        {
            let key = make_meta_key(self.ctx.instance_key, field_path);
            self.refs.insert(key, ref_path);
        }

        match &vertex.value {
            VertexValue::Struct(st) => {
                for slot in &st.fields {
                    if !slot.label.is_regular()
                        || slot.constraint == rscue_parser::FieldConstraint::Optional
                    {
                        continue;
                    }
                    let label = self.ctx.hir.label(slot.label);
                    if label.starts_with('_') {
                        continue;
                    }
                    let child_path = if field_path.is_empty() {
                        label.to_owned()
                    } else {
                        format!("{field_path}.{label}")
                    };
                    self.visit(slot.value, &child_path);
                }
            }
            VertexValue::List(list) => {
                for (index, &elem_vid) in list.elems.iter().enumerate() {
                    let child_path = format!("{field_path}[{index}]");
                    self.visit(elem_vid, &child_path);
                }
            }
            VertexValue::Disjunction(disj) => {
                if let Some(def_vid) = disj.default_vertex {
                    self.visit(def_vid, field_path);
                }
            }
            _ => {}
        }
    }

    fn vertex_reference(&self, vid: VertexId) -> Option<String> {
        let vertex = self.ctx.arena.vertex(vid);
        let mut found: Option<String> = None;
        for conjunct in &vertex.conjuncts {
            let candidate = self.conjunct_reference(conjunct, 0);
            let Some(candidate) = candidate else {
                continue;
            };
            if candidate.is_empty() || names_definition(&candidate) {
                continue;
            }
            if let Some(ref existing) = found {
                if existing != &candidate {
                    // Ambiguous: multiple distinct value references conjoined.
                    return Some(String::new());
                }
            } else {
                found = Some(candidate);
            }
        }
        found
    }

    fn conjunct_reference(&self, conjunct: &Conjunct, depth: usize) -> Option<String> {
        if depth > 16 {
            return None;
        }
        match &conjunct.source {
            ConjunctSource::Expr(expr_id) => {
                self.hir_expr_reference(*expr_id, conjunct.env, depth + 1)
            }
            ConjunctSource::Vertex(target_vid) => {
                if let Some(path) = self.vertex_paths.get(target_vid)
                    && !names_definition(path)
                {
                    return Some(path.clone());
                }
                let target = self.ctx.arena.vertex(*target_vid);
                for sub in &target.conjuncts {
                    if let Some(found) = self.conjunct_reference(sub, depth + 1) {
                        return Some(found);
                    }
                }
                None
            }
            ConjunctSource::Struct(_) | ConjunctSource::Value(_) => None,
        }
    }

    fn hir_expr_reference(
        &self,
        expr_id: HirExprId,
        env_id: EnvId,
        depth: usize,
    ) -> Option<String> {
        if depth > 16 {
            return None;
        }
        match self.ctx.hir.expr(expr_id) {
            HirExpr::Ref { reference, .. } => self.resolved_ref_path(*reference, env_id, depth + 1),
            HirExpr::Selector { base, label, .. } => {
                let sel_name = self.ctx.hir.label(*label);
                if sel_name.starts_with('#') {
                    return None;
                }
                let base_path = self.hir_expr_reference(*base, env_id, depth + 1)?;
                if base_path.is_empty() {
                    Some(sel_name.to_owned())
                } else {
                    Some(format!("{base_path}.{sel_name}"))
                }
            }
            HirExpr::Binary {
                op: HirBinaryOp::And,
                lhs,
                rhs,
                ..
            } => {
                let left = self.hir_expr_reference(*lhs, env_id, depth + 1);
                let right = self.hir_expr_reference(*rhs, env_id, depth + 1);
                match (left, right) {
                    (Some(l), None) => Some(l),
                    (None, Some(r)) => Some(r),
                    (Some(l), Some(r)) if l == r => Some(l),
                    _ => None,
                }
            }
            HirExpr::ValueAlias { expr, .. } => self.hir_expr_reference(*expr, env_id, depth + 1),
            _ => None,
        }
    }

    fn resolved_ref_path(
        &self,
        reference: ResolvedRef,
        env_id: EnvId,
        depth: usize,
    ) -> Option<String> {
        if depth > 16 {
            return None;
        }
        match reference {
            ResolvedRef::Field {
                depth: up, label, ..
            } => {
                let name = self.ctx.hir.label(label);
                if name.starts_with('#') {
                    return None;
                }
                let target_env = walk_env_up(self.ctx.arena, env_id, up)?;
                let owner_vid = self.ctx.arena.env(target_env).vertex?;
                // Follow hidden alias fields (`_t: tasks`, `_tasks: tasks`) to what they alias.
                if name.starts_with('_')
                    && let VertexValue::Struct(st) = &self.ctx.arena.vertex(owner_vid).value
                    && let Some(slot) = st.get_field(label)
                    && let Some(aliased) = self.vertex_reference(slot.value)
                    && !aliased.is_empty()
                {
                    return Some(aliased);
                }
                if let Some(owner_path) = self.vertex_paths.get(&owner_vid)
                    && !owner_path.is_empty()
                {
                    return Some(format!("{owner_path}.{name}"));
                }
                Some(name.to_owned())
            }
            ResolvedRef::Let {
                depth: up, slot, ..
            } => {
                let target_env = walk_env_up(self.ctx.arena, env_id, up)?;
                let frame = self.ctx.arena.env(target_env);
                let (_, source) = frame.lets.iter().find(|(s, _)| *s == slot)?;
                self.slot_source_path(source, target_env, depth + 1)
            }
            ResolvedRef::Alias {
                depth: up, slot, ..
            } => {
                let target_env = walk_env_up(self.ctx.arena, env_id, up)?;
                let frame = self.ctx.arena.env(target_env);
                let (_, source) = frame.aliases.iter().find(|(s, _)| *s == slot)?;
                self.slot_source_path(source, target_env, depth + 1)
            }
            ResolvedRef::Import { .. } | ResolvedRef::Universe(_) => None,
        }
    }

    fn slot_source_path(&self, source: &SlotSource, env_id: EnvId, depth: usize) -> Option<String> {
        if depth > 16 {
            return None;
        }
        match source {
            SlotSource::LetExpr { expr, cached, .. } => {
                if let Some(resolved) = self.hir_expr_reference(*expr, env_id, depth + 1) {
                    return Some(resolved);
                }
                cached.and_then(|vid| self.vertex_paths.get(&vid).cloned())
            }
            SlotSource::Vertex(vid) => {
                if let Some(path) = self.vertex_paths.get(vid) {
                    return Some(path.clone());
                }
                self.vertex_reference(*vid)
            }
            SlotSource::FieldValue {
                struct_vertex,
                label,
            } => {
                let name = self.ctx.hir.label(*label);
                if let Some(owner_path) = self.vertex_paths.get(struct_vertex)
                    && !owner_path.is_empty()
                {
                    return Some(format!("{owner_path}.{name}"));
                }
                Some(name.to_owned())
            }
            _ => None,
        }
    }
}

fn walk_env_up(arena: &EvalArena, mut env_id: EnvId, steps: u16) -> Option<EnvId> {
    for _ in 0..steps {
        env_id = arena.env(env_id).parent?;
    }
    Some(env_id)
}

/// AST-level fallback reference extraction mirroring Go's `extractReferencesFromAST`.
fn extract_references_from_ast(ctx: &MetaExtractionContext<'_>) -> HashMap<String, String> {
    let mut refs = HashMap::new();
    for &(file, arena) in ctx.parsed_files {
        let mut collector = ScopeBindingCollector {
            arena,
            let_map: FxHashMap::default(),
            hidden_map: FxHashMap::default(),
        };
        collector.collect_file(file);

        let mut walker = AstRefWalker {
            arena,
            instance_key: ctx.instance_key,
            let_map: &collector.let_map,
            hidden_map: &collector.hidden_map,
            refs: &mut refs,
        };
        for &decl_id in arena.decl_list(file.decls) {
            match arena.decl(decl_id) {
                Decl::Field(field_id) => walker.walk_field(*field_id, ""),
                Decl::Embedding(emb) => {
                    if let EmbeddingKind::Expr(expr_id) = emb.kind {
                        walker.walk_expr(expr_id, "");
                    }
                }
                _ => {}
            }
        }
    }
    refs
}

struct ScopeBindingCollector<'arena> {
    arena: &'arena AstArena,
    let_map: FxHashMap<String, ExprId>,
    hidden_map: FxHashMap<String, ExprId>,
}

impl ScopeBindingCollector<'_> {
    fn collect_file(&mut self, file: &File) {
        for &decl_id in self.arena.decl_list(file.decls) {
            self.collect_decl(decl_id);
        }
    }

    fn collect_decl(&mut self, decl_id: rscue_parser::ast::DeclId) {
        match self.arena.decl(decl_id) {
            Decl::Let(let_decl) => {
                let name = self
                    .arena
                    .interner()
                    .resolve_str(let_decl.name.name)
                    .to_owned();
                self.let_map.insert(name, let_decl.value);
            }
            Decl::Field(field_id) => {
                let field = self.arena.field(*field_id);
                let labels = self.arena.field_labels(field.labels);
                if labels.len() == 1
                    && let Some(name) = label_to_name(&labels[0].kind, self.arena)
                    && name.starts_with('_')
                {
                    self.hidden_map.insert(name, field.value);
                }
                if let Expr::Struct(st) = self.arena.expr(field.value) {
                    for &child in self.arena.decl_list(st.decls) {
                        self.collect_decl(child);
                    }
                }
            }
            Decl::Embedding(emb) => {
                if let EmbeddingKind::Expr(expr_id) = emb.kind {
                    self.collect_expr(expr_id);
                }
            }
            _ => {}
        }
    }

    fn collect_expr(&mut self, expr_id: ExprId) {
        match self.arena.expr(expr_id) {
            Expr::Struct(st) => {
                for &child in self.arena.decl_list(st.decls) {
                    self.collect_decl(child);
                }
            }
            Expr::Binary { lhs, rhs, .. } => {
                self.collect_expr(*lhs);
                self.collect_expr(*rhs);
            }
            Expr::Paren { inner, .. } => {
                self.collect_expr(*inner);
            }
            _ => {}
        }
    }
}

struct AstRefWalker<'walk> {
    arena: &'walk AstArena,
    instance_key: &'walk str,
    let_map: &'walk FxHashMap<String, ExprId>,
    hidden_map: &'walk FxHashMap<String, ExprId>,
    refs: &'walk mut HashMap<String, String>,
}

impl AstRefWalker<'_> {
    fn walk_field(&mut self, field_id: FieldId, prefix: &str) {
        let field = self.arena.field(field_id);
        let labels = self.arena.field_labels(field.labels);
        let mut current = prefix.to_owned();
        for label in labels {
            let Some(name) = label_to_name(&label.kind, self.arena) else {
                return;
            };
            if current.is_empty() {
                current = name;
            } else {
                current.push('.');
                current.push_str(&name);
            }
        }
        self.walk_expr(field.value, &current);
    }

    fn walk_expr(&mut self, expr_id: ExprId, field_path: &str) {
        match self.arena.expr(expr_id) {
            Expr::List(list) => {
                for (index, &elem) in self.arena.expr_list(list.elems).iter().enumerate() {
                    let index_path = format!("{field_path}[{index}]");
                    if let Some(ref_path) = self.resolve_ast_ref(elem, 0) {
                        let key = make_meta_key(self.instance_key, &index_path);
                        self.refs.insert(key, ref_path);
                    }
                    self.walk_expr(elem, &index_path);
                }
            }
            Expr::Struct(st) => {
                for &decl_id in self.arena.decl_list(st.decls) {
                    if let Decl::Field(child_id) = self.arena.decl(decl_id) {
                        self.walk_field(*child_id, field_path);
                    }
                }
            }
            Expr::Binary { lhs, rhs, .. } => {
                self.walk_expr(*lhs, field_path);
                self.walk_expr(*rhs, field_path);
            }
            Expr::Unary { expr, .. } => {
                self.walk_expr(*expr, field_path);
            }
            Expr::Paren { inner, .. } => {
                self.walk_expr(*inner, field_path);
            }
            Expr::Call { args, .. } => {
                for (index, &arg) in self.arena.expr_list(*args).iter().enumerate() {
                    let arg_path = format!("{field_path}.arg{index}");
                    self.walk_expr(arg, &arg_path);
                }
            }
            Expr::Ident(_) => {
                if !field_path.is_empty()
                    && let Some(ref_path) = self.resolve_ast_ref(expr_id, 0)
                {
                    let key = make_meta_key(self.instance_key, field_path);
                    self.refs.insert(key, ref_path);
                }
            }
            Expr::Selector { base, .. } => {
                if !field_path.is_empty()
                    && let Some(ref_path) = self.resolve_ast_ref(expr_id, 0)
                {
                    let key = make_meta_key(self.instance_key, field_path);
                    self.refs.insert(key, ref_path);
                }
                // Recurse into complex selector bases such as `(#Template & { dependsOn: [build] }).output`.
                if matches!(
                    self.arena.expr(*base),
                    Expr::Paren { .. }
                        | Expr::Binary { .. }
                        | Expr::Struct(_)
                        | Expr::List(_)
                        | Expr::Call { .. }
                        | Expr::Unary { .. }
                        | Expr::Index { .. }
                        | Expr::Slice { .. }
                ) {
                    self.walk_expr(*base, field_path);
                }
            }
            Expr::Index { base, index, .. } => {
                self.walk_expr(*base, field_path);
                self.walk_expr(*index, field_path);
            }
            Expr::Slice {
                base, low, high, ..
            } => {
                self.walk_expr(*base, field_path);
                if let Some(low_expr) = low {
                    self.walk_expr(*low_expr, field_path);
                }
                if let Some(high_expr) = high {
                    self.walk_expr(*high_expr, field_path);
                }
            }
            _ => {}
        }
    }

    fn resolve_ast_ref(&self, expr_id: ExprId, depth: usize) -> Option<String> {
        if depth > 16 {
            return None;
        }
        match self.arena.expr(expr_id) {
            Expr::Ident(ident) => {
                let name = self.arena.interner().resolve_str(ident.name);
                if is_builtin_type(name) || name.starts_with('#') {
                    return None;
                }
                if let Some(&target) = self.let_map.get(name)
                    && let Some(resolved) = self.resolve_ast_ref(target, depth + 1)
                {
                    return Some(resolved);
                }
                if name.starts_with('_')
                    && let Some(&target) = self.hidden_map.get(name)
                    && let Some(resolved) = self.resolve_ast_ref(target, depth + 1)
                {
                    return Some(resolved);
                }
                Some(name.to_owned())
            }
            Expr::Selector { base, sel, .. } => {
                let seg = selector_label_name(sel, self.arena);
                if seg.starts_with('#') {
                    return None;
                }
                let base_ref = self.resolve_ast_ref(*base, depth + 1)?;
                let full = format!("{base_ref}.{seg}");
                (!names_definition(&full)).then_some(full)
            }
            Expr::Paren { inner, .. } => self.resolve_ast_ref(*inner, depth + 1),
            _ => None,
        }
    }
}

fn label_to_name(label: &FieldLabelKind, arena: &AstArena) -> Option<String> {
    match label {
        FieldLabelKind::Ident(ident) => Some(arena.interner().resolve_str(ident.name).to_owned()),
        FieldLabelKind::String(lit) => Some(arena.interner().resolve_str(lit.value).to_owned()),
        _ => None,
    }
}

fn selector_label_name(label: &Selector, arena: &AstArena) -> String {
    match label {
        Selector::Ident(ident) => arena.interner().resolve_str(ident.name).to_owned(),
        Selector::String(lit) => arena.interner().resolve_str(lit.value).to_owned(),
    }
}

fn relative_filename(module_root: &Path, filename: &str) -> String {
    let path = Path::new(filename);
    if let Some(rel) = module_relative(module_root, path)
        && rel != "."
    {
        return rel;
    }
    path.file_name().map_or_else(
        || filename.to_owned(),
        |name| name.to_string_lossy().into_owned(),
    )
}

fn names_definition(path: &str) -> bool {
    path.rsplit('.')
        .next()
        .is_some_and(|segment| segment.starts_with('#'))
}

fn is_builtin_type(name: &str) -> bool {
    matches!(
        name,
        "string"
            | "bytes"
            | "bool"
            | "int"
            | "int8"
            | "int16"
            | "int32"
            | "int64"
            | "uint"
            | "uint8"
            | "uint16"
            | "uint32"
            | "uint64"
            | "float"
            | "float32"
            | "float64"
            | "number"
            | "null"
            | "_"
            | "_|_"
            | "true"
            | "false"
    )
}
