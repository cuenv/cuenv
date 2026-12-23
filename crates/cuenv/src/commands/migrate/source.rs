//! What the CUE source of a project says about its old `env`.
//!
//! The command rewrites source text by byte span, so everything it does not
//! touch (comments, formatting, other fields) stays as written. The parser
//! only has to find three things: the `env` declarations, the `contexts`
//! entries that go away, and a place to add the pulls.

use super::legacy::Arm;
use rscue_core::{FileId, Span, VecDiagnosticSink};
use rscue_parser::{
    AstArena, BinaryOp, Comment, Decl, DeclId, EmbeddingKind, Expr, ExprId, FieldId, FieldLabel,
    FieldLabelKind, File, Selector, parse_file,
};
use std::fmt::Write as _;

/// A reference to the old project-level `env`, such as `env.CLOUDFLARE_ACCOUNT_ID`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct EnvRef {
    /// Byte offsets of the reference.
    pub(super) start: usize,
    pub(super) end: usize,
    /// The 1-based line.
    pub(super) line: usize,
    /// The variable selected, or `None` for any other use of `env`.
    pub(super) name: Option<String>,
}

/// Collects the references to a top-level `env`.
struct EnvRefs<'file> {
    text: &'file str,
    found: Vec<EnvRef>,
}

impl EnvRefs<'_> {
    fn is_env(arena: &AstArena, id: ExprId) -> Option<Span> {
        match arena.expr(id) {
            Expr::Ident(ident) if arena.str(ident.name) == "env" => Some(ident.span),
            _ => None,
        }
    }
}

impl rscue_parser::visit::AstVisitor for EnvRefs<'_> {
    fn visit_expr(&mut self, arena: &AstArena, id: ExprId) {
        match arena.expr(id) {
            Expr::Selector { base, sel, span } if Self::is_env(arena, *base).is_some() => {
                let name = match sel {
                    Selector::Ident(ident) => Some(arena.str(ident.name).to_string()),
                    Selector::String(_) => None,
                };
                self.found.push(EnvRef {
                    start: span.start as usize,
                    end: span.end as usize,
                    line: line_of(self.text, span.start as usize),
                    name,
                });
                return;
            }
            Expr::Ident(ident) if arena.str(ident.name) == "env" => {
                self.found.push(EnvRef {
                    start: ident.span.start as usize,
                    end: ident.span.end as usize,
                    line: line_of(self.text, ident.span.start as usize),
                    name: None,
                });
                return;
            }
            _ => {}
        }
        rscue_parser::visit::walk_expr(self, arena, id);
    }
}

/// A context of `state.s3.context` and the credential fields it sets.
type ContextEntry = (String, Vec<(String, ExprId)>);

/// A source file, parsed.
pub(super) struct SourceFile {
    text: String,
    arena: AstArena,
    file: File,
}

/// The 1-based line of the first `pipelines:` declaration of `text` whose
/// `tasks` list has an entry that is not a quoted name, which is where a task
/// is written inline.
pub(super) fn inline_pipeline_task_line(text: &str) -> Option<usize> {
    let lines: Vec<&str> = text.lines().collect();
    lines.iter().enumerate().find_map(|(index, line)| {
        if !line.contains("pipelines:") {
            return None;
        }
        let window = &lines[index..lines.len().min(index + 16)];
        let start = window.iter().position(|next| next.contains("tasks:"))?;
        let mut entries = window[start..].iter();
        let first = entries.next()?;
        let after = first.split_once("tasks:").map_or("", |(_, rest)| rest);
        let mut pieces: Vec<&str> = vec![after.trim().trim_start_matches('[')];
        if !after.contains(']') {
            for next in entries {
                if next.contains(']') {
                    break;
                }
                pieces.push(next.trim());
            }
        }
        pieces
            .iter()
            .any(|piece| {
                piece
                    .chars()
                    .next()
                    .is_some_and(|c| c == '_' || c == '{' || c.is_ascii_alphabetic())
            })
            .then_some(index + 1)
    })
}

/// Something in a file the command cannot rewrite, with where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Problem {
    /// The 1-based line.
    pub(super) line: usize,
    /// What is wrong.
    pub(super) message: String,
}

/// One variable written in an old `env` declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Leaf {
    /// `NAME: value` somewhere under `env`.
    Variable {
        /// Where it sits.
        arm: Arm,
        /// The variable.
        name: String,
        /// The value as written, without `{value: ..., policies: ...}`.
        value: String,
        /// Whether the source wrapped the value with policies.
        policies_form: bool,
        /// Comments on the lines above.
        comments: Vec<String>,
        /// A comment after it on the same line.
        trailing: Option<String>,
        /// The line it starts on.
        line: usize,
    },
    /// `env.context.NAME: expression`: a whole context set by a reference.
    WholeContext {
        /// The context.
        context: String,
        /// The expression as written.
        value: String,
        /// The line it starts on.
        line: usize,
    },
}

/// An `env:` declaration of a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct EnvDecl {
    /// First byte of the declaration.
    pub(super) start: usize,
    /// One past its last byte.
    pub(super) end: usize,
    /// The indentation of the line it starts on.
    pub(super) indent: String,
    /// The line it starts on.
    pub(super) line: usize,
    /// What it sets.
    pub(super) leaves: Vec<Leaf>,
    /// Comments inside it that belong to no variable, so they are kept.
    pub(super) loose_comments: Vec<String>,
    /// What cannot be rewritten.
    pub(super) problems: Vec<Problem>,
}

/// A `contexts` entry to delete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ContextDecl {
    /// First byte of the declaration, at the start of its line.
    pub(super) start: usize,
    /// One past its last byte, with the line break.
    pub(super) end: usize,
    /// The context.
    pub(super) name: String,
}

/// Where lines can be added to the struct that holds the project's fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Anchor {
    /// Where the text goes.
    pub(super) offset: usize,
    /// The indentation of each line.
    pub(super) indent: String,
    /// Whether a line break has to come first.
    pub(super) break_first: bool,
}

/// What the parser found.
#[derive(Debug, Default)]
pub(super) struct Findings {
    /// The `env` declarations.
    pub(super) env_decls: Vec<EnvDecl>,
    /// The `contexts` entries naming a context.
    pub(super) context_decls: Vec<ContextDecl>,
    /// Where the pulls go: the struct the first `env` declaration is in,
    /// else the project struct, else the end of the file.
    pub(super) anchor: Option<Anchor>,
    /// Whether the file declares the project struct or fields of one.
    pub(super) is_project: bool,
    /// The name the file imports the schema as; `schema` when the file does
    /// not import it yet (see `import_at`).
    pub(super) schema_alias: Option<String>,
    /// Where `import "github.com/cuenv/cuenv/schema"` goes, when the file does
    /// not import the schema.
    pub(super) import_at: Option<usize>,
    /// Where `vars` must be declared outside a conditional, so that the rest
    /// of the package can refer to it: the start of the top-level
    /// comprehension that holds every `env` of the file. Empty when the file
    /// declares one unconditionally.
    pub(super) hoist_vars_at: Option<usize>,
    /// References to the old `env` in expressions.
    pub(super) env_refs: Vec<EnvRef>,
}

impl SourceFile {
    /// Parse `text`.
    ///
    /// # Errors
    ///
    /// Returns the first syntax error.
    pub(super) fn parse(text: String) -> Result<Self, String> {
        let mut sink = VecDiagnosticSink::new();
        let (file, arena) = parse_file(FileId::new(0), &text, &mut sink);
        if rscue_core::DiagnosticSink::has_errors(&sink) {
            let first = sink
                .diagnostics()
                .iter()
                .find(|d| d.severity == rscue_core::Severity::Error)
                .map_or_else(
                    || "syntax error".to_string(),
                    |d| {
                        format!(
                            "line {}: {}",
                            line_of(&text, d.span.start as usize),
                            d.message
                        )
                    },
                );
            return Err(first);
        }
        Ok(Self { text, arena, file })
    }

    /// The package the file declares.
    pub(super) fn package(&self) -> Option<String> {
        self.file
            .package
            .map(|clause| self.arena.str(clause.name.name).to_string())
    }

    /// The source text.
    pub(super) fn text(&self) -> &str {
        &self.text
    }

    /// Find the `env` declarations, the `contexts` entries to delete and the
    /// anchor, among the names of contexts to delete.
    pub(super) fn find(&self, delete_contexts: &[String]) -> Findings {
        let mut findings = Findings {
            schema_alias: self.schema_alias(),
            ..Findings::default()
        };
        if findings.schema_alias.is_none() {
            findings.schema_alias = Some("schema".to_string());
            findings.import_at = self.package_line_end();
        }
        let mut refs = EnvRefs {
            text: &self.text,
            found: Vec::new(),
        };
        rscue_parser::visit::walk_file(&mut refs, &self.arena, &self.file);
        findings.env_refs = refs.found;
        let top = self.arena.decl_list(self.file.decls).to_vec();
        let mut walk = Walk {
            file: self,
            delete_contexts,
            findings: &mut findings,
            project_struct: None,
            conditional: 0,
            hoist: None,
        };
        walk.decls(&top, Level::Top);
        let project_struct = walk.project_struct;
        let (conditional, hoist) = (walk.conditional, walk.hoist);
        if conditional == findings.env_decls.len() {
            findings.hoist_vars_at = hoist;
        }
        findings.is_project = project_struct.is_some()
            || top
                .iter()
                .any(|decl| self.field_named(*decl, "name").is_some());
        if findings.anchor.is_none() {
            findings.anchor = Some(match project_struct {
                Some(span) => self.anchor_in(span),
                None => Anchor {
                    offset: self.text.len(),
                    indent: String::new(),
                    break_first: !self.text.ends_with('\n'),
                },
            });
        }
        findings
    }

    /// The offset just past the line with the package clause.
    fn package_line_end(&self) -> Option<usize> {
        let clause = self.file.package?;
        let at = rscue_core::Spanned::span(&clause).end as usize;
        Some(
            self.text[at..]
                .find('\n')
                .map_or(self.text.len(), |newline| at + newline),
        )
    }

    fn schema_alias(&self) -> Option<String> {
        self.arena
            .import_decls(self.file.imports)
            .iter()
            .flat_map(|id| {
                let decl = self.arena.import_decl(*id);
                self.arena.import_specs(decl.specs).to_vec()
            })
            .map(|spec| *self.arena.import_spec(spec))
            .find(|spec| self.arena.str(spec.path).ends_with("cuenv/schema"))
            .map(|spec| {
                spec.alias.map_or_else(
                    || "schema".to_string(),
                    |alias| self.arena.str(alias.name).to_string(),
                )
            })
    }

    fn field_named(&self, decl: DeclId, name: &str) -> Option<FieldId> {
        let Decl::Field(id) = self.arena.decl(decl) else {
            return None;
        };
        let labels = self.arena.field_labels(self.arena.field(*id).labels);
        (labels
            .first()
            .and_then(|label| self.label_name(label))
            .as_deref()
            == Some(name))
        .then_some(*id)
    }

    fn label_name(&self, label: &FieldLabel) -> Option<String> {
        if label.constraint != rscue_parser::FieldConstraint::None || label.prefix_alias.is_some() {
            return None;
        }
        match label.kind {
            FieldLabelKind::Ident(ident) => Some(self.arena.str(ident.name).to_string()),
            FieldLabelKind::String(lit) => Some(self.arena.str(lit.value).to_string()),
            _ => None,
        }
    }

    fn anchor_in(&self, span: Span) -> Anchor {
        let close = (span.end as usize).saturating_sub(1);
        let line_start = self.text[..close].rfind('\n').map_or(0, |at| at + 1);
        let before = &self.text[line_start..close];
        if before.chars().all(|c| c == ' ' || c == '\t') {
            Anchor {
                offset: line_start,
                indent: format!("{before}\t"),
                break_first: false,
            }
        } else {
            let own = indent_of(&self.text, line_start);
            Anchor {
                offset: close,
                indent: format!("{own}\t"),
                break_first: true,
            }
        }
    }

    fn comments(&self) -> &[Comment] {
        self.arena.comments(self.file.comments)
    }
}

struct Walk<'file> {
    file: &'file SourceFile,
    delete_contexts: &'file [String],
    findings: &'file mut Findings,
    project_struct: Option<Span>,
    /// How many `env` declarations are inside top-level comprehensions.
    conditional: usize,
    /// The start of the first such comprehension.
    hoist: Option<usize>,
}

/// Where a declaration is: at the top of the file or inside a struct.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Level {
    Top,
    Nested,
}

impl Walk<'_> {
    fn decls(&mut self, decls: &[DeclId], level: Level) {
        for decl in decls {
            match self.file.arena.decl(*decl).clone() {
                Decl::Field(id) => self.field(id),
                Decl::Embedding(embedding) => match embedding.kind {
                    EmbeddingKind::Expr(expr) => self.expr(expr),
                    EmbeddingKind::Comprehension(comprehension) => {
                        let before = self.findings.env_decls.len();
                        self.expr(comprehension.body);
                        if level == Level::Top && self.findings.env_decls.len() > before {
                            self.conditional += self.findings.env_decls.len() - before;
                            self.hoist.get_or_insert(embedding.span.start as usize);
                        }
                    }
                },
                _ => {}
            }
        }
    }

    fn expr(&mut self, id: ExprId) {
        match self.file.arena.expr(id).clone() {
            Expr::Binary {
                op: BinaryOp::And,
                lhs,
                rhs,
                ..
            } => {
                self.expr(lhs);
                self.expr(rhs);
            }
            Expr::Paren { inner, .. } => self.expr(inner),
            Expr::Struct(literal) => {
                if self.project_struct.is_none() {
                    self.project_struct = Some(literal.span);
                }
                let decls = self.file.arena.decl_list(literal.decls).to_vec();
                self.decls(&decls, Level::Nested);
                if self.findings.anchor.is_none()
                    && self.findings.env_decls.iter().any(|d| {
                        d.start >= literal.span.start as usize && d.end <= literal.span.end as usize
                    })
                {
                    self.findings.anchor = Some(self.file.anchor_in(literal.span));
                }
            }
            _ => {}
        }
    }

    fn field(&mut self, id: FieldId) {
        let file = self.file;
        let field = file.arena.field(id).clone();
        let labels = file.arena.field_labels(field.labels).to_vec();
        let Some(first) = labels.first().and_then(|label| file.label_name(label)) else {
            return;
        };
        if first == "env" {
            self.findings.env_decls.push(self.env_decl(&field, &labels));
        } else if first == "contexts" {
            self.contexts(&field, &labels);
        }
    }

    fn contexts(&mut self, field: &rscue_parser::Field, labels: &[FieldLabel]) {
        let file = self.file;
        if let Some(name) = labels.get(1).and_then(|label| file.label_name(label)) {
            if self.delete_contexts.contains(&name) {
                self.findings
                    .context_decls
                    .push(file.whole_lines(field.span, name));
            }
            return;
        }
        if let Expr::Struct(literal) = file.arena.expr(field.value).clone() {
            for decl in file.arena.decl_list(literal.decls).to_vec() {
                let Decl::Field(inner) = file.arena.decl(decl).clone() else {
                    continue;
                };
                let inner = file.arena.field(inner).clone();
                let inner_labels = file.arena.field_labels(inner.labels).to_vec();
                if let Some(name) = inner_labels
                    .first()
                    .and_then(|label| file.label_name(label))
                    && self.delete_contexts.contains(&name)
                {
                    self.findings
                        .context_decls
                        .push(file.whole_lines(inner.span, name));
                }
            }
        }
    }

    fn env_decl(&self, field: &rscue_parser::Field, labels: &[FieldLabel]) -> EnvDecl {
        let file = self.file;
        let start = field.span.start as usize;
        let end = field.span.end as usize;
        let mut decl = EnvDecl {
            start,
            end,
            indent: indent_of(&file.text, start),
            line: line_of(&file.text, start),
            leaves: Vec::new(),
            loose_comments: Vec::new(),
            problems: Vec::new(),
        };
        let mut claimed = Vec::new();
        let mut reader = Reader {
            file,
            decl_start: start,
            claimed: &mut claimed,
        };
        let names: Vec<(String, Span)> = labels[1..]
            .iter()
            .filter_map(|label| file.label_name(label).map(|name| (name, label.span)))
            .collect();
        if names.len() != labels.len() - 1 {
            decl.problems.push(Problem {
                line: decl.line,
                message: "a label under `env` is not a plain name".to_string(),
            });
            return decl;
        }
        let path: Vec<String> = names.into_iter().map(|(name, _)| name).collect();
        reader.read(
            &Position {
                state: &State::Root,
                path: &path,
            },
            Entry {
                value: field.value,
                span: field.span,
            },
            &mut decl,
        );
        let claimed_spans = claimed;
        decl.loose_comments = file
            .comments()
            .iter()
            .filter(|c| (c.span.start as usize) >= start && (c.span.end as usize) <= end)
            .filter(|c| !claimed_spans.contains(&(c.span.start as usize)))
            .map(|c| file.arena.str(c.text).trim_end().to_string())
            .collect();
        decl
    }
}

// =============================================================================
// Reading an env declaration
// =============================================================================

#[derive(Debug, Clone)]
enum State {
    Root,
    Environments,
    EnvironmentArm(String),
    Contexts,
    Context(String),
    ContextEnvironments(String),
    ContextEnvironmentArm(String, String),
}

struct Reader<'run> {
    file: &'run SourceFile,
    decl_start: usize,
    claimed: &'run mut Vec<usize>,
}

enum Step {
    State(State),
    Variable(Arm, String),
}

fn step(state: &State, label: &str) -> Step {
    match state {
        State::Root => match label {
            "environment" => Step::State(State::Environments),
            "context" => Step::State(State::Contexts),
            name => Step::Variable(Arm::Base, name.to_string()),
        },
        State::Environments => Step::State(State::EnvironmentArm(label.to_string())),
        State::EnvironmentArm(environment) => {
            Step::Variable(Arm::Environment(environment.clone()), label.to_string())
        }
        State::Contexts => Step::State(State::Context(label.to_string())),
        State::Context(context) => match label {
            "environment" => Step::State(State::ContextEnvironments(context.clone())),
            name => Step::Variable(
                Arm::Context {
                    name: context.clone(),
                    environment: None,
                },
                name.to_string(),
            ),
        },
        State::ContextEnvironments(context) => Step::State(State::ContextEnvironmentArm(
            context.clone(),
            label.to_string(),
        )),
        State::ContextEnvironmentArm(context, environment) => Step::Variable(
            Arm::Context {
                name: context.clone(),
                environment: Some(environment.clone()),
            },
            label.to_string(),
        ),
    }
}

/// Where a read is in `env`: the state of the labels read so far and the
/// labels still to read.
struct Position<'a> {
    state: &'a State,
    path: &'a [String],
}

/// A field's value and the span of the field that holds it.
#[derive(Clone, Copy)]
struct Entry {
    value: ExprId,
    span: Span,
}

/// A variable found under `env`, and the arm it sets.
struct Variable {
    arm: Arm,
    name: String,
}

impl Reader<'_> {
    /// Read a field whose labels still to read are `at.path` and whose value
    /// is `entry.value`.
    fn read(&mut self, at: &Position, entry: Entry, decl: &mut EnvDecl) {
        let Some((label, rest)) = at.path.split_first() else {
            self.read_container(at.state, entry.value, decl);
            return;
        };
        match step(at.state, label) {
            Step::State(next) => self.read(
                &Position {
                    state: &next,
                    path: rest,
                },
                entry,
                decl,
            ),
            Step::Variable(arm, name) => {
                if !rest.is_empty() {
                    decl.problems.push(Problem {
                        line: line_of(&self.file.text, entry.span.start as usize),
                        message: format!("`env` has fields below the variable `{name}`"),
                    });
                    return;
                }
                self.leaf(Variable { arm, name }, entry, decl);
            }
        }
    }

    fn read_container(&mut self, state: &State, value: ExprId, decl: &mut EnvDecl) {
        let file = self.file;
        if let Expr::Struct(literal) = file.arena.expr(value).clone() {
            for member in file.arena.decl_list(literal.decls).to_vec() {
                match file.arena.decl(member).clone() {
                    Decl::Field(id) => {
                        let field = file.arena.field(id).clone();
                        let labels = file.arena.field_labels(field.labels).to_vec();
                        let names: Option<Vec<String>> =
                            labels.iter().map(|l| file.label_name(l)).collect();
                        match names {
                            Some(path) => {
                                self.read(
                                    &Position { state, path: &path },
                                    Entry {
                                        value: field.value,
                                        span: field.span,
                                    },
                                    decl,
                                );
                            }
                            None => decl.problems.push(Problem {
                                line: line_of(&file.text, field.span.start as usize),
                                message: "a label under `env` is not a plain name".to_string(),
                            }),
                        }
                    }
                    Decl::Attr(_) => {}
                    other => {
                        let span = other.resolve_span(&file.arena);
                        decl.problems.push(Problem {
                            line: line_of(&file.text, span.start as usize),
                            message: "`env` holds a let, embedding or comprehension; write the variables out".to_string(),
                        });
                    }
                }
            }
        } else {
            let span = expr_span(&file.arena, value);
            let text = file.text[span.start as usize..span.end as usize].to_string();
            let line = line_of(&file.text, span.start as usize);
            match state {
                State::Context(context) => decl.leaves.push(Leaf::WholeContext {
                    context: context.clone(),
                    value: text,
                    line,
                }),
                _ => decl.problems.push(Problem {
                    line,
                    message: "this part of `env` is not a struct written out here; its variables cannot be rewritten".to_string(),
                }),
            }
        }
    }

    fn leaf(&mut self, variable: Variable, entry: Entry, decl: &mut EnvDecl) {
        let Variable { arm, name } = variable;
        let field_span = entry.span;
        let file = self.file;
        let line = line_of(&file.text, field_span.start as usize);
        let (value_text, policies_form) = match self.policies_value(entry.value) {
            Ok(found) => found,
            Err(message) => {
                decl.problems.push(Problem { line, message });
                return;
            }
        };
        let comments = self.leading_comments(field_span.start as usize);
        let trailing = self.trailing_comment(field_span.end as usize);
        decl.leaves.push(Leaf::Variable {
            arm,
            name,
            value: value_text,
            policies_form,
            comments,
            trailing,
            line,
        });
    }

    /// The text of the value, unwrapped from `{value: ..., policies: ...}`.
    fn policies_value(&self, id: ExprId) -> Result<(String, bool), String> {
        let file = self.file;
        let text_of = |expr: ExprId| {
            let span = expr_span(&file.arena, expr);
            file.text[span.start as usize..span.end as usize].to_string()
        };
        match file.arena.expr(id).clone() {
            Expr::Struct(literal) => {
                let mut value = None;
                let mut others = false;
                let mut has_policies = false;
                for member in file.arena.decl_list(literal.decls).to_vec() {
                    let Decl::Field(field_id) = file.arena.decl(member).clone() else {
                        others = true;
                        continue;
                    };
                    let field = file.arena.field(field_id).clone();
                    let labels = file.arena.field_labels(field.labels).to_vec();
                    match labels
                        .first()
                        .and_then(|l| file.label_name(l))
                        .filter(|_| labels.len() == 1)
                        .as_deref()
                    {
                        Some("value") => value = Some(field.value),
                        Some("policies") => has_policies = true,
                        _ => others = true,
                    }
                }
                match (value, has_policies, others) {
                    (Some(value), _, false) => Ok((text_of(value), true)),
                    (None, true, false) => {
                        Err("a variable with `policies` and no `value`".to_string())
                    }
                    _ => Ok((text_of(id), false)),
                }
            }
            Expr::Binary {
                op: BinaryOp::And,
                lhs,
                rhs,
                ..
            } if self.is_policies_type(lhs) || self.is_policies_type(rhs) => {
                let literal = if self.is_policies_type(lhs) { rhs } else { lhs };
                match self.policies_value(literal) {
                    Ok((text, _)) => Ok((text, true)),
                    Err(error) => Err(error),
                }
            }
            _ => Ok((text_of(id), false)),
        }
    }

    fn is_policies_type(&self, id: ExprId) -> bool {
        match self.file.arena.expr(id) {
            Expr::Selector {
                sel: Selector::Ident(ident),
                ..
            } => self.file.arena.str(ident.name) == "#EnvironmentVariableWithPolicies",
            _ => false,
        }
    }

    /// Comments that sit alone on the lines directly above `offset`, oldest
    /// first, from inside the declaration. They are claimed.
    fn leading_comments(&mut self, offset: usize) -> Vec<String> {
        let file = self.file;
        let mut found: Vec<(usize, String)> = Vec::new();
        let mut edge = line_start(&file.text, offset);
        while let Some(previous) = file
            .comments()
            .iter()
            .find(|c| {
                let end = c.span.end as usize;
                end <= edge
                    && file.text[end..edge].chars().all(char::is_whitespace)
                    && (c.span.start as usize) >= self.decl_start
                    && self.only_whitespace_before(c.span.start as usize)
                    && !self.claimed.contains(&(c.span.start as usize))
            })
            .copied()
        {
            self.claimed.push(previous.span.start as usize);
            found.push((
                previous.span.start as usize,
                file.arena.str(previous.text).trim_end().to_string(),
            ));
            edge = line_start(&file.text, previous.span.start as usize);
        }
        found.sort_by_key(|(at, _)| *at);
        found.into_iter().map(|(_, text)| text).collect()
    }

    fn only_whitespace_before(&self, offset: usize) -> bool {
        let start = line_start(&self.file.text, offset);
        self.file.text[start..offset]
            .chars()
            .all(|c| c == ' ' || c == '\t')
    }

    fn trailing_comment(&mut self, end: usize) -> Option<String> {
        let file = self.file;
        let comment = file
            .comments()
            .iter()
            .find(|c| {
                let start = c.span.start as usize;
                start >= end
                    && file.text[end..start]
                        .chars()
                        .all(|ch| ch == ' ' || ch == '\t' || ch == ',')
                    && !self.claimed.contains(&start)
            })
            .copied()?;
        self.claimed.push(comment.span.start as usize);
        Some(file.arena.str(comment.text).trim_end().to_string())
    }
}

impl SourceFile {
    /// The whole lines of a declaration, with the line break.
    fn whole_lines(&self, span: Span, name: String) -> ContextDecl {
        let start = line_start(&self.text, span.start as usize);
        let after = span.end as usize;
        let end = self.text[after..]
            .find('\n')
            .map_or(self.text.len(), |at| after + at + 1);
        ContextDecl { start, end, name }
    }
}

/// The span of an expression.
pub(super) fn expr_span(arena: &AstArena, id: ExprId) -> Span {
    rscue_core::Spanned::span(arena.expr(id))
}

/// The 1-based line of a byte offset.
pub(super) fn line_of(text: &str, offset: usize) -> usize {
    text[..offset.min(text.len())].matches('\n').count() + 1
}

fn line_start(text: &str, offset: usize) -> usize {
    text[..offset].rfind('\n').map_or(0, |at| at + 1)
}

fn indent_of(text: &str, offset: usize) -> String {
    let start = line_start(text, offset);
    text[start..]
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect()
}

#[cfg(test)]
#[path = "source_tests.rs"]
mod tests;

// =============================================================================
// infrastructure.state.s3.context
// =============================================================================

/// The credential fields of an S3 state.
const CREDENTIALS: [&str; 3] = ["accessKeyId", "secretAccessKey", "sessionToken"];

/// A change to the file's text: `[start, end)` becomes `text`.
pub(super) type TextEdit = (usize, usize, String);

impl SourceFile {
    /// The edits that turn `infrastructure.state.s3.context.NAME` into scoped
    /// credential fields.
    ///
    /// # Errors
    ///
    /// Returns what cannot be rewritten.
    pub(super) fn state_context_edits(
        &self,
        schema: Option<&str>,
    ) -> Result<Vec<TextEdit>, Vec<Problem>> {
        let mut scan = StateScan {
            source: self,
            schema,
            edits: Vec::new(),
            problems: Vec::new(),
        };
        let top = self.arena.decl_list(self.file.decls).to_vec();
        scan.find_s3(&top, Region::Elsewhere);
        if scan.problems.is_empty() {
            Ok(scan.edits)
        } else {
            Err(scan.problems)
        }
    }
}

/// Whether a declaration is inside `infrastructure`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Region {
    Infrastructure,
    Elsewhere,
}

/// Looks for `infrastructure.state.s3` and collects the edits that scope its
/// credentials.
struct StateScan<'a> {
    source: &'a SourceFile,
    schema: Option<&'a str>,
    edits: Vec<TextEdit>,
    problems: Vec<Problem>,
}

impl StateScan<'_> {
    fn find_s3(&mut self, decls: &[DeclId], region: Region) {
        for decl in decls {
            match self.source.arena.decl(*decl).clone() {
                Decl::Field(id) => {
                    let field = self.source.arena.field(id).clone();
                    let labels = self.source.arena.field_labels(field.labels).to_vec();
                    let names: Vec<Option<String>> = labels
                        .iter()
                        .map(|label| self.source.label_name(label))
                        .collect();
                    let mut path: Vec<String> = Vec::new();
                    let mut infra = region == Region::Infrastructure;
                    for name in names.iter().flatten() {
                        if name == "infrastructure" {
                            infra = true;
                        }
                        path.push(name.clone());
                    }
                    let here = if infra {
                        Region::Infrastructure
                    } else {
                        Region::Elsewhere
                    };
                    if infra && path.last().map(String::as_str) == Some("s3") {
                        if let Expr::Struct(literal) = self.source.arena.expr(field.value).clone() {
                            self.s3_struct(&literal);
                        }
                    } else if let Expr::Struct(literal) =
                        self.source.arena.expr(field.value).clone()
                    {
                        let members = self.source.arena.decl_list(literal.decls).to_vec();
                        self.find_s3(&members, here);
                    }
                }
                Decl::Embedding(embedding) => {
                    if let EmbeddingKind::Expr(expr) = embedding.kind {
                        self.find_s3_in_expr(expr, region);
                    }
                }
                _ => {}
            }
        }
    }

    fn find_s3_in_expr(&mut self, id: ExprId, region: Region) {
        match self.source.arena.expr(id).clone() {
            Expr::Binary {
                op: BinaryOp::And,
                lhs,
                rhs,
                ..
            } => {
                self.find_s3_in_expr(lhs, region);
                self.find_s3_in_expr(rhs, region);
            }
            Expr::Struct(literal) => {
                let members = self.source.arena.decl_list(literal.decls).to_vec();
                self.find_s3(&members, region);
            }
            _ => {}
        }
    }

    /// Read the credentials one `state.s3.context` entry sets.
    fn read_context(&mut self, ctx: &str, value: ExprId, line: usize) -> Option<ContextEntry> {
        let Expr::Struct(body) = self.source.arena.expr(value).clone() else {
            self.problems.push(Problem {
                line,
                message: format!("`state.s3.context.{ctx}` is not a struct written out here"),
            });
            return None;
        };
        let mut entries = Vec::new();
        for inner in self.source.arena.decl_list(body.decls).to_vec() {
            let Decl::Field(inner_id) = self.source.arena.decl(inner).clone() else {
                continue;
            };
            let inner_field = self.source.arena.field(inner_id).clone();
            let inner_labels = self.source.arena.field_labels(inner_field.labels).to_vec();
            match inner_labels.first().and_then(|l| self.source.label_name(l)) {
                Some(key) if inner_labels.len() == 1 && CREDENTIALS.contains(&key.as_str()) => {
                    entries.push((key, inner_field.value));
                }
                _ => self.problems.push(Problem {
                    line: line_of(&self.source.text, inner_field.span.start as usize),
                    message:
                        "this field of `state.s3.context` is not a credential written out here"
                            .to_string(),
                }),
            }
        }
        Some((ctx.to_string(), entries))
    }

    fn s3_struct(&mut self, literal: &rscue_parser::StructLit) {
        // The credential fields written directly, and the context entries.
        let mut base: Vec<(String, Span, ExprId)> = Vec::new();
        let mut contexts: Vec<ContextEntry> = Vec::new();
        let mut context_span: Option<Span> = None;
        for member in self.source.arena.decl_list(literal.decls).to_vec() {
            let Decl::Field(id) = self.source.arena.decl(member).clone() else {
                continue;
            };
            let field = self.source.arena.field(id).clone();
            let labels = self.source.arena.field_labels(field.labels).to_vec();
            let names: Vec<String> = labels
                .iter()
                .filter_map(|l| self.source.label_name(l))
                .collect();
            if names.len() != labels.len() {
                continue;
            }
            match names.first().map(String::as_str) {
                Some(name) if CREDENTIALS.contains(&name) && names.len() == 1 => {
                    base.push((name.to_string(), field.span, field.value));
                }
                Some("context") => {
                    context_span = Some(field.span);
                    let line = line_of(&self.source.text, field.span.start as usize);
                    match names.get(1) {
                        Some(ctx) if names.len() == 2 => {
                            contexts.extend(self.read_context(ctx, field.value, line));
                        }
                        None => {
                            if let Expr::Struct(all) = self.source.arena.expr(field.value).clone() {
                                for inner in self.source.arena.decl_list(all.decls).to_vec() {
                                    let Decl::Field(inner_id) =
                                        self.source.arena.decl(inner).clone()
                                    else {
                                        continue;
                                    };
                                    let inner_field = self.source.arena.field(inner_id).clone();
                                    let inner_labels =
                                        self.source.arena.field_labels(inner_field.labels).to_vec();
                                    match (inner_labels.len(), inner_labels.first().and_then(|l| self.source.label_name(l))) {
                                        (1, Some(ctx)) => contexts.extend(self.read_context(&ctx, inner_field.value, line)),
                                        _ => self.problems.push(Problem {
                                            line,
                                            message: "`state.s3.context` has an entry that is not a plain name".to_string(),
                                        }),
                                    }
                                }
                            } else {
                                self.problems.push(Problem {
                                    line,
                                    message: "`state.s3.context` is not a struct written out here"
                                        .to_string(),
                                });
                            }
                        }
                        _ => self.problems.push(Problem {
                            line,
                            message: "`state.s3.context` has more labels than a context name"
                                .to_string(),
                        }),
                    }
                }
                _ => {}
            }
        }
        let Some(context_span) = context_span else {
            return;
        };
        let Some(schema) = self.schema else {
            self.problems.push(Problem {
                line: line_of(&self.source.text, context_span.start as usize),
                message: "the file does not import the cuenv schema, so `schema.#Scoped` cannot be written here".to_string(),
            });
            return;
        };
        let text_of = |id: ExprId| {
            let span = expr_span(&self.source.arena, id);
            self.source.text[span.start as usize..span.end as usize].to_string()
        };
        let mut appended = Vec::new();
        for key in CREDENTIALS {
            let arms: Vec<(&String, ExprId)> = contexts
                .iter()
                .filter_map(|(ctx, entries)| {
                    entries
                        .iter()
                        .find(|(k, _)| k == key)
                        .map(|(_, v)| (ctx, *v))
                })
                .collect();
            if arms.is_empty() {
                continue;
            }
            let existing = base.iter().find(|(name, _, _)| name == key);
            let indent = existing.map_or_else(
                || indent_of(&self.source.text, context_span.start as usize),
                |(_, span, _)| indent_of(&self.source.text, span.start as usize),
            );
            let mut scoped = format!("{schema}.#Scoped & {{\n");
            if let Some((_, _, value)) = existing {
                let _ = writeln!(scoped, "{indent}\tdefault: {}", text_of(*value));
            }
            for (ctx, value) in &arms {
                let _ = writeln!(
                    scoped,
                    "{indent}\t{}: {}",
                    super::render::label(ctx),
                    text_of(*value)
                );
            }
            let _ = write!(scoped, "{indent}}}");
            match existing {
                Some((_, _, value)) => {
                    let span = expr_span(&self.source.arena, *value);
                    self.edits
                        .push((span.start as usize, span.end as usize, scoped));
                }
                None => appended.push(format!("{key}: {scoped}")),
            }
        }
        let whole = self.source.whole_lines(context_span, String::new());
        let indent = indent_of(&self.source.text, context_span.start as usize);
        let replacement = if appended.is_empty() {
            String::new()
        } else {
            let lines: Vec<String> = appended
                .iter()
                .map(|line| format!("{indent}{line}"))
                .collect();
            format!("{}\n", lines.join("\n"))
        };
        self.edits.push((whole.start, whole.end, replacement));
    }
}

/// The `let` declarations of a file and the names it refers to.
struct LetScan {
    lets: Vec<(String, Span)>,
    referenced: std::collections::HashSet<String>,
}

struct LetVisitor<'arena> {
    lets: Vec<(String, Span)>,
    referenced: std::collections::HashSet<String>,
    arena: &'arena AstArena,
}

impl rscue_parser::visit::AstVisitor for LetVisitor<'_> {
    fn visit_let_decl(&mut self, arena: &AstArena, decl: &rscue_parser::ast::LetDecl) {
        self.lets
            .push((self.arena.str(decl.name.name).to_string(), decl.span));
        self.visit_expr(arena, decl.value);
    }

    fn visit_expr(&mut self, arena: &AstArena, id: ExprId) {
        if let Expr::Ident(ident) = arena.expr(id) {
            self.referenced.insert(arena.str(ident.name).to_string());
        }
        rscue_parser::visit::walk_expr(self, arena, id);
    }
}

fn scan_lets(text: &str) -> Option<LetScan> {
    let mut sink = VecDiagnosticSink::new();
    let (file, arena) = parse_file(FileId::new(0), text, &mut sink);
    if rscue_core::DiagnosticSink::has_errors(&sink) {
        return None;
    }
    let mut visitor = LetVisitor {
        lets: Vec::new(),
        referenced: std::collections::HashSet::new(),
        arena: &arena,
    };
    rscue_parser::visit::walk_file(&mut visitor, &arena, &file);
    Some(LetScan {
        lets: visitor.lets,
        referenced: visitor.referenced,
    })
}

/// Remove the `let` declarations that the rewrite left without a reader.
/// CUE rejects an unused `let`. Only a `let` that `old` used is removed, with
/// the comment lines directly above it.
pub(super) fn prune_unused_lets(old: &str, mut new: String) -> (String, Vec<String>) {
    let Some(before) = scan_lets(old) else {
        return (new, Vec::new());
    };
    let mut removed = Vec::new();
    while let Some(now) = scan_lets(&new) {
        let Some((name, span)) = now
            .lets
            .iter()
            .find(|(name, _)| !now.referenced.contains(name) && before.referenced.contains(name))
            .cloned()
        else {
            break;
        };
        let start = line_start(&new, span.start as usize);
        let mut from = start;
        // The comment lines directly above go with it.
        while from > 0 {
            let previous = line_start(&new, from - 1);
            if new[previous..from].trim_start().starts_with("//") {
                from = previous;
            } else {
                break;
            }
        }
        let mut to = new[span.end as usize..]
            .find('\n')
            .map_or(new.len(), |newline| span.end as usize + newline + 1);
        // Do not leave two blank lines behind.
        let blank_before = from == 0 || new[..from].ends_with("\n\n");
        if blank_before && new[to..].starts_with('\n') {
            to += 1;
        }
        new.replace_range(from..to, "");
        removed.push(name);
    }
    (new, removed)
}
