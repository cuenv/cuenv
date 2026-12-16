//! Syntax and data-mode checks before decoding module metadata.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use rscue_core::num::check_cue_decimal_range;
use rscue_core::{FileId, Severity, Span, Spanned, StrId, VecDiagnosticSink, parse_cue_number};
use rscue_parser::{
    AstArena, Decl, DeclId, EmbeddingKind, Expr, ExprId, FieldConstraint, FieldLabel,
    FieldLabelKind, UnaryOp,
};
use smallvec::SmallVec;

use super::tidy::value_for_diagnostic;
use super::{ModValue, literal};
use crate::error::LoaderError;
use crate::module::{go_is_print, go_quote};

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
        number_errors: Vec::new(),
        value: Vec::new(),
        field_path: String::new(),
        list_indices: SmallVec::new(),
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
        } else if diag.message.starts_with("illegal character '")
            && let Some(ch) = source[offset..].chars().next()
        {
            let mut message = format!("illegal character U+{:04X}", u32::from(ch));
            if go_is_print(ch) {
                let _ = write!(message, " {}", go_quote(&ch.to_string(), '\''));
            }
            message
        } else {
            diag.message.clone()
        };
        return Err(LoaderError::PlainDiagnostic(syntax_error(
            SyntaxErrorArgs {
                path,
                source,
                offset,
                message: &message,
            },
        )));
    }
    for id in arena.import_decls(parsed.imports) {
        data.disallow(arena.import_decl(*id).span, "imports");
    }
    data.decls(arena.decl_list(parsed.decls), Active::Yes);
    if let Some(package) = parsed.package {
        data.disallow(package.name.span, "references");
    }
    if !data.syntax.is_empty() {
        data.syntax.sort_by_key(|(span, _)| span.start);
        let diagnostics = data
            .syntax
            .iter()
            .take(11)
            .map(|(span, message)| {
                syntax_error(SyntaxErrorArgs {
                    path,
                    source,
                    offset: span.start as usize,
                    message,
                })
            })
            .collect::<Vec<_>>()
            .join("\n");
        return Err(LoaderError::PlainDiagnostic(diagnostics));
    }
    if !data.number_errors.is_empty() {
        data.value = data.number_errors;
    } else if let Some(present) = data.present {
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

/// Arguments for [`decode`].
pub(super) struct DecodeArgs<'a0, 'a1, 'a2, 'a3> {
    /// The `path` argument.
    pub(super) path: &'a0 Path,
    /// The `source` argument.
    pub(super) source: &'a1 str,
    /// The `file` argument.
    pub(super) file: &'a2 rscue_parser::File,
    /// The `arena` argument.
    pub(super) arena: &'a3 AstArena,
}

pub(super) fn decode(
    DecodeArgs {
        path,
        source,
        file,
        arena,
    }: DecodeArgs<'_, '_, '_, '_>,
) -> Result<BTreeMap<String, ModValue>, LoaderError> {
    decode_root(DecodeRootArgs {
        path,
        source,
        file,
        arena,
        legacy: false,
    })
}

/// Arguments for [`decode_legacy`].
pub(super) struct DecodeLegacyArgs<'a0, 'a1, 'a2, 'a3> {
    /// The `path` argument.
    pub(super) path: &'a0 Path,
    /// The `source` argument.
    pub(super) source: &'a1 str,
    /// The `file` argument.
    pub(super) file: &'a2 rscue_parser::File,
    /// The `arena` argument.
    pub(super) arena: &'a3 AstArena,
}

pub(super) fn decode_legacy(
    DecodeLegacyArgs {
        path,
        source,
        file,
        arena,
    }: DecodeLegacyArgs<'_, '_, '_, '_>,
) -> Result<BTreeMap<String, ModValue>, LoaderError> {
    decode_root(DecodeRootArgs {
        path,
        source,
        file,
        arena,
        legacy: true,
    })
}

struct DecodeRootArgs<'a0, 'a1, 'a2, 'a3> {
    path: &'a0 Path,
    source: &'a1 str,
    file: &'a2 rscue_parser::File,
    arena: &'a3 AstArena,
    legacy: bool,
}

fn decode_root(
    DecodeRootArgs {
        path,
        source,
        file,
        arena,
        legacy,
    }: DecodeRootArgs<'_, '_, '_, '_>,
) -> Result<BTreeMap<String, ModValue>, LoaderError> {
    let mut decoder = Decoder {
        path,
        source,
        arena,
        field_path: String::new(),
    };
    let value = decoder.fields(arena.decl_list(file.decls), file.span)?;
    let origin = value.origin;
    match decoder.resolve(value)? {
        ModValue::Struct(fields) => Ok(fields),
        ModValue::Null if legacy => Ok(BTreeMap::new()),
        value => {
            let (repr, kind) = value_for_diagnostic(&value);
            let mut message = format!("cannot use value {repr} (type {kind}) as struct");
            if !legacy {
                message.insert_str(0, "cannot determine language version: ");
            }
            if !legacy || kind != "list" {
                let pos = decoder.position(decoder.span(origin));
                let _ = write!(message, ":\n    {pos}");
            }
            Err(LoaderError::PlainDiagnostic(message))
        }
    }
}

#[derive(Clone, Copy)]
enum Origin<'a> {
    Expr(ExprId),
    Struct(Span, &'a [DeclId]),
    Chain(&'a [FieldLabel], ExprId),
}

struct Value<'a> {
    origin: Origin<'a>,
    data: Data<'a>,
    conflicts: Vec<Conflict>,
    kind_mismatch: bool,
}

impl<'a> Value<'a> {
    fn new(origin: Origin<'a>, data: Data<'a>) -> Self {
        Self {
            origin,
            data,
            conflicts: Vec::new(),
            kind_mismatch: false,
        }
    }
}

// Hidden identifiers and quoted labels with the same spelling are distinct.
type Fields<'a> = BTreeMap<(&'a str, bool), SmallVec<[FieldExpr<'a>; 1]>>;

struct FieldExpr<'a> {
    labels: &'a [FieldLabel],
    value: ExprId,
    optional: bool,
}

enum Data<'a> {
    Struct(Fields<'a>),
    List { items: Vec<Value<'a>>, len: usize },
    Scalar(ModValue),
}

struct Conflict {
    message: String,
    spans: [Span; 2],
}

fn extend_fields<'a>(fields: &mut Fields<'a>, incoming: Fields<'a>) {
    if fields.is_empty() {
        *fields = incoming;
        return;
    }
    for (key, exprs) in incoming {
        fields.entry(key).or_default().extend(exprs);
    }
}

struct Decoder<'a> {
    path: &'a Path,
    source: &'a str,
    arena: &'a AstArena,
    field_path: String,
}

impl<'a> Decoder<'a> {
    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn fields(&mut self, decls: &'a [DeclId], span: Span) -> Result<Value<'a>, LoaderError> {
        let empty = || Value::new(Origin::Struct(span, decls), Data::Struct(Fields::new()));
        let mut value = None;
        let mut fields = Fields::new();
        for decl in decls {
            match self.arena.decl(*decl) {
                Decl::Field(id) => {
                    let field = self.arena.field(*id);
                    let labels = self.arena.field_labels(field.labels);
                    let (first, rest) = labels.split_first().expect("field has a label");
                    let Some(key @ (_, hidden)) = self.label(first) else {
                        continue;
                    };
                    let optional = first.constraint == FieldConstraint::Optional;
                    if !hidden && !optional {
                        let existing = value.get_or_insert_with(empty);
                        if !matches!(existing.data, Data::Struct(_)) {
                            self.merge(existing, empty());
                        }
                    }
                    fields.entry(key).or_default().push(FieldExpr {
                        labels: rest,
                        value: field.value,
                        optional,
                    });
                }
                Decl::Embedding(embedding) => {
                    if let EmbeddingKind::Expr(expr) = embedding.kind {
                        let incoming = self.value(expr)?;
                        if let Some(existing) = &mut value {
                            self.merge(existing, incoming);
                        } else {
                            value = Some(incoming);
                        }
                    }
                }
                _ => {}
            }
        }
        let mut value = value.unwrap_or_else(empty);
        if let Data::Struct(existing) = &mut value.data {
            extend_fields(existing, fields);
        }
        Ok(value)
    }

    fn label(&self, label: &FieldLabel) -> Option<(&'a str, bool)> {
        match label.kind {
            FieldLabelKind::Ident(ident) => {
                let name = self.arena.str(ident.name);
                Some((name, name.starts_with('_')))
            }
            FieldLabelKind::String(text) => Some((self.arena.str(text.value), false)),
            _ => None,
        }
    }

    fn field_value(
        &mut self,
        labels: &'a [FieldLabel],
        id: ExprId,
    ) -> Result<Value<'a>, LoaderError> {
        let Some((label, rest)) = labels.split_first() else {
            return self.value(id);
        };
        let mut fields = BTreeMap::new();
        if let Some(key) = self.label(label) {
            fields.insert(
                key,
                SmallVec::from_buf([FieldExpr {
                    labels: rest,
                    value: id,
                    optional: label.constraint == FieldConstraint::Optional,
                }]),
            );
        }
        Ok(Value::new(Origin::Chain(labels, id), Data::Struct(fields)))
    }

    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn resolve_fields(
        &mut self,
        fields: Fields<'a>,
    ) -> Result<BTreeMap<String, ModValue>, LoaderError> {
        let mut resolved = BTreeMap::new();
        let mut fields: Vec<_> = fields.into_iter().collect();
        let start = |expr: &FieldExpr<'_>| self.arena.expr(expr.value).span().start;
        for (_, exprs) in &mut fields {
            exprs.sort_by_key(start);
        }
        // Go reports the first invalid field in declaration order.
        fields.sort_by_key(|(_, exprs)| start(&exprs[0]));
        let path_len = self.field_path.len();
        for ((name, hidden), exprs) in fields {
            // Optional conjuncts only participate when a field is present.
            if exprs.iter().all(|expr| expr.optional) {
                continue;
            }
            let mut exprs = exprs.into_iter();
            let first = exprs.next().expect("field has at least one conjunct");
            let label = if hidden {
                name.into()
            } else {
                literal::label(name)
            };
            push_field(&mut self.field_path, &label);
            let mut value = self.field_value(first.labels, first.value)?;
            for expr in exprs {
                if value.kind_mismatch {
                    break;
                }
                let incoming = self.field_value(expr.labels, expr.value)?;
                self.merge(&mut value, incoming);
            }
            let value = self.resolve(value)?;
            if !hidden {
                resolved.insert(name.to_owned(), value);
            }
            self.field_path.truncate(path_len);
        }
        Ok(resolved)
    }

    fn resolve(&mut self, value: Value<'a>) -> Result<ModValue, LoaderError> {
        let Value {
            data,
            conflicts,
            kind_mismatch,
            ..
        } = value;
        if kind_mismatch {
            return self.finish_conflicts(conflicts, None);
        }
        match data {
            Data::Struct(fields) => Ok(ModValue::Struct(self.resolve_fields(fields)?)),
            Data::List { items, .. } => {
                let path_len = self.field_path.len();
                let mut values = Vec::with_capacity(items.len());
                for (index, item) in items.into_iter().enumerate() {
                    push_field(&mut self.field_path, &index.to_string());
                    let item = self.resolve(item);
                    self.field_path.truncate(path_len);
                    match item {
                        Ok(item) => values.push(item),
                        Err(LoaderError::PlainDiagnostic(message)) => {
                            return self.finish_conflicts(conflicts, Some(message));
                        }
                        Err(error) => return Err(error),
                    }
                }
                if !conflicts.is_empty() {
                    return self.finish_conflicts(conflicts, None);
                }
                Ok(ModValue::List(values))
            }
            Data::Scalar(value) if conflicts.is_empty() => Ok(value),
            Data::Scalar(_) => self.finish_conflicts(conflicts, None),
        }
    }

    fn value(&mut self, id: ExprId) -> Result<Value<'a>, LoaderError> {
        let data = match self.arena.expr(id) {
            Expr::Struct(body) => {
                return self.fields(self.arena.decl_list(body.decls), body.span);
            }
            Expr::List(list) => {
                let exprs = self.arena.expr_list(list.elems);
                let items = exprs
                    .iter()
                    .map(|&id| self.value(id))
                    .collect::<Result<_, _>>()?;
                Data::List {
                    items,
                    len: exprs.len(),
                }
            }
            _ => Data::Scalar(self.literal(id)?),
        };
        Ok(Value::new(Origin::Expr(id), data))
    }

    fn literal(&self, id: ExprId) -> Result<ModValue, LoaderError> {
        let value = match self.arena.expr(id) {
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

    fn merge(&self, existing: &mut Value<'a>, mut incoming: Value<'a>) {
        if existing.kind_mismatch {
            return;
        }
        existing.conflicts.append(&mut incoming.conflicts);
        if incoming.kind_mismatch {
            existing.kind_mismatch = true;
            return;
        }
        match (&mut existing.data, &mut incoming.data) {
            (Data::Struct(existing), Data::Struct(incoming)) => {
                extend_fields(existing, std::mem::take(incoming));
            }
            (
                Data::List { items, len },
                Data::List {
                    items: incoming_items,
                    len: incoming_len,
                },
            ) => {
                if len != incoming_len {
                    let mut lengths = [*len, *incoming_len];
                    lengths.sort_unstable();
                    let [a, b] = lengths;
                    existing.conflicts.push(Conflict {
                        message: format!("incompatible list lengths ({a} and {b})"),
                        spans: [self.span(incoming.origin); 2],
                    });
                }
                for (index, incoming) in incoming_items.drain(..).enumerate() {
                    if let Some(item) = items.get_mut(index) {
                        self.merge(item, incoming);
                    } else {
                        items.push(incoming);
                    }
                }
            }
            (Data::Scalar(left), Data::Scalar(right)) if left == right => {}
            (Data::Scalar(ModValue::Number(left)), Data::Scalar(ModValue::Number(right)))
                if equal_numbers(left, right) => {}
            _ => {
                let (a, a_kind) = self.describe(existing);
                let (b, b_kind) = self.describe(&incoming);
                existing.kind_mismatch = a_kind != b_kind;
                let message = if existing.kind_mismatch {
                    format!(
                        "conflicting values {a} and {b} (mismatched types {a_kind} and {b_kind})"
                    )
                } else {
                    format!("conflicting values {b} and {a}")
                };
                let mut spans = [self.span(existing.origin), self.span(incoming.origin)];
                spans.sort_by_key(|span| span.start);
                existing.conflicts.push(Conflict { message, spans });
            }
        }
    }

    fn span(&self, origin: Origin<'_>) -> Span {
        match origin {
            Origin::Expr(id) => self.arena.expr(id).span(),
            Origin::Struct(span, _) => span,
            Origin::Chain(labels, _) => labels[0].span,
        }
    }

    fn describe(&self, value: &Value<'_>) -> (String, &'static str) {
        match value.origin {
            Origin::Struct(_, decls) => (self.struct_text(decls), "struct"),
            Origin::Chain(labels, id) => (
                format!("{{{}}}", self.field_text(labels, id).unwrap_or_default()),
                "struct",
            ),
            Origin::Expr(id) => match &value.data {
                Data::Scalar(scalar) => value_for_diagnostic(scalar),
                _ => (self.expr_text(id), "list"),
            },
        }
    }

    fn finish_conflicts(
        &self,
        mut conflicts: Vec<Conflict>,
        child: Option<String>,
    ) -> Result<ModValue, LoaderError> {
        // Go sorts conflicts without a primary position by message, and list
        // length errors by their primary position (the incoming list).
        let primary = |c: &Conflict| {
            let [first, second] = c.spans;
            (first.start == second.start).then_some(first.start)
        };
        conflicts.sort_by(|a, b| {
            primary(a)
                .cmp(&primary(b))
                .then_with(|| a.message.cmp(&b.message))
        });
        conflicts.dedup_by(|a, b| primary(a) == primary(b) && a.message == b.message);
        let mut messages: Vec<_> = child.into_iter().collect();
        for conflict in conflicts {
            messages.push(self.diagnostic(conflict));
        }
        Err(LoaderError::PlainDiagnostic(messages.join("\n")))
    }

    #[expect(
        clippy::needless_pass_by_value,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    fn diagnostic(&self, conflict: Conflict) -> String {
        let mut diagnostic = String::new();
        if !self.field_path.is_empty() {
            let _ = write!(diagnostic, "{}: ", self.field_path);
        }
        let _ = write!(
            diagnostic,
            "invalid module file syntax: {}:",
            conflict.message
        );
        let [first, second] = conflict.spans;
        let _ = write!(diagnostic, "\n    {}", self.position(first));
        if first.start != second.start {
            let _ = write!(diagnostic, "\n    {}", self.position(second));
        }
        diagnostic
    }

    fn position(&self, span: Span) -> String {
        location(self.path, self.source, span.start as usize)
    }

    // Go prints the source struct's conjuncts, including the embedding and
    // fields that may not appear in the decoded data (such as optional fields).
    fn struct_text(&self, decls: &[DeclId]) -> String {
        let values = decls
            .iter()
            .filter_map(|decl| match self.arena.decl(*decl) {
                Decl::Field(id) => {
                    let field = self.arena.field(*id);
                    self.field_text(self.arena.field_labels(field.labels), field.value)
                }
                Decl::Embedding(embedding) => match embedding.kind {
                    EmbeddingKind::Expr(expr) => Some(self.expr_text(expr)),
                    EmbeddingKind::Comprehension(_) => None,
                },
                _ => None,
            });
        format!("{{{}}}", values.collect::<Vec<_>>().join(","))
    }

    fn field_text(&self, labels: &[FieldLabel], id: ExprId) -> Option<String> {
        let mut value = self.expr_text(id);
        let indexed = labels.iter().enumerate().rev();
        for (index, label) in indexed {
            let name = match label.kind {
                FieldLabelKind::Ident(ident) => self.arena.str(ident.name).to_owned(),
                FieldLabelKind::String(text) => literal::label(self.arena.str(text.value)),
                _ => return None,
            };
            let constraint = match label.constraint {
                FieldConstraint::None => "",
                FieldConstraint::Optional => "?",
                FieldConstraint::Required => "!",
            };
            value = format!("{name}{constraint}:{value}");
            if index > 0 {
                value = format!("{{{value}}}");
            }
        }
        Some(value)
    }

    fn expr_text(&self, id: ExprId) -> String {
        match self.arena.expr(id) {
            Expr::Struct(body) => self.struct_text(self.arena.decl_list(body.decls)),
            Expr::List(list) => {
                let values = self
                    .arena
                    .expr_list(list.elems)
                    .iter()
                    .map(|&id| self.expr_text(id));
                format!("[{}]", values.collect::<Vec<_>>().join(","))
            }
            expr => self.literal(id).map_or_else(
                |_| self.source[expr.span().start as usize..expr.span().end as usize].to_owned(),
                |value| value_for_diagnostic(&value).0,
            ),
        }
    }

    fn error(&self, message: String) -> LoaderError {
        LoaderError::InvalidModuleFile {
            path: self.path.to_path_buf(),
            message,
            span: None,
        }
    }
}

fn equal_numbers(left: &str, right: &str) -> bool {
    matches!(
        (parse_cue_number(left), parse_cue_number(right)),
        (Ok(left), Ok(right)) if left == right
    )
}

fn push_field(path: &mut String, label: &str) {
    if !path.is_empty() {
        path.push('.');
    }
    path.push_str(label);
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
    let line = before.split(|&byte| byte == b'\n').count();
    let column = offset
        - before
            .iter()
            .rposition(|&byte| byte == b'\n')
            .map_or(0, |pos| pos + 1)
        + 1;
    (line, column)
}

struct SyntaxErrorArgs<'a0, 'a1, 'a2> {
    path: &'a0 Path,
    source: &'a1 str,
    offset: usize,
    message: &'a2 str,
}

fn syntax_error(
    SyntaxErrorArgs {
        path,
        source,
        offset,
        message,
    }: SyntaxErrorArgs<'_, '_, '_>,
) -> String {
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
    number_errors: Vec<(Span, String)>,
    value: Vec<(Span, String)>,
    field_path: String,
    list_indices: SmallVec<[(usize, usize); 4]>,
    required: Vec<(String, Span)>,
    present: Option<BTreeSet<String>>,
}

struct DataModeCheckSignArgs<'a0> {
    span: Span,
    sign: char,
    operand: &'a0 Expr,
    active: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Active {
    Yes,
    No,
}

impl DataMode<'_> {
    fn disallow(&mut self, span: Span, kind: &str) {
        self.syntax
            .push((span, format!("{kind} not allowed in data mode")));
    }

    fn decls(&mut self, decls: &[DeclId], active: Active) {
        let active = matches!(active, Active::Yes);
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
                        push_field(&mut self.field_path, &name);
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
                    self.expr(
                        self.arena.expr(field.value),
                        if active { Active::Yes } else { Active::No },
                    );
                    self.field_path.truncate(path_len);
                }
                Decl::Ellipsis(ellipsis) => self.disallow(ellipsis.span, "ellipsis"),
                Decl::Let(binding) => self.disallow(binding.span, "references"),
                Decl::Embedding(embedding) => match &embedding.kind {
                    EmbeddingKind::Expr(expr) => self.expr(
                        self.arena.expr(*expr),
                        if active { Active::Yes } else { Active::No },
                    ),
                    EmbeddingKind::Comprehension(comp) => self.disallow(comp.span, "expressions"),
                },
                Decl::Attr(_) | Decl::Bad(_) => {}
            }
        }
    }

    fn expr(&mut self, expr: &Expr, active: Active) {
        let active = matches!(active, Active::Yes);
        let span = expr.span();
        match expr {
            Expr::Struct(body) => {
                if body.closed_hash && !self.open_lists {
                    self.syntax.push((
                        span,
                        "closed literals require @experiment(openlists)".into(),
                    ));
                } else {
                    self.decls(
                        self.arena.decl_list(body.decls),
                        if active { Active::Yes } else { Active::No },
                    );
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
                    self.list_indices.push((path_len, self.field_path.len()));
                    self.expr(
                        self.arena.expr(*elem),
                        if active { Active::Yes } else { Active::No },
                    );
                    self.list_indices.pop();
                    self.field_path.truncate(path_len);
                }
                if let Some(ellipsis) = list.ellipsis {
                    self.disallow(ellipsis.span, "ellipsis");
                }
            }
            Expr::Int(value) => self.check_number(value.raw, span),
            Expr::Float(value) => self.check_number(value.raw, span),
            Expr::String(_) | Expr::Bytes(_) | Expr::Bool { .. } | Expr::Null(_) | Expr::Bad(_) => {
            }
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
                    self.check_sign(DataModeCheckSignArgs {
                        span,
                        sign,
                        operand: self.arena.expr(*expr),
                        active,
                    });
                }
                UnaryOp::Default => self.disallow(span, "default values"),
                UnaryOp::Lt
                | UnaryOp::Le
                | UnaryOp::Gt
                | UnaryOp::Ge
                | UnaryOp::Ne
                | UnaryOp::Match
                | UnaryOp::NotMatch => self.disallow(span, "constraints"),
                UnaryOp::Not => self.disallow(span, "expressions"),
            },
            _ => self.disallow(span, "expressions"),
        }
    }

    fn check_sign(
        &mut self,
        DataModeCheckSignArgs {
            span,
            sign,
            operand,
            active,
        }: DataModeCheckSignArgs<'_>,
    ) {
        let (literal, kind) = match operand {
            Expr::Int(value) => return self.check_number(value.raw, value.span),
            Expr::Float(value) => return self.check_number(value.raw, value.span),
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

    fn check_number(&mut self, raw: StrId, span: Span) {
        let raw = self.arena.str(raw);
        let range_error = check_cue_decimal_range(raw).err();
        if range_error.is_none() && !literal::has_fractional_scaled_value(raw) {
            return;
        }
        // Number parsing errors refer to enclosing field labels without list indices.
        let mut field = String::new();
        let mut start = 0;
        for &(before, after) in &self.list_indices {
            field.push_str(&self.field_path[start..before]);
            start = after;
        }
        field.push_str(&self.field_path[start..]);
        let field = field.trim_start_matches('.');
        let mut message = String::new();
        if !field.is_empty() {
            let _ = write!(message, "{field}: ");
        }
        message.push_str("invalid module file syntax: ");
        if let Some(err) = range_error {
            let _ = write!(message, "{err}");
        } else {
            message.push_str("parse error: number cannot be represented as int");
        }
        self.number_errors.push((span, message));
    }
}
