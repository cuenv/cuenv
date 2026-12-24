//! Source metadata of an evaluated instance: where each field is written,
//! where its value is defined and which field it refers to.
//!
//! Field positions come from the syntax of the instance's files; definition
//! positions from the evaluated value; references from both.

use std::collections::HashMap;
use std::path::Path;

use rscue_core::{
    FileId, InMemorySourceMap, SourceFile, SourceMap, Span, ValueKind, ValueView, ValueViewExt,
    VecDiagnosticSink,
};
use rscue_parser::ast::{
    AstArena, Decl, EmbeddingKind, Expr, ExprId, FieldLabel, FieldLabelKind, Selector,
};

use super::export::DEPENDENCY_LISTS;
use super::refs;
use super::render::relative_file;
use crate::module::FieldMeta;

/// Everything meta extraction needs to know about one evaluated instance.
pub(super) struct InstanceMeta<'a> {
    /// The instance's key in the result.
    pub key: &'a str,
    /// The instance's directory.
    pub directory: &'a Path,
    /// The module root every path is relative to.
    pub module_root: &'a Path,
    /// The files of the instance's package.
    pub files: Vec<FileId>,
    /// The sources of every file.
    pub sources: &'a InMemorySourceMap,
    /// The evaluated instance.
    pub value: &'a dyn ValueView,
    /// Whether to record where fields are written and defined.
    pub positions: bool,
    /// Whether to find what each field refers to.
    pub references: bool,
}

/// The key of a field in the meta map: `./env.FOO` for the module root,
/// `projects/api/env.FOO` for an instance below it.
fn meta_key(instance: &str, field: &str) -> String {
    if instance == "." {
        format!("./{field}")
    } else {
        format!("{instance}/{field}")
    }
}

/// Joins a child label to the path of its parent.
fn join(parent: &str, child: &str) -> String {
    if parent.is_empty() {
        child.to_owned()
    } else {
        format!("{parent}.{child}")
    }
}

/// Collects the field and definition positions of an instance.
pub(super) fn collect(request: &InstanceMeta<'_>) -> HashMap<String, FieldMeta> {
    let mut meta = HashMap::new();
    let directory = relative_directory(request.module_root, request.directory);
    let mut references = refs::References::new(request.key);
    for &file in &request.files {
        let Some(source) = request.sources.get_file(file) else {
            continue;
        };
        let filename = relative_file(source.path(), request.module_root);
        let mut sink = VecDiagnosticSink::new();
        let (parsed, arena) = rscue_parser::parse_file(file, source.source(), &mut sink);
        if request.references {
            refs::FileReferences::collect(&arena, &parsed, &mut references);
        }
        if !request.positions {
            continue;
        }
        let walk = FieldWalk {
            arena: &arena,
            source,
            key: request.key,
            directory: &directory,
            filename: &filename,
        };
        for &decl in arena.decl_list(parsed.decls) {
            match arena.decl(decl) {
                Decl::Field(field) => walk.field(*field, "", &mut meta),
                Decl::Embedding(embedding) => {
                    if let EmbeddingKind::Expr(expr) = &embedding.kind {
                        walk.expr(*expr, "", &mut meta);
                    }
                }
                _ => {}
            }
        }
    }

    let mut definitions = DefinitionWalk {
        sources: request.sources,
        module_root: request.module_root,
        key: request.key,
        meta: &mut meta,
        sites: &references.sites,
        derived: HashMap::new(),
        positions: request.positions,
    };
    definitions.visit(request.value, "");
    let derived = definitions.derived;
    if request.references {
        let mut merged = references.merged();
        for (key, reference) in derived {
            merged.entry(key).or_insert(reference);
        }
        for (key, reference) in merged {
            meta.entry(key).or_default().reference = Some(reference);
        }
    }
    meta
}

/// The directory of an instance relative to the module root, `.` for the root.
fn relative_directory(module_root: &Path, directory: &Path) -> String {
    super::directories::relative_slash_path(module_root, directory)
}

struct FieldWalk<'a> {
    arena: &'a AstArena,
    source: &'a dyn SourceFile,
    key: &'a str,
    directory: &'a str,
    filename: &'a str,
}

impl FieldWalk<'_> {
    fn line(&self, span: Span) -> usize {
        self.source.line_col(span.start).line as usize
    }

    /// Records a field and every field its value declares. A field with
    /// several labels (`a: b: c`) declares one field per label.
    fn field(
        &self,
        id: rscue_parser::ast::FieldId,
        parent: &str,
        meta: &mut HashMap<String, FieldMeta>,
    ) {
        let field = self.arena.field(id);
        let mut path = parent.to_owned();
        for label in self.arena.field_labels(field.labels) {
            path = join(&path, &self.label_name(label));
            meta.insert(
                meta_key(self.key, &path),
                FieldMeta {
                    directory: self.directory.to_owned(),
                    filename: self.filename.to_owned(),
                    line: self.line(label.span),
                    definition_directory: String::new(),
                    definition_filename: String::new(),
                    definition_line: 0,
                    reference: None,
                },
            );
        }
        self.expr(field.value, &path, meta);
    }

    /// The name of a label: an identifier or a string; a computed label has
    /// none.
    fn label_name(&self, label: &FieldLabel) -> String {
        label_name(self.arena, label)
    }

    fn expr(&self, id: ExprId, path: &str, meta: &mut HashMap<String, FieldMeta>) {
        match self.arena.expr(id) {
            Expr::Struct(literal) => {
                for &decl in self.arena.decl_list(literal.decls) {
                    match self.arena.decl(decl) {
                        Decl::Field(field) => self.field(*field, path, meta),
                        Decl::Embedding(embedding) => {
                            if let EmbeddingKind::Expr(expr) = &embedding.kind {
                                self.expr(*expr, path, meta);
                            }
                        }
                        _ => {}
                    }
                }
            }
            Expr::List(list) => {
                for (index, &element) in self.arena.expr_list(list.elems).iter().enumerate() {
                    self.expr(element, &format!("{path}[{index}]"), meta);
                }
            }
            Expr::Binary { lhs, rhs, .. } => {
                self.expr(*lhs, path, meta);
                self.expr(*rhs, path, meta);
            }
            Expr::Unary { expr, .. } | Expr::Paren { inner: expr, .. } => {
                self.expr(*expr, path, meta);
            }
            _ => {}
        }
    }
}

/// The name of a label: an identifier or a string; a computed label has none.
pub(super) fn label_name(arena: &AstArena, label: &FieldLabel) -> String {
    match label.kind {
        FieldLabelKind::Ident(ident) => arena.str(ident.name).to_owned(),
        FieldLabelKind::String(literal) => arena.str(literal.value).to_owned(),
        _ => String::new(),
    }
}

/// Where the value of each evaluated field is defined.
struct DefinitionWalk<'a> {
    sources: &'a InMemorySourceMap,
    module_root: &'a Path,
    key: &'a str,
    meta: &'a mut HashMap<String, FieldMeta>,
    /// What each reference expression of the instance's files names.
    sites: &'a HashMap<(FileId, u32, u32), String>,
    /// The references the evaluated values come from.
    derived: HashMap<String, String>,
    /// Whether to record definition positions.
    positions: bool,
}

impl DefinitionWalk<'_> {
    fn visit(&mut self, value: &dyn ValueView, path: &str) {
        let value = value.default_view().unwrap_or(value);
        if value.kind() == ValueKind::Bottom {
            return;
        }
        match value.kind() {
            ValueKind::Struct => {
                for (info, child) in value.iter_fields() {
                    if info.is_definition
                        || info.is_hidden
                        || info.is_optional
                        || info.is_required
                        || info.label.starts_with('_')
                    {
                        continue;
                    }
                    let child_path = join(path, &info.label);
                    self.define(&child_path, info.span);
                    self.derive(&child_path, info.reference);
                    self.visit(child, &child_path);
                }
            }
            ValueKind::List => {
                let named = path.rsplit('.').next() == Some(DEPENDENCY_LISTS.list_field);
                for (index, child) in value.iter_list().enumerate() {
                    let child_path = format!("{path}[{index}]");
                    self.define(&child_path, value.list_elem_span(index));
                    self.derive(&child_path, value.list_elem_reference(index));
                    // The export writes a dependency as its identity only, so
                    // that is all there is to describe: walking the whole
                    // definition would repeat it once for every path that
                    // reaches it.
                    if named && DEPENDENCY_LISTS.identity(child).is_some() {
                        self.visit_field(child, &child_path, DEPENDENCY_LISTS.identity_field);
                        continue;
                    }
                    self.visit(child, &child_path);
                }
            }
            _ => {}
        }
    }

    /// Describes the field `label` of the struct `value` and what is below
    /// it, as [`Self::visit`] describes a field of a struct.
    fn visit_field(&mut self, value: &dyn ValueView, path: &str, label: &str) {
        let value = value.default_view().unwrap_or(value);
        for (info, child) in value.iter_fields() {
            if info.label != label {
                continue;
            }
            let child_path = join(path, &info.label);
            self.define(&child_path, info.span);
            self.derive(&child_path, info.reference);
            self.visit(child, &child_path);
        }
    }

    /// Notes the reference a value comes from, when it is written in the
    /// instance's own files.
    fn derive(&mut self, path: &str, site: Span) {
        if site.is_dummy() {
            return;
        }
        if let Some(reference) = self.sites.get(&(site.file, site.start, site.end)) {
            self.derived
                .insert(meta_key(self.key, path), reference.clone());
        }
    }

    fn define(&mut self, path: &str, span: Span) {
        if !self.positions {
            return;
        }
        let Some((directory, filename, line)) = self.position(span) else {
            return;
        };
        let entry = self
            .meta
            .entry(meta_key(self.key, path))
            .or_insert_with(|| FieldMeta {
                directory: String::new(),
                filename: String::new(),
                line: 0,
                definition_directory: String::new(),
                definition_filename: String::new(),
                definition_line: 0,
                reference: None,
            });
        entry.definition_directory = directory;
        entry.definition_filename = filename;
        entry.definition_line = line;
    }

    /// The directory, file and line of a span, relative to the module root.
    fn position(&self, span: Span) -> Option<(String, String, usize)> {
        if span.is_dummy() {
            return None;
        }
        let file = self.sources.get_file(span.file)?;
        let line = file.line_col(span.start).line as usize;
        let filename = relative_file(file.path(), self.module_root);
        let directory = Path::new(&filename)
            .parent()
            .map(|parent| parent.to_string_lossy().into_owned())
            .filter(|parent| !parent.is_empty())
            .unwrap_or_else(|| ".".to_owned());
        Some((directory, filename, line))
    }
}

/// Selector name helper shared with reference extraction.
pub(super) fn selector_name(arena: &AstArena, selector: &Selector) -> String {
    match selector {
        Selector::Ident(ident) => arena.str(ident.name).to_owned(),
        Selector::String(literal) => arena.str(literal.value).to_owned(),
    }
}
