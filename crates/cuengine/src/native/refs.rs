//! The fields a field refers to, read from the syntax of an instance's files.
//!
//! A reference names the field it reaches rather than the alias it went
//! through: `let _t = tasks` and `_t.deploy` is `tasks.deploy`.

use std::collections::HashMap;

use rscue_parser::ast::{
    AstArena, BinaryOp, Decl, EmbeddingKind, Expr, ExprId, FieldId, FieldLabelKind, File,
    InterpPart, Stmt,
};

use super::meta::{label_name, selector_name};

/// How many aliases a reference is followed through, so a cycle of aliases
/// cannot loop.
const MAX_ALIAS_DEPTH: usize = 16;

/// What an identifier names.
#[derive(Clone, Debug)]
enum Binding {
    /// A `let` binding to this expression.
    Let(ExprId),
    /// A label alias, naming the field it labels.
    Alias(String),
    /// A field of an enclosing struct: its value when it has a single label.
    Field { value: Option<ExprId> },
    /// An imported package.
    Import,
    /// Anything else that shadows a name: a comprehension variable, a value
    /// alias.
    Other,
}

/// Resolves every identifier of a file to what it names.
struct Resolver<'a> {
    arena: &'a AstArena,
    scopes: Vec<Scope>,
    bound: HashMap<ExprId, Binding>,
    /// Every identifier and selector of the file.
    named: Vec<ExprId>,
}

struct Scope {
    names: HashMap<String, Binding>,
}

impl<'a> Resolver<'a> {
    fn resolve(arena: &'a AstArena, file: &File) -> (HashMap<ExprId, Binding>, Vec<ExprId>) {
        let mut resolver = Self {
            arena,
            scopes: Vec::new(),
            bound: HashMap::new(),
            named: Vec::new(),
        };
        let mut names = HashMap::new();
        for &import in arena.import_decls(file.imports) {
            let declaration = arena.import_decl(import);
            for &spec in arena.import_specs(declaration.specs) {
                let spec = arena.import_spec(spec);
                let name = match spec.alias {
                    Some(alias) => arena.str(alias.name).to_owned(),
                    None => import_name(
                        arena.str(spec.path),
                        spec.pkg_qualifier.map(|q| arena.str(q)),
                    ),
                };
                names.insert(name, Binding::Import);
            }
        }
        resolver.scopes.push(Scope { names });
        resolver.declare(arena.decl_list(file.decls));
        for &decl in arena.decl_list(file.decls) {
            resolver.decl(decl);
        }
        (resolver.bound, resolver.named)
    }

    fn lookup(&self, name: &str) -> Option<&Binding> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| scope.names.get(name))
    }

    fn insert(&mut self, name: String, binding: Binding) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.names.entry(name).or_insert(binding);
        }
    }

    /// Declares what the declarations of one struct bind.
    fn declare(&mut self, decls: &[rscue_parser::ast::DeclId]) {
        for &decl in decls {
            match self.arena.decl(decl).clone() {
                Decl::Let(binding) => {
                    self.insert(
                        self.arena.str(binding.name.name).to_owned(),
                        Binding::Let(binding.value),
                    );
                }
                Decl::Field(field) => self.declare_field(field),
                _ => {}
            }
        }
    }

    fn declare_field(&mut self, id: FieldId) {
        let field = self.arena.field(id);
        let labels = self.arena.field_labels(field.labels);
        let value = field.value;
        let Some(first) = labels.first() else {
            return;
        };
        let name = label_name(self.arena, first);
        if matches!(
            first.kind,
            FieldLabelKind::Ident(_) | FieldLabelKind::String(_)
        ) && !name.is_empty()
        {
            let single = labels.len() == 1;
            self.insert(
                name.clone(),
                Binding::Field {
                    value: single.then_some(value),
                },
            );
        }
        if let Some(alias) = first.prefix_alias {
            self.insert(
                self.arena.str(alias.name).to_owned(),
                Binding::Alias(name.clone()),
            );
        }
        if let Some(alias) = first.postfix_alias {
            self.insert(
                self.arena.str(alias.value_alias.name).to_owned(),
                Binding::Alias(name),
            );
            if let Some(key) = alias.label_alias {
                self.insert(self.arena.str(key.name).to_owned(), Binding::Other);
            }
        }
    }

    fn decl(&mut self, id: rscue_parser::ast::DeclId) {
        match self.arena.decl(id).clone() {
            Decl::Field(field) => self.field(field),
            Decl::Let(binding) => self.expr(binding.value),
            Decl::Embedding(embedding) => match embedding.kind {
                EmbeddingKind::Expr(expr) => self.expr(expr),
                EmbeddingKind::Comprehension(comprehension) => self.comprehension(
                    comprehension.clauses,
                    comprehension.body,
                    comprehension.fallback.map(|fallback| fallback.body),
                ),
            },
            Decl::Ellipsis(ellipsis) => {
                if let Some(ty) = ellipsis.ty {
                    self.expr(ty);
                }
            }
            Decl::Attr(_) | Decl::Bad(_) => {}
        }
    }

    /// Resolves a field: its labels may hold expressions and its value sees
    /// the names of the labels after the first.
    fn field(&mut self, id: FieldId) {
        let field = self.arena.field(id).clone();
        let labels = self.arena.field_labels(field.labels).to_vec();
        let mut pushed = 0;
        for (index, label) in labels.iter().enumerate() {
            match label.kind {
                FieldLabelKind::Dynamic(expr) | FieldLabelKind::Pattern(expr) => self.expr(expr),
                FieldLabelKind::Interpolation(literal) => self.interpolation(literal.parts),
                FieldLabelKind::Ident(_) | FieldLabelKind::String(_) => {}
            }
            if index + 1 < labels.len() {
                let mut names = HashMap::new();
                if let Some(next) = labels.get(index + 1) {
                    let next_name = label_name(self.arena, next);
                    if !next_name.is_empty() {
                        names.insert(
                            next_name,
                            Binding::Field {
                                value: (index + 2 == labels.len()).then_some(field.value),
                            },
                        );
                    }
                }
                self.scopes.push(Scope { names });
                pushed += 1;
            }
        }
        // The value of a field sits in the scope of the field's path; names
        // the field declares through its postfix aliases are visible in it.
        self.scopes.push(Scope {
            names: HashMap::new(),
        });
        pushed += 1;
        if let Some(label) = labels.first()
            && let Some(alias) = label.postfix_alias
        {
            let name = label_name(self.arena, label);
            self.insert(
                self.arena.str(alias.value_alias.name).to_owned(),
                Binding::Alias(name),
            );
        }
        self.expr(field.value);
        for _ in 0..pushed {
            self.scopes.pop();
        }
    }

    fn interpolation(&mut self, parts: rscue_core::IdxRange<rscue_parser::ast::InterpPartId>) {
        for part in self.arena.interp_parts(parts).to_vec() {
            if let InterpPart::Expr { expr, .. } = part {
                self.expr(expr);
            }
        }
    }

    fn comprehension(
        &mut self,
        clauses: rscue_core::IdxRange<rscue_parser::ast::StmtItemId>,
        body: ExprId,
        fallback: Option<ExprId>,
    ) {
        self.scopes.push(Scope {
            names: HashMap::new(),
        });
        for &clause in self.arena.stmt_list(clauses) {
            match self.arena.stmt(clause).clone() {
                Stmt::For(clause) => {
                    self.expr(clause.source);
                    if let Some(key) = clause.key {
                        self.insert_here(self.arena.str(key.name).to_owned(), Binding::Other);
                    }
                    self.insert_here(self.arena.str(clause.value.name).to_owned(), Binding::Other);
                }
                Stmt::If(clause) => self.expr(clause.cond),
                Stmt::Let(clause) => {
                    self.expr(clause.value);
                    self.insert_here(
                        self.arena.str(clause.name.name).to_owned(),
                        Binding::Let(clause.value),
                    );
                }
                Stmt::Try(clause) => {
                    if let Some((name, value)) = clause.binding {
                        self.expr(value);
                        self.insert_here(self.arena.str(name.name).to_owned(), Binding::Other);
                    }
                }
            }
        }
        self.expr(body);
        self.scopes.pop();
        if let Some(fallback) = fallback {
            self.expr(fallback);
        }
    }

    /// Binds a name in the innermost scope, shadowing an outer one.
    fn insert_here(&mut self, name: String, binding: Binding) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.names.insert(name, binding);
        }
    }

    fn expr(&mut self, id: ExprId) {
        match self.arena.expr(id).clone() {
            Expr::Ident(ident) => {
                self.named.push(id);
                let name = self.arena.str(ident.name);
                if let Some(binding) = self.lookup(name).cloned() {
                    self.bound.insert(id, binding);
                }
            }
            Expr::Struct(literal) => {
                let decls = self.arena.decl_list(literal.decls).to_vec();
                self.scopes.push(Scope {
                    names: HashMap::new(),
                });
                self.declare(&decls);
                for decl in decls {
                    self.decl(decl);
                }
                self.scopes.pop();
            }
            Expr::List(list) => {
                for &element in &self.arena.expr_list(list.elems).to_vec() {
                    self.expr(element);
                }
                if let Some(ellipsis) = list.ellipsis
                    && let Some(ty) = ellipsis.ty
                {
                    self.expr(ty);
                }
            }
            Expr::Interpolation(literal) => self.interpolation(literal.parts),
            Expr::Comprehension(comprehension) => self.comprehension(
                comprehension.clauses,
                comprehension.body,
                comprehension.fallback.map(|fallback| fallback.body),
            ),
            Expr::Paren { inner, .. } => self.expr(inner),
            Expr::Selector { base, .. } => {
                self.named.push(id);
                self.expr(base);
            }
            Expr::Index { base, index, .. } => {
                self.expr(base);
                self.expr(index);
            }
            Expr::Slice {
                base, low, high, ..
            } => {
                self.expr(base);
                for part in [low, high].into_iter().flatten() {
                    self.expr(part);
                }
            }
            Expr::Call { func, args, .. } => {
                self.expr(func);
                for &argument in &self.arena.expr_list(args).to_vec() {
                    self.expr(argument);
                }
            }
            Expr::Unary { expr, .. } | Expr::Postfix { expr, .. } => self.expr(expr),
            Expr::Binary { lhs, rhs, .. } => {
                self.expr(lhs);
                self.expr(rhs);
            }
            Expr::Alias { name, value, .. } => {
                self.scopes.push(Scope {
                    names: HashMap::new(),
                });
                self.insert_here(self.arena.str(name.name).to_owned(), Binding::Other);
                self.expr(value);
                self.scopes.pop();
            }
            _ => {}
        }
    }
}

/// The name an import binds: its alias, else the last element of the path or
/// the qualifier after a `:`.
fn import_name(path: &str, qualifier: Option<&str>) -> String {
    qualifier.map_or_else(
        || path.rsplit('/').next().unwrap_or(path).to_owned(),
        str::to_owned,
    )
}

/// The references of one file.
pub(super) struct FileReferences<'a> {
    arena: &'a AstArena,
    bound: HashMap<ExprId, Binding>,
}

/// The references an instance declares, keyed like the meta map.
pub(super) struct References {
    /// The instance the references belong to.
    instance: String,
    /// What the source declares at each key: a reference path, or empty for a
    /// value that cannot be one.
    pub declarations: HashMap<String, String>,
    /// Keys declared inconsistently.
    conflicting: std::collections::HashSet<String>,
    /// References found anywhere in the syntax.
    pub found: HashMap<String, String>,
    /// The path each identifier or selector names, by where it is written.
    pub sites: HashMap<(rscue_core::FileId, u32, u32), String>,
}

impl References {
    /// An empty set of references for the instance with key `instance`.
    pub(super) fn new(instance: &str) -> Self {
        Self {
            instance: instance.to_owned(),
            declarations: HashMap::new(),
            conflicting: std::collections::HashSet::new(),
            found: HashMap::new(),
            sites: HashMap::new(),
        }
    }

    /// The key of the field at `path` in this instance.
    fn key(&self, path: &str) -> String {
        meta_key(&self.instance, path)
    }

    /// The reference at every key: what the source declares, and what the
    /// syntax shows where the declaration says nothing.
    pub(super) fn merged(&self) -> HashMap<String, String> {
        let mut merged: HashMap<String, String> = self
            .declarations
            .iter()
            .filter(|(_, reference)| !reference.is_empty())
            .map(|(key, reference)| (key.clone(), reference.clone()))
            .collect();
        for (key, reference) in &self.found {
            merged
                .entry(key.clone())
                .or_insert_with(|| reference.clone());
        }
        merged
    }

    /// Records that the source declares `reference` at `key`.
    fn record(&mut self, key: String, reference: String) {
        if self.conflicting.contains(&key) {
            return;
        }
        let existing = self.declarations.get(&key);
        if existing.is_none_or(|existing| *existing == reference) {
            self.declarations.insert(key, reference);
            return;
        }
        self.conflict(key);
    }

    /// Records that what the source declares at `key` cannot be known.
    fn conflict(&mut self, key: String) {
        if self.conflicting.contains(&key) {
            return;
        }
        self.declarations.remove(&key);
        self.conflicting.insert(key);
    }
}

impl<'a> FileReferences<'a> {
    /// Reads the references of one parsed file into `references`.
    pub(super) fn collect(arena: &'a AstArena, file: &File, references: &mut References) {
        let (bound, named) = Resolver::resolve(arena, file);
        let reader = Self { arena, bound };
        for id in named {
            let reference = if let Expr::Ident(_) = arena.expr(id) {
                reader.reference_expr_path(id, MAX_ALIAS_DEPTH)
            } else {
                let path = reader.selector_path(id, MAX_ALIAS_DEPTH);
                if names_definition(&path) {
                    String::new()
                } else {
                    path
                }
            };
            if !reference.is_empty() {
                let span = rscue_core::Spanned::span(arena.expr(id));
                references
                    .sites
                    .insert((span.file, span.start, span.end), reference);
            }
        }
        for &decl in arena.decl_list(file.decls) {
            match arena.decl(decl) {
                Decl::Field(field) => {
                    let labels = arena.field_labels(arena.field(*field).labels);
                    let value = arena.field(*field).value;
                    let mut path = String::new();
                    for (index, label) in labels.iter().enumerate() {
                        path = join(&path, &label_name(arena, label));
                        if index + 1 < labels.len() {
                            references.record(references.key(&path), String::new());
                        }
                    }
                    reader.declare(value, &path, references);
                    reader.found(value, &path, references);
                }
                Decl::Embedding(embedding) => {
                    if let EmbeddingKind::Expr(expr) = &embedding.kind {
                        reader.walk_declared(*expr, "", references);
                        reader.found(*expr, "", references);
                    }
                }
                _ => {}
            }
        }
    }

    /// What a bare identifier names, following aliases.
    fn ident_path(&self, id: ExprId, depth: usize) -> String {
        let Expr::Ident(ident) = self.arena.expr(id) else {
            return String::new();
        };
        let name = self.arena.str(ident.name);
        if depth == 0 {
            return name.to_owned();
        }
        match self.bound.get(&id) {
            Some(Binding::Let(expr)) => {
                let path = self.reference_expr_path(*expr, depth - 1);
                if path.is_empty() {
                    name.to_owned()
                } else {
                    path
                }
            }
            Some(Binding::Alias(label)) => label.clone(),
            Some(Binding::Field { value }) => {
                if name.starts_with('_')
                    && let Some(value) = value
                    && matches!(
                        self.arena.expr(*value),
                        Expr::Ident(_) | Expr::Selector { .. } | Expr::Paren { .. }
                    )
                {
                    let path = self.reference_expr_path(*value, depth - 1);
                    if !path.is_empty() {
                        return path;
                    }
                }
                name.to_owned()
            }
            _ => name.to_owned(),
        }
    }

    fn reference_expr_path(&self, id: ExprId, depth: usize) -> String {
        match self.arena.expr(id) {
            Expr::Ident(ident) => {
                let name = self.arena.str(ident.name);
                if is_builtin_type(name) || name.starts_with('#') {
                    String::new()
                } else {
                    self.ident_path(id, depth)
                }
            }
            Expr::Selector { base, .. } | Expr::Index { base, .. } => {
                if matches!(
                    self.arena.expr(*base),
                    Expr::Ident(_) | Expr::Selector { .. } | Expr::Index { .. }
                ) {
                    self.selector_path(id, depth)
                } else {
                    String::new()
                }
            }
            Expr::Paren { inner, .. } => self.reference_expr_path(*inner, depth),
            _ => String::new(),
        }
    }

    /// The dotted path a selector chain names.
    fn selector_path(&self, id: ExprId, depth: usize) -> String {
        let mut parts: Vec<String> = Vec::new();
        let mut current = Some(id);
        while let Some(expression) = current {
            match self.arena.expr(expression) {
                Expr::Ident(_) => {
                    let root = self.ident_path(expression, depth);
                    if !root.is_empty() {
                        parts.extend(root.split('.').rev().map(str::to_owned));
                    }
                    current = None;
                }
                Expr::Selector { base, sel, .. } => {
                    let name = selector_name(self.arena, sel);
                    if !name.is_empty() {
                        parts.push(name);
                    }
                    current = Some(*base);
                }
                // `_t["name"]` names the same field as `_t."name"`. An index
                // that is not a plain string names nothing that is known, and
                // must not be read as the path below it.
                Expr::Index { base, index, .. } => {
                    let Expr::String(literal) = self.arena.expr(*index) else {
                        return String::new();
                    };
                    parts.push(self.arena.str(literal.value).to_owned());
                    current = Some(*base);
                }
                _ => current = None,
            }
        }
        parts.reverse();
        parts.join(".")
    }

    /// Reads every reference below an expression, as the syntax shows them.
    fn found(&self, id: ExprId, path: &str, references: &mut References) {
        match self.arena.expr(id) {
            Expr::List(list) => {
                for (index, &element) in self.arena.expr_list(list.elems).iter().enumerate() {
                    let index_path = format!("{path}[{index}]");
                    match self.arena.expr(element) {
                        Expr::Ident(ident) => {
                            let name = self.arena.str(ident.name);
                            if !is_builtin_type(name) && !name.starts_with('#') {
                                references.found.insert(
                                    references.key(&index_path),
                                    self.ident_path(element, MAX_ALIAS_DEPTH),
                                );
                            }
                        }
                        Expr::Selector { .. } | Expr::Index { .. } => {
                            let reference = self.selector_path(element, MAX_ALIAS_DEPTH);
                            if !reference.is_empty() && !names_definition(&reference) {
                                references
                                    .found
                                    .insert(references.key(&index_path), reference);
                            }
                        }
                        _ => {}
                    }
                    self.found(element, &index_path, references);
                }
            }
            Expr::Struct(literal) => {
                for &decl in self.arena.decl_list(literal.decls) {
                    if let Decl::Field(field) = self.arena.decl(decl) {
                        let value = self.arena.field(*field).value;
                        let mut child = path.to_owned();
                        for label in self.arena.field_labels(self.arena.field(*field).labels) {
                            child = join(&child, &label_name(self.arena, label));
                        }
                        self.found(value, &child, references);
                    }
                }
            }
            Expr::Binary { lhs, rhs, .. } => {
                self.found(*lhs, path, references);
                self.found(*rhs, path, references);
            }
            Expr::Unary { expr, .. } | Expr::Paren { inner: expr, .. } => {
                self.found(*expr, path, references);
            }
            Expr::Call { args, .. } => {
                for (index, &argument) in self.arena.expr_list(*args).iter().enumerate() {
                    self.found(argument, &format!("{path}.arg{index}"), references);
                }
            }
            Expr::Ident(ident) => {
                let name = self.arena.str(ident.name);
                if !is_builtin_type(name) && !name.starts_with('#') {
                    references
                        .found
                        .insert(references.key(path), self.ident_path(id, MAX_ALIAS_DEPTH));
                }
            }
            Expr::Selector { base, .. } => {
                let reference = self.selector_path(id, MAX_ALIAS_DEPTH);
                if !reference.is_empty() && !names_definition(&reference) {
                    references.found.insert(references.key(path), reference);
                }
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
                    self.found(*base, path, references);
                }
            }
            Expr::Index { base, index, .. } => {
                let reference = self.selector_path(id, MAX_ALIAS_DEPTH);
                if !reference.is_empty() && !names_definition(&reference) {
                    references.found.insert(references.key(path), reference);
                }
                // A reference below a computed base or index is still read;
                // a bare name in the base is the path before the index, not
                // what the expression names.
                if !matches!(
                    self.arena.expr(*base),
                    Expr::Ident(_) | Expr::Selector { .. } | Expr::Index { .. }
                ) {
                    self.found(*base, path, references);
                }
                if !matches!(self.arena.expr(*index), Expr::String(_)) {
                    self.found(*index, path, references);
                }
            }
            Expr::Slice {
                base, low, high, ..
            } => {
                self.found(*base, path, references);
                for part in [low, high].into_iter().flatten() {
                    self.found(*part, path, references);
                }
            }
            _ => {}
        }
    }

    /// Records what the source declares at the field `path` holding an
    /// expression, then at the fields below it unless it is a bare reference.
    fn declare(&self, id: ExprId, path: &str, references: &mut References) {
        let key = references.key(path);
        let (reference, known) = self.declared_reference(id);
        let named = !reference.is_empty();
        if known {
            references.record(key, reference);
        } else {
            references.conflict(key);
        }
        if !named {
            self.walk_declared(id, path, references);
        }
    }

    /// Records what the source declares at the fields below an expression: a
    /// bare reference, or nothing for a value that cannot be one.
    fn walk_declared(&self, id: ExprId, path: &str, references: &mut References) {
        match self.arena.expr(id) {
            Expr::Struct(literal) => {
                for &decl in self.arena.decl_list(literal.decls) {
                    match self.arena.decl(decl) {
                        Decl::Field(field) => {
                            let labels = self.arena.field_labels(self.arena.field(*field).labels);
                            let value = self.arena.field(*field).value;
                            let mut child = path.to_owned();
                            for (index, label) in labels.iter().enumerate() {
                                child = join(&child, &label_name(self.arena, label));
                                if index + 1 < labels.len() {
                                    references.record(references.key(&child), String::new());
                                }
                            }
                            self.declare(value, &child, references);
                        }
                        Decl::Embedding(embedding) => {
                            if let EmbeddingKind::Expr(expr) = &embedding.kind {
                                self.walk_declared(*expr, path, references);
                            }
                        }
                        _ => {}
                    }
                }
            }
            Expr::List(list) => {
                for (index, &element) in self.arena.expr_list(list.elems).iter().enumerate() {
                    self.declare(element, &format!("{path}[{index}]"), references);
                }
            }
            Expr::Binary { lhs, rhs, .. } => {
                self.walk_declared(*lhs, path, references);
                self.walk_declared(*rhs, path, references);
            }
            Expr::Paren { inner, .. } => self.walk_declared(*inner, path, references),
            _ => {}
        }
    }

    /// The path an expression names when it is a bare reference; empty and
    /// known when it cannot be a reference; unknown otherwise.
    fn declared_reference(&self, id: ExprId) -> (String, bool) {
        match self.arena.expr(id) {
            Expr::Ident(ident) => {
                let name = self.arena.str(ident.name);
                if is_builtin_type(name) || name.starts_with('#') {
                    (String::new(), true)
                } else {
                    (self.ident_path(id, MAX_ALIAS_DEPTH), true)
                }
            }
            Expr::Selector { base, .. } => {
                if !matches!(self.arena.expr(*base), Expr::Ident(_)) {
                    return (String::new(), false);
                }
                let path = self.selector_path(id, MAX_ALIAS_DEPTH);
                if path.is_empty() {
                    return (String::new(), false);
                }
                if path
                    .rsplit('.')
                    .next()
                    .is_some_and(|last| last.starts_with('#'))
                {
                    return (String::new(), true);
                }
                (path, true)
            }
            Expr::Null(_)
            | Expr::Bool { .. }
            | Expr::Int(_)
            | Expr::Float(_)
            | Expr::String(_)
            | Expr::Bytes(_)
            | Expr::Struct(_)
            | Expr::List(_)
            | Expr::Interpolation(_) => (String::new(), true),
            Expr::Paren { inner, .. } => self.declared_reference(*inner),
            Expr::Binary { op, lhs, rhs, .. } => {
                if *op != BinaryOp::And {
                    return (String::new(), false);
                }
                for operand in [*lhs, *rhs] {
                    let (reference, known) = self.declared_reference(operand);
                    if !known || !reference.is_empty() {
                        return (String::new(), false);
                    }
                }
                (String::new(), true)
            }
            _ => (String::new(), false),
        }
    }
}

fn meta_key(instance: &str, field: &str) -> String {
    if instance == "." {
        format!("./{field}")
    } else {
        format!("{instance}/{field}")
    }
}

fn join(parent: &str, child: &str) -> String {
    if parent.is_empty() {
        child.to_owned()
    } else {
        format!("{parent}.{child}")
    }
}

/// Whether the identifier is a CUE built-in type or reserved name.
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

/// Whether a dotted path ends in a definition such as `schema.#Task`: a type
/// values are unified with, not a value another field refers to.
fn names_definition(path: &str) -> bool {
    path.rsplit('.')
        .next()
        .is_some_and(|last| last.starts_with('#'))
}
