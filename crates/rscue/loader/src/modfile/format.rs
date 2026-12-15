//! The data-value subset of Go CUE v0.18's module file formatter.

use super::{ModValue, ModuleFile, literal};

const LINE_WIDTH: usize = 120;
const TAB_WIDTH: usize = 4;

/// Encodes the fields in Go's modfile.Format order before laying out the file.
pub(super) fn module_file(file: &ModuleFile) -> String {
    let mut fields = vec![Field::new("module", Value::string(&file.module))];
    if let Some(language) = &file.language {
        fields.push(Field::new(
            "language",
            Value::structure(vec![Field::new(
                "version",
                Value::string(&language.version),
            )]),
        ));
    }
    if let Some(source) = &file.source {
        fields.push(Field::new(
            "source",
            Value::structure(vec![Field::new(
                "kind",
                Value::string(source.kind.as_str()),
            )]),
        ));
    }
    if !file.deps.is_empty() {
        let deps = file.deps.iter().map(|(key, dep)| {
            let mut fields = vec![Field::new(
                "v",
                Value::string(dep.v.as_deref().unwrap_or("")),
            )];
            if dep.default {
                fields.push(Field::new("default", Value::literal("true".into())));
            }
            if let Some(replacement) = dep.replace_with.as_deref().filter(|path| !path.is_empty()) {
                fields.push(Field::new("replaceWith", Value::string(replacement)));
            }
            Field::new(key, Value::structure(fields))
        });
        fields.push(Field::new("deps", Value::structure(deps.collect())));
    }
    if file.custom_present || !file.custom.is_empty() {
        let custom = file.custom.iter().map(|(key, map)| {
            let fields = map.iter().map(|(key, value)| Field::new(key, value.into()));
            Field::new(key, Value::structure(fields.collect()))
        });
        fields.push(Field::new("custom", Value::structure(custom.collect())));
    }

    render_file(&fields)
}

/// Encodes the deps-only view used by Go's modfile.FormatLocal.
pub(super) fn local_module_file(file: &ModuleFile, base: &ModuleFile) -> String {
    if file.deps.is_empty() {
        return String::new();
    }
    let deps = file.deps.iter().map(|(key, dep)| {
        let base_dep = base.deps.get(key);
        let mut fields = Vec::new();
        if let Some(version) = dep.v.as_deref()
            && !version.is_empty()
            && base_dep.and_then(|dep| dep.v.as_deref()) != Some(version)
        {
            fields.push(Field::new("v", Value::string(version)));
        }
        if dep.default && !base_dep.is_some_and(|dep| dep.default) {
            fields.push(Field::new("default", Value::literal("true".into())));
        }
        if let Some(replacement) = dep.replace_with.as_deref().filter(|path| !path.is_empty()) {
            fields.push(Field::new("replaceWith", Value::string(replacement)));
        }
        Field::new(key, Value::structure(fields))
    });
    render_file(&[Field::new("deps", Value::structure(deps.collect()))])
}

fn render_file(fields: &[Field]) -> String {
    let mut renderer = Renderer::default();
    renderer.fields(fields, 0, FileScope::Yes);
    renderer.newline(0);
    renderer.output
}

struct Field {
    labels: Vec<String>,
    key_width: usize,
    value: Value,
}

impl Field {
    /// Folds single-field struct values into a key chain, as in inlineStructValue.
    fn new(name: &str, mut value: Value) -> Self {
        let label = format!("{}:", literal::label(name));
        let label_width = label.chars().count();
        if let Shape::Struct(fields) = &mut value.shape
            && fields.len() == 1
            && let Some(mut field) = fields.pop()
        {
            field.labels.insert(0, label);
            field.key_width += label_width + 1;
            return field;
        }
        Self {
            labels: vec![label],
            key_width: label_width,
            value,
        }
    }
}

enum Shape {
    Literal(String),
    Struct(Vec<Field>),
    List(Vec<Value>),
}

/// A data value with the flat width measured by pretty.measureDoc. Declaration
/// breaks come from annotateBody and also guide bracket hugging and commas.
struct Value {
    shape: Shape,
    flat_width: Option<usize>,
    decl_break: bool,
}

impl Value {
    fn literal(text: String) -> Self {
        Self {
            flat_width: (!text.contains('\n')).then(|| text.chars().count()),
            shape: Shape::Literal(text),
            decl_break: false,
        }
    }

    fn string(text: &str) -> Self {
        Self::literal(literal::string(text))
    }

    fn structure(fields: Vec<Field>) -> Self {
        let (flat_width, decl_break) = match fields.as_slice() {
            [] => (Some(2), false),
            [field] => (
                field
                    .value
                    .flat_width
                    .map(|width| field.key_width + 3 + width),
                field.value.decl_break,
            ),
            _ => (None, true),
        };
        Self {
            shape: Shape::Struct(fields),
            flat_width,
            decl_break,
        }
    }

    fn list(items: Vec<Self>) -> Self {
        let body_width = Self::list_body_width(&items);
        let decl_break = items.iter().any(|item| item.decl_break);
        Self {
            shape: Shape::List(items),
            flat_width: body_width.map(|width| width + 2),
            decl_break,
        }
    }

    fn list_body_width(items: &[Self]) -> Option<usize> {
        items
            .iter()
            .try_fold(items.len().saturating_sub(1) * 2, |width, item| {
                Some(width + item.flat_width?)
            })
    }

    fn bracketed(&self) -> bool {
        matches!(self.shape, Shape::Struct(_) | Shape::List(_))
    }

    fn can_break(&self) -> bool {
        match &self.shape {
            Shape::Literal(_) => self.flat_width.is_none(),
            Shape::Struct(fields) => !fields.is_empty(),
            Shape::List(items) => !items.is_empty(),
        }
    }
}

impl From<&ModValue> for Value {
    fn from(value: &ModValue) -> Self {
        match value {
            ModValue::Struct(fields) => Self::structure(
                fields
                    .iter()
                    .map(|(key, value)| Field::new(key, value.into()))
                    .collect(),
            ),
            ModValue::List(items) => Self::list(items.iter().map(Self::from).collect()),
            ModValue::Str(text) => Self::string(text),
            ModValue::Bytes(bytes) => Self::literal(literal::bytes(bytes)),
            ModValue::Number(number) => Self::literal(literal::number(number)),
            ModValue::Bool(flag) => Self::literal(flag.to_string()),
            ModValue::Null => Self::literal("null".into()),
            ModValue::Other => Self::literal("_|_".into()),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Layout {
    Fit,
    Flat,
    Break,
}

#[derive(Default)]
struct Renderer {
    output: String,
    column: usize,
}

struct RendererFieldArgs<'a0> {
    field: &'a0 Field,
    indent: usize,
    file_scope: bool,
    width: usize,
}

struct RendererListArgs<'a0, 'a1> {
    items: &'a0 [Value],
    indent: usize,
    flat: bool,
    value: &'a1 Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileScope {
    Yes,
    No,
}

impl Renderer {
    fn text(&mut self, text: &str) {
        self.output.push_str(text);
        self.column += text.chars().count();
    }

    fn spaces(&mut self, count: usize) {
        self.output.extend(std::iter::repeat_n(' ', count));
        self.column += count;
    }

    fn newline(&mut self, indent: usize) {
        self.output.push('\n');
        self.output.extend(std::iter::repeat_n('\t', indent));
        self.column = indent * TAB_WIDTH;
    }

    /// Implements converter.declSlice and renderer.renderTableInMode for
    /// two-column field rows. The file has an infinite-width outer scope.
    fn fields(&mut self, mut fields: &[Field], indent: usize, file_scope: FileScope) {
        let file_scope = matches!(file_scope, FileScope::Yes);
        let avail = line_budget(indent);
        let mut first = true;
        while !fields.is_empty() {
            let (count, width) = aligned_prefix(
                fields,
                avail,
                if file_scope {
                    FileScope::Yes
                } else {
                    FileScope::No
                },
            );
            for field in &fields[..count] {
                if !first {
                    self.newline(indent);
                }
                first = false;
                self.field(RendererFieldArgs {
                    field,
                    indent,
                    file_scope,
                    width,
                });
            }
            fields = &fields[count..];
        }
    }

    /// Renders the two cells from converter.fieldRow, including the merged
    /// key-value chain used when the key column would overflow by itself.
    fn field(
        &mut self,
        RendererFieldArgs {
            field,
            indent,
            file_scope,
            width,
        }: RendererFieldArgs<'_>,
    ) {
        let avail = line_budget(indent);
        let key = &field.labels;
        let mut value_indent = indent;
        let merge = !file_scope && width >= avail && key.len() > 1 && !field.value.can_break();
        let mut remaining = field.key_width;
        if merge {
            remaining += field.value.flat_width.unwrap_or_default() + 1;
        }
        let mut flat = file_scope;
        for (index, label) in key.iter().enumerate() {
            if index != 0 {
                if flat {
                    self.spaces(1);
                } else {
                    value_indent += 1;
                    self.newline(value_indent);
                }
            }
            flat |= index + 1 < key.len() || merge;
            flat &=
                file_scope || (self.column < LINE_WIDTH && remaining <= LINE_WIDTH - self.column);
            self.text(label);
            remaining = remaining.saturating_sub(label.chars().count() + 1);
        }

        let break_before_value = !file_scope
            && !field.value.can_break()
            && if key.len() == 1 {
                field
                    .value
                    .flat_width
                    .is_some_and(|length| field.key_width + 1 + length > avail)
            } else {
                merge && !flat
            };
        if break_before_value {
            value_indent += 1;
            self.newline(value_indent);
        } else {
            self.spaces(width.saturating_sub(field.key_width) + 1);
        }
        self.value(&field.value, value_indent, Layout::Fit);
    }

    /// Renders the programmatic struct/list groups from converter.applyBracketed.
    fn value(&mut self, value: &Value, indent: usize, layout: Layout) {
        let flat = layout == Layout::Flat
            || (layout == Layout::Fit
                && self.column < LINE_WIDTH
                && value
                    .flat_width
                    .is_some_and(|width| width <= LINE_WIDTH - self.column));
        match &value.shape {
            Shape::Literal(text) => {
                let mut lines = text.split('\n');
                self.text(lines.next().unwrap_or_default());
                for line in lines {
                    self.newline(if line.is_empty() { 0 } else { indent + 1 });
                    self.text(line);
                }
            }
            Shape::Struct(fields) => {
                self.text("{");
                match fields.as_slice() {
                    [] => {}
                    [field] if flat => {
                        for label in &field.labels {
                            self.text(label);
                            self.spaces(1);
                        }
                        self.value(&field.value, indent, Layout::Flat);
                    }
                    _ => {
                        self.newline(indent + 1);
                        self.fields(fields, indent + 1, FileScope::No);
                        self.newline(indent);
                    }
                }
                self.text("}");
            }
            Shape::List(items) => {
                self.text("[");
                self.list(RendererListArgs {
                    items,
                    indent,
                    flat,
                    value,
                });
                self.text("]");
            }
        }
    }

    /// Implements converter.elementRows and renderer.renderBodyShape.
    fn list(
        &mut self,
        RendererListArgs {
            items,
            indent,
            flat,
            value,
        }: RendererListArgs<'_, '_>,
    ) {
        if let [only] = items
            && only.decl_break
        {
            self.value(only, indent, Layout::Fit);
            return;
        }
        if items.is_empty() {
            return;
        }
        let all_bracketed = items.iter().all(Value::bracketed);
        let body_fits = value
            .flat_width
            .is_some_and(|width| width - 2 <= line_budget(indent + 1));
        let (body_indent, child_layout) = match (flat, all_bracketed, body_fits) {
            (true, _, _) => (indent, Layout::Flat),
            (false, true, true) => (indent + 1, Layout::Flat),
            (false, true, false) => (indent, Layout::Break),
            (false, false, _) => (indent + 1, Layout::Fit),
        };
        if body_indent > indent {
            self.newline(body_indent);
        }
        let mut previous_bracketed = false;
        for (index, item) in items.iter().enumerate() {
            if index != 0 {
                self.text(",");
                if child_layout == Layout::Flat || (previous_bracketed && item.bracketed()) {
                    self.spaces(1);
                } else {
                    self.newline(body_indent);
                }
            }
            self.value(item, body_indent, child_layout);
            previous_bracketed = item.bracketed();
        }
        if body_indent > indent {
            if !value.decl_break {
                self.text(",");
            }
            self.newline(indent);
        }
    }
}

fn line_budget(indent: usize) -> usize {
    LINE_WIDTH.saturating_sub(indent * TAB_WIDTH).max(1)
}

/// The field-only case of renderer.longestAlignedPrefix. A wider key can
/// force an earlier breakable value to a new line, ending the segment.
fn aligned_prefix(fields: &[Field], avail: usize, file_scope: FileScope) -> (usize, usize) {
    let file_scope = matches!(file_scope, FileScope::Yes);
    let chain_len = fields[0].labels.len();
    let mut widest_key = 0;
    let mut widest_breakable_value = 0;
    for (index, field) in fields.iter().enumerate() {
        let key_width = field.key_width;
        let Some(value_width) = field.value.flat_width else {
            return if index == 0 {
                (1, key_width)
            } else {
                (index, widest_key)
            };
        };
        if field.labels.len() != chain_len {
            return (index, widest_key);
        }
        let next_key = widest_key.max(key_width);
        let next_value = if field.value.can_break() {
            widest_breakable_value.max(value_width)
        } else {
            widest_breakable_value
        };
        let overflows = (chain_len > 1 && key_width > avail)
            || (next_value != 0 && next_key + 1 + next_value > avail)
            || (!file_scope && chain_len == 1 && key_width + 1 + value_width > avail);
        if overflows {
            return if index == 0 {
                (1, key_width)
            } else {
                (index, widest_key)
            };
        }
        widest_key = next_key;
        widest_breakable_value = next_value;
    }
    (fields.len(), widest_key)
}
