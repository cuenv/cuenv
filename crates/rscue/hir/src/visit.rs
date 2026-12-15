//! Static-dispatch visitor trait and default traversal functions for HIR.

use rscue_core::Span;

use crate::hir::{
    HirAliasId, HirArena, HirAttrId, HirBinding, HirClause, HirClauseId, HirComprehensionId,
    HirDecl, HirDeclId, HirDynamicFieldId, HirEllipsisId, HirExpr, HirExprId, HirFieldConjunctId,
    HirFieldId, HirImportId, HirInterpPart, HirLetId, HirModuleId, HirPackageId, HirPatternId,
    HirStructId, ResolvedRef,
};

/// Static-dispatch HIR visitor trait with default traversal hooks.
pub trait HirVisitor {
    /// Visits package.
    fn visit_package(&mut self, arena: &HirArena, pkg_id: HirPackageId) {
        walk_package(self, arena, pkg_id);
    }

    /// Visits module.
    fn visit_module(&mut self, arena: &HirArena, mod_id: HirModuleId) {
        walk_module(self, arena, mod_id);
    }

    /// Visits import.
    fn visit_import(&mut self, _arena: &HirArena, _import_id: HirImportId) {}

    /// Visits struct.
    fn visit_struct(&mut self, arena: &HirArena, struct_id: HirStructId) {
        walk_struct(self, arena, struct_id);
    }

    /// Visits decl.
    fn visit_decl(&mut self, arena: &HirArena, decl_id: HirDeclId) {
        walk_decl(self, arena, decl_id);
    }

    /// Visits field.
    fn visit_field(&mut self, arena: &HirArena, field_id: HirFieldId) {
        walk_field(self, arena, field_id);
    }

    /// Visits field conjunct.
    fn visit_field_conjunct(&mut self, arena: &HirArena, conjunct_id: HirFieldConjunctId) {
        walk_field_conjunct(self, arena, conjunct_id);
    }

    /// Visits dynamic field.
    fn visit_dynamic_field(&mut self, arena: &HirArena, dyn_id: HirDynamicFieldId) {
        walk_dynamic_field(self, arena, dyn_id);
    }

    /// Visits pattern.
    fn visit_pattern(&mut self, arena: &HirArena, pat_id: HirPatternId) {
        walk_pattern(self, arena, pat_id);
    }

    /// Visits ellipsis.
    fn visit_ellipsis(&mut self, arena: &HirArena, ell_id: HirEllipsisId) {
        if let Some(ty) = arena.ellipsis(ell_id).ty {
            self.visit_expr(arena, ty);
        }
    }

    /// Visits let.
    fn visit_let(&mut self, arena: &HirArena, let_id: HirLetId) {
        let l = arena.hir_let(let_id);
        self.visit_binding(arena, l.binding);
        self.visit_expr(arena, l.value);
    }

    /// Visits alias.
    fn visit_alias(&mut self, arena: &HirArena, alias_id: HirAliasId) {
        let a = arena.alias(alias_id);
        self.visit_binding(arena, a.binding);
    }

    /// Visits attr.
    fn visit_attr(&mut self, _arena: &HirArena, _attr_id: HirAttrId) {}

    /// Visits comprehension.
    fn visit_comprehension(&mut self, arena: &HirArena, comp_id: HirComprehensionId) {
        walk_comprehension(self, arena, comp_id);
    }

    /// Visits clause.
    fn visit_clause(&mut self, arena: &HirArena, clause_id: HirClauseId) {
        walk_clause(self, arena, clause_id);
    }

    /// Visits expr.
    fn visit_expr(&mut self, arena: &HirArena, expr_id: HirExprId) {
        walk_expr(self, arena, expr_id);
    }

    /// Visits ref.
    fn visit_ref(&mut self, _arena: &HirArena, _reference: ResolvedRef, _span: Span) {}

    /// Visits binding.
    fn visit_binding(&mut self, _arena: &HirArena, _binding: HirBinding) {}
}

/// Walks package.
pub fn walk_package<V: HirVisitor + ?Sized>(
    visitor: &mut V,
    arena: &HirArena,
    pkg_id: HirPackageId,
) {
    let pkg = arena.package(pkg_id);
    for &attr_id in arena.attr_list(pkg.attrs) {
        visitor.visit_attr(arena, attr_id);
    }
    for &mod_id in arena.module_list(pkg.modules) {
        visitor.visit_module(arena, mod_id);
    }
    visitor.visit_struct(arena, pkg.root_struct);
}

/// Walks module.
pub fn walk_module<V: HirVisitor + ?Sized>(visitor: &mut V, arena: &HirArena, mod_id: HirModuleId) {
    let module = arena.module(mod_id);
    for &attr_id in arena.attr_list(module.attrs) {
        visitor.visit_attr(arena, attr_id);
    }
    for imp_id in module.imports {
        visitor.visit_import(arena, imp_id);
    }
}

/// Walks struct.
pub fn walk_struct<V: HirVisitor + ?Sized>(
    visitor: &mut V,
    arena: &HirArena,
    struct_id: HirStructId,
) {
    let st = arena.hir_struct(struct_id);
    for &attr_id in arena.attr_list(st.attrs) {
        visitor.visit_attr(arena, attr_id);
    }
    for &field_id in arena.field_list(st.fields) {
        visitor.visit_field(arena, field_id);
    }
    for &dyn_id in arena.dynamic_field_list(st.dynamic_fields) {
        visitor.visit_dynamic_field(arena, dyn_id);
    }
    for &pat_id in arena.pattern_list(st.patterns) {
        visitor.visit_pattern(arena, pat_id);
    }
    for &ell_id in arena.ellipsis_list(st.ellipses) {
        visitor.visit_ellipsis(arena, ell_id);
    }
    for &let_id in arena.let_list(st.lets) {
        visitor.visit_let(arena, let_id);
    }
    for &alias_id in arena.alias_list(st.aliases) {
        visitor.visit_alias(arena, alias_id);
    }
    for &emb_id in arena.expr_list(st.embeddings) {
        visitor.visit_expr(arena, emb_id);
    }
    for &comp_id in arena.comprehension_list(st.comprehensions) {
        visitor.visit_comprehension(arena, comp_id);
    }
}

/// Walks decl.
pub fn walk_decl<V: HirVisitor + ?Sized>(visitor: &mut V, arena: &HirArena, decl_id: HirDeclId) {
    match arena.decl(decl_id) {
        HirDecl::Field { field: _, conjunct } => visitor.visit_field_conjunct(arena, *conjunct),
        HirDecl::DynamicField(id) => visitor.visit_dynamic_field(arena, *id),
        HirDecl::Pattern(id) => visitor.visit_pattern(arena, *id),
        HirDecl::Ellipsis(id) => visitor.visit_ellipsis(arena, *id),
        HirDecl::Let(id) => visitor.visit_let(arena, *id),
        HirDecl::Embedding(id) => visitor.visit_expr(arena, *id),
        HirDecl::Comprehension(id) => visitor.visit_comprehension(arena, *id),
        HirDecl::Attr(id) => visitor.visit_attr(arena, *id),
        HirDecl::Bad(_) => {}
    }
}

/// Walks field.
pub fn walk_field<V: HirVisitor + ?Sized>(visitor: &mut V, arena: &HirArena, field_id: HirFieldId) {
    let field = arena.field(field_id);
    for &attr_id in arena.attr_list(field.attrs) {
        visitor.visit_attr(arena, attr_id);
    }
    for conjunct_id in field.conjuncts {
        visitor.visit_field_conjunct(arena, conjunct_id);
    }
}

/// Walks field conjunct.
pub fn walk_field_conjunct<V: HirVisitor + ?Sized>(
    visitor: &mut V,
    arena: &HirArena,
    conjunct_id: HirFieldConjunctId,
) {
    let c = arena.field_conjunct(conjunct_id);
    visitor.visit_expr(arena, c.value);
    for &attr_id in arena.attr_list(c.attrs) {
        visitor.visit_attr(arena, attr_id);
    }
}

/// Walks dynamic field.
pub fn walk_dynamic_field<V: HirVisitor + ?Sized>(
    visitor: &mut V,
    arena: &HirArena,
    dyn_id: HirDynamicFieldId,
) {
    let df = arena.dynamic_field(dyn_id);
    visitor.visit_expr(arena, df.key);
    if let Some(k) = df.key_alias {
        visitor.visit_binding(arena, k);
    }
    if let Some(v) = df.value_alias {
        visitor.visit_binding(arena, v);
    }
    visitor.visit_expr(arena, df.value);
    for &attr_id in arena.attr_list(df.attrs) {
        visitor.visit_attr(arena, attr_id);
    }
}

/// Walks pattern.
pub fn walk_pattern<V: HirVisitor + ?Sized>(
    visitor: &mut V,
    arena: &HirArena,
    pat_id: HirPatternId,
) {
    let pat = arena.pattern(pat_id);
    visitor.visit_expr(arena, pat.pattern);
    if let Some(k) = pat.key_alias {
        visitor.visit_binding(arena, k);
    }
    if let Some(v) = pat.value_alias {
        visitor.visit_binding(arena, v);
    }
    visitor.visit_expr(arena, pat.value);
    for &attr_id in arena.attr_list(pat.attrs) {
        visitor.visit_attr(arena, attr_id);
    }
}

/// Walks comprehension.
pub fn walk_comprehension<V: HirVisitor + ?Sized>(
    visitor: &mut V,
    arena: &HirArena,
    comp_id: HirComprehensionId,
) {
    let comp = arena.comprehension(comp_id);
    for &clause_id in arena.clause_list(comp.clauses) {
        visitor.visit_clause(arena, clause_id);
    }
    visitor.visit_expr(arena, comp.body);
    if let Some(fb) = &comp.fallback {
        visitor.visit_expr(arena, fb.body);
    }
}

/// Walks clause.
pub fn walk_clause<V: HirVisitor + ?Sized>(
    visitor: &mut V,
    arena: &HirArena,
    clause_id: HirClauseId,
) {
    match arena.clause(clause_id) {
        HirClause::For {
            key, value, source, ..
        } => {
            visitor.visit_expr(arena, *source);
            if let Some(k) = key {
                visitor.visit_binding(arena, *k);
            }
            visitor.visit_binding(arena, *value);
        }
        HirClause::If { cond, .. } => {
            visitor.visit_expr(arena, *cond);
        }
        HirClause::Let { binding, value, .. } => {
            visitor.visit_expr(arena, *value);
            visitor.visit_binding(arena, *binding);
        }
        HirClause::Try { binding, value, .. } => {
            if let Some(val) = value {
                visitor.visit_expr(arena, *val);
            }
            if let Some(b) = binding {
                visitor.visit_binding(arena, *b);
            }
        }
    }
}

/// Walks expr.
pub fn walk_expr<V: HirVisitor + ?Sized>(visitor: &mut V, arena: &HirArena, expr_id: HirExprId) {
    match arena.expr(expr_id) {
        HirExpr::Ref { reference, span } => visitor.visit_ref(arena, *reference, *span),
        HirExpr::Unresolved { .. }
        | HirExpr::Bottom(_)
        | HirExpr::Null(_)
        | HirExpr::Bool { .. }
        | HirExpr::Int { .. }
        | HirExpr::Float { .. }
        | HirExpr::String { .. }
        | HirExpr::Bytes { .. }
        | HirExpr::Error(_) => {}
        HirExpr::Interpolate { parts, .. } => {
            for part in arena.interp_parts(*parts) {
                if let HirInterpPart::Expr { expr, .. } = part {
                    visitor.visit_expr(arena, *expr);
                }
            }
        }
        HirExpr::List {
            elems, ellipsis, ..
        } => {
            for &elem in arena.expr_list(*elems) {
                visitor.visit_expr(arena, elem);
            }
            if let Some(ell) = ellipsis
                && let Some(ty) = ell.ty
            {
                visitor.visit_expr(arena, ty);
            }
        }
        HirExpr::Struct { struct_id, .. } => visitor.visit_struct(arena, *struct_id),
        HirExpr::Comprehension { comp_id, .. } => visitor.visit_comprehension(arena, *comp_id),
        HirExpr::Selector { base, .. }
        | HirExpr::Unary { expr: base, .. }
        | HirExpr::Bound { expr: base, .. }
        | HirExpr::PostfixOpen { expr: base, .. }
        | HirExpr::PostfixOptional { expr: base, .. } => visitor.visit_expr(arena, *base),
        HirExpr::ValueAlias { alias, expr, .. } => {
            visitor.visit_binding(arena, *alias);
            visitor.visit_expr(arena, *expr);
        }
        HirExpr::Index { base, index, .. } => {
            visitor.visit_expr(arena, *base);
            visitor.visit_expr(arena, *index);
        }
        HirExpr::Slice {
            base, low, high, ..
        } => {
            visitor.visit_expr(arena, *base);
            if let Some(l) = low {
                visitor.visit_expr(arena, *l);
            }
            if let Some(h) = high {
                visitor.visit_expr(arena, *h);
            }
        }
        HirExpr::Call { func, args, .. } => {
            visitor.visit_expr(arena, *func);
            for &arg in arena.expr_list(*args) {
                visitor.visit_expr(arena, arg);
            }
        }
        HirExpr::Binary { lhs, rhs, .. } => {
            visitor.visit_expr(arena, *lhs);
            visitor.visit_expr(arena, *rhs);
        }
        HirExpr::Disjunction { arms, .. } => {
            for arm in arena.disjunction_arms(*arms) {
                visitor.visit_expr(arena, arm.expr);
            }
        }
    }
}
