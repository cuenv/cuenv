//! Syntax and data-mode checks before decoding module metadata.

use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
use std::fmt::Write as _;
use std::path::Path;

use rscue_core::{FileId, Severity, Span, Spanned, VecDiagnosticSink, parse_cue_number};
use rscue_parser::{
    AstArena, Decl, DeclId, EmbeddingKind, Expr, ExprId, FieldConstraint, FieldLabelKind, UnaryOp,
};

use super::{ModValue, literal};
use crate::error::LoaderError;

pub(super) fn validate(
    path: &Path,
    source: &str,
) -> Result<(rscue_parser::File, AstArena), LoaderError> {
    let mut diagnostics = VecDiagnosticSink::new();
    let (parsed, arena) = rscue_parser::parse_file(FileId::new(0), source, &mut diagnostics);
    let mut data = DataMode {
        arena: &arena,
        open_lists: arena.attr_list(parsed.attrs).iter().any(|id| {
            let span = arena.attr(*id).span;
            source[span.start as usize..span.end as usize] == *"@experiment(openlists)"
        }),
        syntax: Vec::new(),
        value: Vec::new(),
        field_path: String::new(),
        required: Vec::new(),
        present: source.contains('!').then(BTreeSet::new),
    };
    if let Some(diag) = diagnostics
        .diagnostics()
        .iter()
        .find(|d| d.severity == Severity::Error)
    {
        let mut offset = diag.span.start as usize;
        let message = if let Some((expectation, found)) = diag.message.split_once(", found '<")
            && let Some((token, _)) = found.split_once(">'")
        {
            let token = match token {
                "ident" => "IDENT",
                "int" => "INT",
                "float" => "FLOAT",
                "eof" => "EOF",
                "string" | "bytes" => "STRING",
                other => other,
            };
            if token == "EOF" {
                offset = source.len();
            }
            let literal = &source[diag.span.start as usize..diag.span.end as usize];
            let suffix = if literal.is_empty() {
                String::new()
            } else {
                format!(" {literal}")
            };
            format!("{expectation}, found '{token}'{suffix}")
        } else {
            diag.message.clone()
        };
        return Err(LoaderError::PlainDiagnostic(syntax_error(
            path, source, offset, &message,
        )));
    }
    for id in arena.import_decls(parsed.imports) {
        data.disallow(arena.import_decl(*id).span, "imports");
    }
    data.decls(arena.decl_list(parsed.decls), true);
    if let Some(package) = parsed.package {
        data.disallow(package.name.span, "references");
    }
    if !data.syntax.is_empty() {
        data.syntax.sort_by_key(|(span, _)| span.start);
        let diagnostics = data
            .syntax
            .iter()
            .take(11)
            .map(|(span, message)| syntax_error(path, source, span.start as usize, message))
            .collect::<Vec<_>>()
            .join("\n");
        return Err(LoaderError::PlainDiagnostic(diagnostics));
    }
    if let Some(present) = data.present {
        data.value.extend(
            data.required
                .into_iter()
                .filter(|(field, _)| !present.contains(field))
                .map(|(field, span)| {
                    (
                        span,
                        format!(
                            "{field}: invalid module file value: field is required but not present"
                        ),
                    )
                }),
        );
    }
    if data.value.is_empty() {
        return Ok((parsed, arena));
    }
    data.value.sort_by_key(|(span, _)| span.start);
    let diagnostics = data
        .value
        .iter()
        .map(|(span, message)| {
            format!(
                "{message}:\n    {}",
                location(path, source, span.start as usize)
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    Err(LoaderError::PlainDiagnostic(diagnostics))
}

pub(super) fn decode(
    path: &Path,
    file: &rscue_parser::File,
    arena: &AstArena,
) -> Result<BTreeMap<String, ModValue>, LoaderError> {
    Decoder { path, arena }.fields(arena.decl_list(file.decls))
}

struct Decoder<'a> {
    path: &'a Path,
    arena: &'a AstArena,
}

impl Decoder<'_> {
    fn fields(&self, decls: &[DeclId]) -> Result<BTreeMap<String, ModValue>, LoaderError> {
        let mut fields = BTreeMap::new();
        for decl in decls {
            match self.arena.decl(*decl) {
                Decl::Field(id) => {
                    let field = self.arena.field(*id);
                    let labels = self
                        .arena
                        .field_labels(field.labels)
                        .iter()
                        .map(|label| {
                            if label.constraint == FieldConstraint::Optional {
                                return None;
                            }
                            match label.kind {
                                FieldLabelKind::Ident(ident) => {
                                    let name = self.arena.str(ident.name);
                                    (!name.starts_with('_')).then_some(name)
                                }
                                FieldLabelKind::String(text) => Some(self.arena.str(text.value)),
                                _ => None,
                            }
                        })
                        .collect::<Option<Vec<_>>>();
                    let Some(labels) = labels else { continue };
                    let mut value = self.value(field.value)?;
                    let (first, nested) = labels.split_first().expect("field has a label");
                    for label in nested.iter().rev() {
                        value = ModValue::Struct(BTreeMap::from([(label.to_string(), value)]));
                    }
                    self.merge_field(&mut fields, (*first).to_owned(), value)?;
                }
                Decl::Embedding(embedding) => {
                    if let EmbeddingKind::Expr(expr) = embedding.kind {
                        let ModValue::Struct(embedded) = self.value(expr)? else {
                            return Err(self.error("embedded data must be a struct".into()));
                        };
                        for (key, value) in embedded {
                            self.merge_field(&mut fields, key, value)?;
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(fields)
    }

    fn value(&self, id: ExprId) -> Result<ModValue, LoaderError> {
        let value = match self.arena.expr(id) {
            Expr::Struct(body) => ModValue::Struct(self.fields(self.arena.decl_list(body.decls))?),
            Expr::List(list) => ModValue::List(
                self.arena
                    .expr_list(list.elems)
                    .iter()
                    .map(|&elem| self.value(elem))
                    .collect::<Result<_, _>>()?,
            ),
            Expr::String(text) => ModValue::Str(self.arena.str(text.value).to_owned()),
            Expr::Bytes(bytes) => ModValue::Bytes(self.arena.bytes(bytes.value).to_vec()),
            Expr::Int(int) => ModValue::Number(self.arena.str(int.raw).to_owned()),
            Expr::Float(float) => ModValue::Number(self.arena.str(float.raw).to_owned()),
            Expr::Unary { op, expr, .. } => {
                let raw = match self.arena.expr(*expr) {
                    Expr::Int(int) => int.raw,
                    Expr::Float(float) => float.raw,
                    _ => return Err(self.error("expected numeric literal after unary sign".into())),
                };
                let raw = self.arena.str(raw);
                ModValue::Number(if *op == UnaryOp::Neg {
                    format!("-{raw}")
                } else {
                    raw.to_owned()
                })
            }
            Expr::Bool { value, .. } => ModValue::Bool(*value),
            Expr::Null(_) => ModValue::Null,
            _ => return Err(self.error("expected a data value".into())),
        };
        Ok(value)
    }

    fn merge_field(
        &self,
        fields: &mut BTreeMap<String, ModValue>,
        key: String,
        value: ModValue,
    ) -> Result<(), LoaderError> {
        match fields.entry(key) {
            Entry::Vacant(entry) => {
                entry.insert(value);
                Ok(())
            }
            Entry::Occupied(mut entry) => {
                let key = entry.key().clone();
                self.merge(entry.get_mut(), value, &key)
            }
        }
    }

    fn merge(
        &self,
        existing: &mut ModValue,
        incoming: ModValue,
        key: &str,
    ) -> Result<(), LoaderError> {
        match (existing, incoming) {
            (ModValue::Struct(existing), ModValue::Struct(incoming)) => {
                for (key, value) in incoming {
                    self.merge_field(existing, key, value)?;
                }
            }
            (ModValue::List(existing), ModValue::List(incoming))
                if existing.len() == incoming.len() =>
            {
                for (existing, incoming) in existing.iter_mut().zip(incoming) {
                    self.merge(existing, incoming, key)?;
                }
            }
            (existing, incoming) if *existing == incoming => {}
            (ModValue::Number(left), ModValue::Number(right))
                if matches!(
                    (parse_cue_number(left), parse_cue_number(&right)),
                    (Ok(left), Ok(right)) if left == right
                ) => {}
            _ => return Err(self.error(format!("conflicting duplicate field '{key}'"))),
        }
        Ok(())
    }

    fn error(&self, message: String) -> LoaderError {
        LoaderError::InvalidModuleFile {
            path: self.path.to_path_buf(),
            message,
            span: None,
        }
    }
}

pub(super) fn location(path: &Path, source: &str, offset: usize) -> String {
    let (line, column) = line_column(source, offset);
    format!("{}:{line}:{column}", path.display())
}

fn line_column(source: &str, offset: usize) -> (usize, usize) {
    let end = if offset == source.len() && source.ends_with('\n') {
        source.len() - 1
    } else {
        offset.min(source.len())
    };
    let before = &source.as_bytes()[..end];
    let line = before.iter().filter(|&&byte| byte == b'\n').count() + 1;
    let column = offset
        - before
            .iter()
            .rposition(|&byte| byte == b'\n')
            .map_or(0, |pos| pos + 1)
        + 1;
    (line, column)
}

fn syntax_error(path: &Path, source: &str, offset: usize, message: &str) -> String {
    format!(
        "invalid module file syntax: {message}:\n    {}",
        location(path, source, offset)
    )
}

/// Mirrors the node categories rejected by Go's encoding validator in data mode.
struct DataMode<'a> {
    arena: &'a AstArena,
    open_lists: bool,
    syntax: Vec<(Span, String)>,
    value: Vec<(Span, String)>,
    field_path: String,
    required: Vec<(String, Span)>,
    present: Option<BTreeSet<String>>,
}

impl DataMode<'_> {
    fn disallow(&mut self, span: Span, kind: &str) {
        self.syntax
            .push((span, format!("{kind} not allowed in data mode")));
    }

    fn decls(&mut self, decls: &[DeclId], active: bool) {
        for decl in decls {
            match self.arena.decl(*decl) {
                Decl::Field(id) => {
                    let field = self.arena.field(*id);
                    let path_len = self.field_path.len();
                    let mut active = active;
                    for label in self.arena.field_labels(field.labels) {
                        let name = match label.kind {
                            FieldLabelKind::Ident(id) => {
                                let name = self.arena.str(id.name);
                                if name.starts_with('#') || name.starts_with("_#") {
                                    self.disallow(label.span, "definitions");
                                }
                                std::borrow::Cow::Borrowed(name)
                            }
                            FieldLabelKind::String(text) => {
                                std::borrow::Cow::Owned(literal::label(self.arena.str(text.value)))
                            }
                            _ => {
                                self.disallow(label.span, "optional fields");
                                continue;
                            }
                        };
                        self.push_field(&name);
                        if active {
                            match label.constraint {
                                FieldConstraint::Required => {
                                    self.required.push((self.field_path.clone(), label.span));
                                }
                                FieldConstraint::Optional => active = false,
                                FieldConstraint::None => {
                                    if let Some(present) = &mut self.present {
                                        present.insert(self.field_path.clone());
                                    }
                                }
                            }
                        }
                    }
                    self.expr(self.arena.expr(field.value), active);
                    self.field_path.truncate(path_len);
                }
                Decl::Ellipsis(ellipsis) => self.disallow(ellipsis.span, "ellipsis"),
                Decl::Let(binding) => self.disallow(binding.span, "references"),
                Decl::Embedding(embedding) => match &embedding.kind {
                    EmbeddingKind::Expr(expr) => self.expr(self.arena.expr(*expr), active),
                    EmbeddingKind::Comprehension(comp) => self.disallow(comp.span, "expressions"),
                },
                Decl::Attr(_) | Decl::Bad(_) => {}
            }
        }
    }

    fn push_field(&mut self, label: &str) {
        if !self.field_path.is_empty() {
            self.field_path.push('.');
        }
        self.field_path.push_str(label);
    }

    fn expr(&mut self, expr: &Expr, active: bool) {
        let span = expr.span();
        match expr {
            Expr::Struct(body) => {
                if body.closed_hash && !self.open_lists {
                    self.syntax.push((
                        span,
                        "closed literals require @experiment(openlists)".into(),
                    ));
                } else {
                    self.decls(self.arena.decl_list(body.decls), active);
                }
            }
            Expr::List(list) => {
                if list.closed_hash && !self.open_lists {
                    self.disallow(span, "expressions");
                    return;
                }
                for (index, elem) in self.arena.expr_list(list.elems).iter().enumerate() {
                    let path_len = self.field_path.len();
                    if path_len > 0 {
                        self.field_path.push('.');
                    }
                    let _ = write!(self.field_path, "{index}");
                    self.expr(self.arena.expr(*elem), active);
                    self.field_path.truncate(path_len);
                }
                if let Some(ellipsis) = list.ellipsis {
                    self.disallow(ellipsis.span, "ellipsis");
                }
            }
            Expr::Int(_)
            | Expr::Float(_)
            | Expr::String(_)
            | Expr::Bytes(_)
            | Expr::Bool { .. }
            | Expr::Null(_)
            | Expr::Bad(_) => {}
            Expr::Ident(_) | Expr::Selector { .. } | Expr::Alias { .. } => {
                self.disallow(span, "references");
            }
            Expr::Bottom(_) => {
                self.syntax
                    .push((span, "explicit error (_|_ literal) in source".into()));
            }
            Expr::Unary { op, expr, .. } => match op {
                UnaryOp::Plus | UnaryOp::Neg => {
                    let sign = if *op == UnaryOp::Neg { '-' } else { '+' };
                    self.check_sign(span, sign, self.arena.expr(*expr), active);
                }
                UnaryOp::Default => self.disallow(span, "default values"),
                UnaryOp::Lt
                | UnaryOp::Le
                | UnaryOp::Gt
                | UnaryOp::Ge
                | UnaryOp::Ne
                | UnaryOp::Match
                | UnaryOp::NotMatch => self.disallow(span, "constraints"),
                _ => self.disallow(span, "expressions"),
            },
            _ => self.disallow(span, "expressions"),
        }
    }

    fn check_sign(&mut self, span: Span, sign: char, operand: &Expr, active: bool) {
        let (literal, kind) = match operand {
            Expr::Int(_) | Expr::Float(_) => return,
            Expr::Bool { value: true, .. } => ("true", "bool"),
            Expr::Bool { value: false, .. } => ("false", "bool"),
            Expr::Null(_) => ("null", "null"),
            Expr::String(value) => (self.arena.str(value.raw), "string"),
            Expr::Bytes(value) => (self.arena.str(value.raw), "bytes"),
            _ => {
                self.disallow(span, "expressions");
                return;
            }
        };
        if active {
            let prefix = if self.field_path.is_empty() {
                String::new()
            } else {
                format!("{}: ", self.field_path)
            };
            self.value.push((span, format!(
                "{prefix}invalid module file syntax: invalid operation {sign}{literal} ({sign} {kind})"
            )));
        }
    }
}
