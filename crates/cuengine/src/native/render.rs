//! Errors of evaluated values: finding them and rendering them with their
//! source positions, relative to the module root.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::Path;

use rscue_core::{
    BottomKind, InMemorySourceMap, SourceFile, SourceMap, Span, ValueKind, ValueView, ValueViewExt,
};

/// One error of an instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ValueError {
    /// The field path, as `a.b[0]`; empty for the instance itself.
    pub(crate) path: String,
    /// What is wrong.
    pub(crate) message: String,
    /// Where it comes from.
    pub(crate) span: Span,
}

/// Collects the errors of the regular fields of `value`: conflicts, failed
/// constraints and the like. Incomplete values are not errors here; they
/// appear as `null` in the lenient export or fail a concrete path.
pub(crate) fn hard_errors(value: &dyn ValueView) -> Vec<ValueError> {
    collect_errors(value, "", Strictness::Lenient)
}

/// Collects what keeps `value` from being fully concrete, naming each path
/// below `base`: errors, incomplete values and required fields that are not
/// present.
pub(crate) fn concreteness_errors(value: &dyn ValueView, base: &str) -> Vec<ValueError> {
    collect_errors(value, base, Strictness::Concrete)
}

/// What counts as an error.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Strictness {
    /// Only errors: incomplete values export as `null`.
    Lenient,
    /// Errors and everything that is not concrete.
    Concrete,
}

struct Collector<'base> {
    base: &'base str,
    seen: HashSet<usize>,
    found: Vec<ValueError>,
}

fn collect_errors(value: &dyn ValueView, base: &str, strictness: Strictness) -> Vec<ValueError> {
    let mut collector = Collector {
        base,
        seen: HashSet::new(),
        found: Vec::new(),
    };
    collector.visit(value, &mut Vec::new(), strictness);
    collector.found
}

enum Segment {
    Field(String),
    Index(usize),
}

impl Collector<'_> {
    fn error(&mut self, path: &[Segment], message: String, span: Span) {
        let mut at = format_path(self.base, path);
        let (inner, text) = split_path_prefix(&message);
        if !inner.is_empty() {
            if !at.is_empty() {
                at.push('.');
            }
            at.push_str(&inner);
        }
        self.found.push(ValueError {
            path: at,
            message: text.to_owned(),
            span,
        });
    }

    fn visit(&mut self, value: &dyn ValueView, path: &mut Vec<Segment>, strictness: Strictness) {
        match value.kind() {
            ValueKind::Bottom => self.bottom(value, path, strictness),
            ValueKind::Struct => self.structure(value, path, strictness),
            ValueKind::List => {
                if !self.seen.insert(identity(value)) {
                    return;
                }
                for (index, child) in value.iter_list().enumerate() {
                    path.push(Segment::Index(index));
                    self.visit(child, path, strictness);
                    path.pop();
                }
            }
            ValueKind::Disjunction => match value.default_view() {
                Some(default) => self.visit(default, path, strictness),
                None if strictness == Strictness::Concrete => self.error(
                    path,
                    "incomplete value: unresolved disjunction".to_owned(),
                    Span::dummy(),
                ),
                None => {}
            },
            ValueKind::Null => {}
            kind => {
                if strictness == Strictness::Concrete && !value.is_concrete() {
                    self.error(
                        path,
                        format!("incomplete value {}", kind_name(kind)),
                        Span::dummy(),
                    );
                }
            }
        }
    }

    fn bottom(&mut self, value: &dyn ValueView, path: &[Segment], strictness: Strictness) {
        let Some(info) = value.bottom_info() else {
            return;
        };
        let tolerated = info.kind.is_incomplete() || info.kind == BottomKind::Cycle;
        if !tolerated || strictness == Strictness::Concrete {
            self.error(path, info.message.to_string(), info.span);
        }
    }

    fn structure(
        &mut self,
        value: &dyn ValueView,
        path: &mut Vec<Segment>,
        strictness: Strictness,
    ) {
        if !self.seen.insert(identity(value)) {
            return;
        }
        if strictness == Strictness::Concrete && value.struct_has_pending_fields() {
            self.error(
                path,
                "incomplete value: unresolved comprehension or dynamic field".to_owned(),
                Span::dummy(),
            );
        }
        for (info, child) in value.iter_fields() {
            if info.is_optional {
                continue;
            }
            if info.is_required {
                if strictness == Strictness::Concrete {
                    path.push(Segment::Field(info.label));
                    self.error(
                        path,
                        "field is required but not present".to_owned(),
                        Span::dummy(),
                    );
                    path.pop();
                }
                continue;
            }
            // Definitions and hidden fields may hold incomplete values, but
            // never errors: the checks of a schema live there.
            let field_strictness = if info.is_exported_data() {
                strictness
            } else {
                Strictness::Lenient
            };
            path.push(Segment::Field(info.label));
            self.visit(child, path, field_strictness);
            path.pop();
        }
    }
}

fn identity(value: &dyn ValueView) -> usize {
    std::ptr::from_ref::<dyn ValueView>(value).cast::<()>() as usize
}

fn kind_name(kind: ValueKind) -> &'static str {
    match kind {
        ValueKind::Bool => "bool",
        ValueKind::Int => "int",
        ValueKind::Float => "float",
        ValueKind::Number => "number",
        ValueKind::String => "string",
        ValueKind::Bytes => "bytes",
        ValueKind::Top => "_",
        ValueKind::Bound => "bound",
        ValueKind::Validator => "validator",
        _ => "value",
    }
}

fn format_path(base: &str, path: &[Segment]) -> String {
    let mut text = base.to_owned();
    for segment in path {
        match segment {
            Segment::Field(label) if is_identifier(label) => {
                if !text.is_empty() {
                    text.push('.');
                }
                text.push_str(label);
            }
            Segment::Field(label) => {
                if !text.is_empty() {
                    text.push('.');
                }
                let _ = write!(text, "{label:?}");
            }
            Segment::Index(index) => {
                if !text.is_empty() {
                    text.push('.');
                }
                let _ = write!(text, "{index}");
            }
        }
    }
    text
}

fn is_identifier(label: &str) -> bool {
    let mut chars = label.chars();
    chars
        .next()
        .is_some_and(|c| c.is_alphabetic() || matches!(c, '_' | '$' | '#'))
        && chars.all(|c| c.is_alphanumeric() || matches!(c, '_' | '$'))
}

/// A resolved source position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Position {
    /// The file: relative to the module root when it lies inside it.
    pub(crate) file: String,
    /// The line, from 1.
    pub(crate) line: u32,
    /// The column, from 1.
    pub(crate) column: u32,
}

/// Resolves `span` in `sources`, naming its file relative to `module_root`.
pub(crate) fn position_of(
    sources: &InMemorySourceMap,
    span: Span,
    module_root: &Path,
) -> Option<Position> {
    if span == Span::dummy() {
        return None;
    }
    let file = sources.get_file(span.file)?;
    let line_col = sources.lookup_line_col(span.file, span.start)?;
    Some(Position {
        file: relative_file(file.path(), module_root),
        line: line_col.line,
        column: line_col.col,
    })
}

/// A file name relative to `module_root` with `/` separators; a file outside
/// the root keeps its path.
pub(crate) fn relative_file(file: &str, module_root: &Path) -> String {
    Path::new(file).strip_prefix(module_root).map_or_else(
        |_| file.to_owned(),
        |relative| relative.to_string_lossy().replace('\\', "/"),
    )
}

/// Renders errors like the `cue` command prints them: the field path and
/// message, then the positions that produced it.
pub(crate) fn render_errors(
    errors: &[ValueError],
    sources: &InMemorySourceMap,
    module_root: &Path,
) -> String {
    let mut text = String::new();
    for (index, error) in errors.iter().enumerate() {
        if index > 0 {
            text.push('\n');
        }
        if error.path.is_empty() {
            text.push_str(&error.message);
        } else {
            let _ = write!(text, "{}: {}", error.path, error.message);
        }
        if let Some(position) = position_of(sources, error.span, module_root) {
            let _ = write!(
                text,
                ":\n    ./{}:{}:{}",
                position.file, position.line, position.column
            );
        }
    }
    text
}

/// Splits the field path an evaluator message starts with off the message,
/// writing it as CUE does: `tasks.deploy: dependsOn[0]: conflicting values`
/// becomes the path `tasks.deploy.dependsOn.0` and the message
/// `conflicting values`.
pub(crate) fn split_path_prefix(message: &str) -> (String, &str) {
    let mut path = String::new();
    let mut rest = message;
    while let Some((chunk, after)) = rest.split_once(": ") {
        if !is_path_chunk(chunk) {
            break;
        }
        if !path.is_empty() {
            path.push('.');
        }
        path.push_str(&chunk.replace('[', ".").replace(']', ""));
        rest = after;
    }
    (path, rest)
}

/// Whether `chunk` is a dotted field path with list indices and nothing else.
fn is_path_chunk(chunk: &str) -> bool {
    let mut characters = chunk.chars().peekable();
    if !characters
        .peek()
        .is_some_and(|first| first.is_alphabetic() || matches!(first, '_' | '#' | '$'))
    {
        return false;
    }
    chunk
        .chars()
        .all(|character| character.is_alphanumeric() || matches!(character, '_' | '#' | '$' | '.' | '[' | ']'))
}
