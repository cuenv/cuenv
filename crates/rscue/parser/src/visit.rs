//! Visitor trait and default AST traversal functions for `rscue-parser`.

use crate::ast::{
    AstArena, AttrId, Comment, Comprehension, Decl, DeclId, EllipsisDecl, EmbeddingDecl,
    EmbeddingKind, Expr, ExprId, FallbackClause, FieldId, FieldLabel, FieldLabelKind, File,
    ForClause, Ident, IfClause, ImportDecl, ImportSpec, InterpLit, InterpPart, LetClause, LetDecl,
    ListLit, PackageClause, Selector, Stmt, StmtId, StructLit, TryClause,
};

/// Static-dispatch AST visitor trait with default traversal hooks.
pub trait AstVisitor {
    fn visit_file(&mut self, arena: &AstArena, file: &File) {
        walk_file(self, arena, file);
    }

    fn visit_package(&mut self, arena: &AstArena, pkg: &PackageClause) {
        self.visit_ident(arena, pkg.name);
    }

    fn visit_import_decl(&mut self, arena: &AstArena, decl: &ImportDecl) {
        walk_import_decl(self, arena, decl);
    }

    fn visit_import_spec(&mut self, arena: &AstArena, spec: &ImportSpec) {
        if let Some(alias) = spec.alias {
            self.visit_ident(arena, alias);
        }
    }

    fn visit_decl(&mut self, arena: &AstArena, decl_id: DeclId) {
        walk_decl(self, arena, decl_id);
    }

    fn visit_field(&mut self, arena: &AstArena, field_id: FieldId) {
        walk_field(self, arena, field_id);
    }

    fn visit_field_label(&mut self, arena: &AstArena, label: &FieldLabel) {
        walk_field_label(self, arena, label);
    }

    fn visit_ellipsis_decl(&mut self, arena: &AstArena, decl: &EllipsisDecl) {
        if let Some(ty) = decl.ty {
            self.visit_expr(arena, ty);
        }
    }

    fn visit_let_decl(&mut self, arena: &AstArena, decl: &LetDecl) {
        self.visit_ident(arena, decl.name);
        self.visit_expr(arena, decl.value);
    }

    fn visit_embedding(&mut self, arena: &AstArena, decl: &EmbeddingDecl) {
        walk_embedding(self, arena, decl);
    }

    fn visit_attr(&mut self, _arena: &AstArena, _attr_id: AttrId) {}

    fn visit_comment(&mut self, _arena: &AstArena, _comment: &Comment) {}

    fn visit_comprehension(&mut self, arena: &AstArena, comp: &Comprehension) {
        walk_comprehension(self, arena, comp);
    }

    fn visit_stmt(&mut self, arena: &AstArena, stmt_id: StmtId) {
        walk_stmt(self, arena, stmt_id);
    }

    fn visit_for_clause(&mut self, arena: &AstArena, clause: &ForClause) {
        if let Some(key) = clause.key {
            self.visit_ident(arena, key);
        }
        self.visit_ident(arena, clause.value);
        self.visit_expr(arena, clause.source);
    }

    fn visit_if_clause(&mut self, arena: &AstArena, clause: &IfClause) {
        self.visit_expr(arena, clause.cond);
    }

    fn visit_let_clause(&mut self, arena: &AstArena, clause: &LetClause) {
        self.visit_ident(arena, clause.name);
        self.visit_expr(arena, clause.value);
    }

    fn visit_try_clause(&mut self, arena: &AstArena, clause: &TryClause) {
        if let Some((name, val)) = clause.binding {
            self.visit_ident(arena, name);
            self.visit_expr(arena, val);
        }
    }

    fn visit_fallback_clause(&mut self, arena: &AstArena, clause: &FallbackClause) {
        self.visit_expr(arena, clause.body);
    }

    fn visit_expr(&mut self, arena: &AstArena, expr_id: ExprId) {
        walk_expr(self, arena, expr_id);
    }

    fn visit_ident(&mut self, _arena: &AstArena, _ident: Ident) {}

    fn visit_interp(&mut self, arena: &AstArena, interp: &InterpLit) {
        walk_interp(self, arena, interp);
    }

    fn visit_list(&mut self, arena: &AstArena, list: &ListLit) {
        walk_list(self, arena, list);
    }

    fn visit_struct(&mut self, arena: &AstArena, st: &StructLit) {
        walk_struct(self, arena, st);
    }
}

pub fn walk_file<V: AstVisitor + ?Sized>(visitor: &mut V, arena: &AstArena, file: &File) {
    for &attr_id in arena.attr_list(file.attrs) {
        visitor.visit_attr(arena, attr_id);
    }
    if let Some(pkg) = &file.package {
        visitor.visit_package(arena, pkg);
    }
    for &imp_id in arena.import_decls(file.imports) {
        let imp = arena.import_decl(imp_id);
        visitor.visit_import_decl(arena, imp);
    }
    for &decl_id in arena.decl_list(file.decls) {
        visitor.visit_decl(arena, decl_id);
    }
    for comment in arena.comments(file.comments) {
        visitor.visit_comment(arena, comment);
    }
}

pub fn walk_import_decl<V: AstVisitor + ?Sized>(
    visitor: &mut V,
    arena: &AstArena,
    decl: &ImportDecl,
) {
    for &spec_id in arena.import_specs(decl.specs) {
        let spec = arena.import_spec(spec_id);
        visitor.visit_import_spec(arena, spec);
    }
}

pub fn walk_decl<V: AstVisitor + ?Sized>(visitor: &mut V, arena: &AstArena, decl_id: DeclId) {
    match arena.decl(decl_id) {
        Decl::Field(field_id) => visitor.visit_field(arena, *field_id),
        Decl::Ellipsis(ellipsis) => visitor.visit_ellipsis_decl(arena, ellipsis),
        Decl::Let(let_decl) => visitor.visit_let_decl(arena, let_decl),
        Decl::Embedding(emb) => visitor.visit_embedding(arena, emb),
        Decl::Attr(attr_id) => visitor.visit_attr(arena, *attr_id),
        Decl::Bad(_) => {}
    }
}

pub fn walk_field<V: AstVisitor + ?Sized>(visitor: &mut V, arena: &AstArena, field_id: FieldId) {
    let field = arena.field(field_id);
    for label in arena.field_labels(field.labels) {
        visitor.visit_field_label(arena, label);
    }
    visitor.visit_expr(arena, field.value);
    for &attr_id in arena.attr_list(field.attrs) {
        visitor.visit_attr(arena, attr_id);
    }
}

pub fn walk_field_label<V: AstVisitor + ?Sized>(
    visitor: &mut V,
    arena: &AstArena,
    label: &FieldLabel,
) {
    if let Some(alias) = label.prefix_alias {
        visitor.visit_ident(arena, alias);
    }
    match &label.kind {
        FieldLabelKind::Ident(ident) => visitor.visit_ident(arena, *ident),
        FieldLabelKind::String(_) => {}
        FieldLabelKind::Interpolation(interp) => visitor.visit_interp(arena, interp),
        FieldLabelKind::Dynamic(expr) | FieldLabelKind::Pattern(expr) => {
            visitor.visit_expr(arena, *expr);
        }
    }
    if let Some(postfix) = label.postfix_alias {
        if let Some(k) = postfix.label_alias {
            visitor.visit_ident(arena, k);
        }
        visitor.visit_ident(arena, postfix.value_alias);
    }
}

pub fn walk_embedding<V: AstVisitor + ?Sized>(
    visitor: &mut V,
    arena: &AstArena,
    decl: &EmbeddingDecl,
) {
    match &decl.kind {
        EmbeddingKind::Expr(expr) => visitor.visit_expr(arena, *expr),
        EmbeddingKind::Comprehension(comp) => visitor.visit_comprehension(arena, comp),
    }
}

pub fn walk_comprehension<V: AstVisitor + ?Sized>(
    visitor: &mut V,
    arena: &AstArena,
    comp: &Comprehension,
) {
    for &stmt_id in arena.stmt_list(comp.clauses) {
        visitor.visit_stmt(arena, stmt_id);
    }
    visitor.visit_expr(arena, comp.body);
    if let Some(fallback) = &comp.fallback {
        visitor.visit_fallback_clause(arena, fallback);
    }
}

pub fn walk_stmt<V: AstVisitor + ?Sized>(visitor: &mut V, arena: &AstArena, stmt_id: StmtId) {
    match arena.stmt(stmt_id) {
        Stmt::For(c) => visitor.visit_for_clause(arena, c),
        Stmt::If(c) => visitor.visit_if_clause(arena, c),
        Stmt::Let(c) => visitor.visit_let_clause(arena, c),
        Stmt::Try(c) => visitor.visit_try_clause(arena, c),
    }
}

pub fn walk_interp<V: AstVisitor + ?Sized>(visitor: &mut V, arena: &AstArena, interp: &InterpLit) {
    for part in arena.interp_parts(interp.parts) {
        if let InterpPart::Expr { expr, .. } = part {
            visitor.visit_expr(arena, *expr);
        }
    }
}

pub fn walk_list<V: AstVisitor + ?Sized>(visitor: &mut V, arena: &AstArena, list: &ListLit) {
    for &elem in arena.expr_list(list.elems) {
        visitor.visit_expr(arena, elem);
    }
    if let Some(ellipsis) = &list.ellipsis
        && let Some(ty) = ellipsis.ty
    {
        visitor.visit_expr(arena, ty);
    }
}

pub fn walk_struct<V: AstVisitor + ?Sized>(visitor: &mut V, arena: &AstArena, st: &StructLit) {
    for &decl_id in arena.decl_list(st.decls) {
        visitor.visit_decl(arena, decl_id);
    }
}

pub fn walk_expr<V: AstVisitor + ?Sized>(visitor: &mut V, arena: &AstArena, expr_id: ExprId) {
    match arena.expr(expr_id) {
        Expr::Ident(ident) => visitor.visit_ident(arena, *ident),
        Expr::Bottom(_)
        | Expr::Null(_)
        | Expr::Bool { .. }
        | Expr::Int(_)
        | Expr::Float(_)
        | Expr::String(_)
        | Expr::Bytes(_)
        | Expr::Bad(_) => {}
        Expr::Interpolation(interp) => visitor.visit_interp(arena, interp),
        Expr::List(list) => visitor.visit_list(arena, list),
        Expr::Struct(st) => visitor.visit_struct(arena, st),
        Expr::Comprehension(comp) => visitor.visit_comprehension(arena, comp),
        Expr::Paren { inner, .. } => visitor.visit_expr(arena, *inner),
        Expr::Selector { base, sel, .. } => {
            visitor.visit_expr(arena, *base);
            if let Selector::Ident(ident) = sel {
                visitor.visit_ident(arena, *ident);
            }
        }
        Expr::Index { base, index, .. } => {
            visitor.visit_expr(arena, *base);
            visitor.visit_expr(arena, *index);
        }
        Expr::Slice {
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
        Expr::Call { func, args, .. } => {
            visitor.visit_expr(arena, *func);
            for &arg in arena.expr_list(*args) {
                visitor.visit_expr(arena, arg);
            }
        }
        Expr::Unary { expr, .. } | Expr::Postfix { expr, .. } => {
            visitor.visit_expr(arena, *expr);
        }
        Expr::Binary { lhs, rhs, .. } => {
            visitor.visit_expr(arena, *lhs);
            visitor.visit_expr(arena, *rhs);
        }
        Expr::Alias { name, value, .. } => {
            visitor.visit_ident(arena, *name);
            visitor.visit_expr(arena, *value);
        }
    }
}
