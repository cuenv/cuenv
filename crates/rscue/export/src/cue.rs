//! Canonical CUE formatter (`cue eval` / `--out cue`) supporting both concrete and symbolic values.

use rscue_core::{Attr, BoundOp, LabelKind, ValueKind, ValueView};

use crate::common::{
    bottom_error, check_non_optional_bottoms, incomplete_error, resolve_concrete_view,
    write_cue_float, write_cue_int,
};
use crate::error::{ExportError, PathNode, format_path};
use crate::format::Exporter;
use crate::options::CueOptions;
use crate::writer::FormatWriter;

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

/// Canonical CUE exporter (`cue eval` / `--out cue`) supporting concrete data as well as
/// symbolic schemas, bounds, disjunctions, defaults, validators, pattern constraints, and attributes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CueExporter {
    options: CueOptions,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "mirrors the exporter's traversal state flags one to one"
)]
struct CueExporterWriteValueArgs<'a0, 'a1, 'a2, 'a3, V, W>
where
    V: ValueView + ?Sized,
    W: FormatWriter + ?Sized,
{
    value: &'a0 V,
    w: &'a1 mut W,
    depth: usize,
    path: Option<&'a2 PathNode<'a3>>,
    is_root: bool,
    in_definition: bool,
    allow_multiline: bool,
    allow_trailing_comment: bool,
}

struct CueExporterWriteStructArgs<'a0, 'a1, 'a2, 'a3, V, W>
where
    V: ValueView + ?Sized,
    W: FormatWriter + ?Sized,
{
    value: &'a0 V,
    w: &'a1 mut W,
    depth: usize,
    path: Option<&'a2 PathNode<'a3>>,
    is_root: bool,
    in_definition: bool,
}

struct CueExporterWriteListArgs<'a0, 'a1, 'a2, 'a3, V, W>
where
    V: ValueView + ?Sized,
    W: FormatWriter + ?Sized,
{
    value: &'a0 V,
    w: &'a1 mut W,
    depth: usize,
    path: Option<&'a2 PathNode<'a3>>,
}

struct CueExporterWriteBoundsArgs<'a0, 'a1, 'a2, 'a3, V, W>
where
    V: ValueView + ?Sized,
    W: FormatWriter + ?Sized,
{
    value: &'a0 V,
    w: &'a1 mut W,
    depth: usize,
    path: Option<&'a2 PathNode<'a3>>,
}

struct CueExporterWriteDisjunctionArgs<'a0, 'a1, 'a2, 'a3, V, W>
where
    V: ValueView + ?Sized,
    W: FormatWriter + ?Sized,
{
    value: &'a0 V,
    w: &'a1 mut W,
    depth: usize,
    path: Option<&'a2 PathNode<'a3>>,
    in_definition: bool,
}

impl CueExporter {
    /// Creates a [`CueExporter`] with the specified [`CueOptions`].
    #[inline]
    #[must_use]
    pub const fn new(options: CueOptions) -> Self {
        Self { options }
    }

    /// Creates a [`CueExporter`] configured for `cue eval` defaults.
    #[inline]
    #[must_use]
    pub const fn eval() -> Self {
        Self::new(CueOptions::eval())
    }

    /// Creates a [`CueExporter`] configured for `cue eval -a` (`--all`).
    #[inline]
    #[must_use]
    pub const fn all() -> Self {
        Self::new(CueOptions::all())
    }

    /// Creates a [`CueExporter`] configured for concrete `--out cue` export.
    #[inline]
    #[must_use]
    pub const fn concrete() -> Self {
        Self::new(CueOptions::export())
    }

    fn write_indent<W: FormatWriter + ?Sized>(
        &self,
        w: &mut W,
        level: usize,
    ) -> Result<(), ExportError> {
        if level == 0 {
            return Ok(());
        }
        if self.options.use_tabs {
            w.write_tabs(level)
        } else {
            w.write_spaces(level * self.options.indent)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn write_value<V, W>(
        &self,
        CueExporterWriteValueArgs {
            value,
            w,
            depth,
            path,
            is_root,
            in_definition,
            allow_multiline,
            allow_trailing_comment,
        }: CueExporterWriteValueArgs<'_, '_, '_, '_, V, W>,
    ) -> Result<(), ExportError>
    where
        V: ValueView + ?Sized,
        W: FormatWriter + ?Sized,
    {
        match value.kind() {
            ValueKind::Top => {
                if self.options.concrete_only {
                    Err(incomplete_error(value, path))
                } else {
                    w.write_byte(b'_')
                }
            }
            ValueKind::Bottom => {
                if self.options.concrete_only {
                    Err(bottom_error(value, path))
                } else {
                    w.write_str("_|_")?;
                    if allow_trailing_comment
                        && self.options.show_bottom_comments
                        && let Some(info) = value.bottom_info()
                        && !info.message.is_empty()
                    {
                        w.write_str(" // ")?;
                        write_single_line_comment(w, &info.message)?;
                    }
                    Ok(())
                }
            }
            ValueKind::Null => w.write_str("null"),
            ValueKind::Bool => match value.as_bool() {
                Some(b) => w.write_str(if b { "true" } else { "false" }),
                None if !self.options.concrete_only => w.write_str("bool"),
                None => Err(incomplete_error(value, path)),
            },
            ValueKind::Int => match value.as_int() {
                Some(n) => write_cue_int(w, n),
                None if !self.options.concrete_only => w.write_str("int"),
                None => Err(incomplete_error(value, path)),
            },
            ValueKind::Float => match value.as_float() {
                Some(f) => write_cue_float(w, f),
                None if !self.options.concrete_only => w.write_str("float"),
                None => Err(incomplete_error(value, path)),
            },
            ValueKind::Number => {
                if self.options.concrete_only {
                    Err(incomplete_error(value, path))
                } else {
                    w.write_str("number")
                }
            }
            ValueKind::String => match value.as_str() {
                Some(s) => {
                    if allow_multiline && can_use_cue_multiline(s) {
                        self.write_multiline_string(w, s, depth)
                    } else {
                        write_cue_string(w, s)
                    }
                }
                None if !self.options.concrete_only => w.write_str("string"),
                None => Err(incomplete_error(value, path)),
            },
            ValueKind::Bytes => match value.as_bytes() {
                Some(bytes) => write_cue_bytes(w, bytes),
                None if !self.options.concrete_only => w.write_str("bytes"),
                None => Err(incomplete_error(value, path)),
            },
            ValueKind::Struct => self.write_struct(CueExporterWriteStructArgs {
                value,
                w,
                depth,
                path,
                is_root,
                in_definition,
            }),
            ValueKind::List => self.write_list(CueExporterWriteListArgs {
                value,
                w,
                depth,
                path,
            }),
            ValueKind::Bound => {
                if self.options.concrete_only {
                    Err(incomplete_error(value, path))
                } else {
                    self.write_bounds(CueExporterWriteBoundsArgs {
                        value,
                        w,
                        depth,
                        path,
                    })
                }
            }
            ValueKind::Disjunction => {
                if self.options.concrete_only || self.options.resolve_defaults {
                    if let Some(def) = value.default_view() {
                        let resolved = if self.options.concrete_only {
                            resolve_concrete_view(def, path)?
                        } else {
                            def
                        };
                        return self.write_value(CueExporterWriteValueArgs {
                            value: resolved,
                            w,
                            depth,
                            path,
                            is_root,
                            in_definition,
                            allow_multiline,
                            allow_trailing_comment,
                        });
                    }
                    if self.options.concrete_only {
                        return Err(ExportError::AmbiguousDisjunction {
                            path: format_path(path),
                        });
                    }
                }
                self.write_disjunction(CueExporterWriteDisjunctionArgs {
                    value,
                    w,
                    depth,
                    path,
                    in_definition,
                })
            }
            ValueKind::Validator => {
                if self.options.concrete_only {
                    Err(incomplete_error(value, path))
                } else if let Some(validator) = value.validator() {
                    w.write_str(&validator.describe())
                } else {
                    w.write_str("_")
                }
            }
        }
    }

    fn write_struct<V, W>(
        &self,
        CueExporterWriteStructArgs {
            value,
            w,
            depth,
            path,
            is_root,
            in_definition,
        }: CueExporterWriteStructArgs<'_, '_, '_, '_, V, W>,
    ) -> Result<(), ExportError>
    where
        V: ValueView + ?Sized,
        W: FormatWriter + ?Sized,
    {
        if self.options.concrete_only && value.struct_has_pending_fields() {
            return Err(incomplete_error(value, path));
        }
        let emit_close = !self.options.concrete_only && value.struct_is_closed() && !in_definition;

        let visible_attrs = if self.options.include_attributes {
            collect_dedup_attrs(value.struct_attrs())
        } else {
            Vec::new()
        };

        let mut visible_fields = 0usize;
        for i in 0..value.struct_len() {
            let Some((info, child)) = value.struct_field(i) else {
                continue;
            };
            let field_path = PathNode::field(path, &info.label);
            if !self.should_include_field(&info) {
                if self.options.concrete_only && !info.is_optional {
                    check_non_optional_bottoms(child, Some(&field_path))?;
                }
                continue;
            }
            if self.options.concrete_only && info.is_required {
                return Err(ExportError::RequiredField {
                    path: format_path(Some(&field_path)),
                });
            }
            visible_fields += 1;
        }

        let visible_patterns = if self.options.concrete_only {
            0
        } else {
            value.pattern_constraint_len()
        };

        let total_items = visible_attrs.len() + visible_fields + visible_patterns;

        if total_items == 0 {
            return if emit_close {
                w.write_str("close({})")
            } else {
                w.write_str("{}")
            };
        }

        let use_braces = !is_root || self.options.top_level_braces || emit_close;
        let inner_depth = if use_braces { depth + 1 } else { depth };

        if use_braces {
            if emit_close {
                w.write_str("close({")?;
            } else {
                w.write_byte(b'{')?;
            }
            w.write_byte(b'\n')?;
        }

        let mut need_newline = false;

        // 1. Struct-level attributes
        for attr in &visible_attrs {
            if need_newline {
                w.write_byte(b'\n')?;
            }
            need_newline = true;
            self.write_indent(w, inner_depth)?;
            write_attr(w, attr)?;
        }

        // 2. Pattern constraints
        if visible_patterns > 0 {
            for i in 0..visible_patterns {
                let Some((pat, val)) = value.pattern_constraint(i) else {
                    continue;
                };
                if need_newline {
                    w.write_byte(b'\n')?;
                }
                need_newline = true;
                self.write_indent(w, inner_depth)?;
                w.write_byte(b'[')?;
                self.write_value(CueExporterWriteValueArgs {
                    value: pat,
                    w,
                    depth: inner_depth,
                    path,
                    is_root: false,
                    in_definition: false,
                    allow_multiline: false,
                    allow_trailing_comment: false,
                })?;
                w.write_str("]: ")?;
                self.write_value(CueExporterWriteValueArgs {
                    value: val,
                    w,
                    depth: inner_depth,
                    path,
                    is_root: false,
                    in_definition: false,
                    allow_multiline: true,
                    allow_trailing_comment: true,
                })?;
            }
        }

        // 3. Regular / definition / hidden / optional fields
        for i in 0..value.struct_len() {
            let Some((info, child)) = value.struct_field(i) else {
                continue;
            };
            if !self.should_include_field(&info) {
                continue;
            }
            if need_newline {
                w.write_byte(b'\n')?;
            }
            need_newline = true;
            self.write_indent(w, inner_depth)?;

            write_cue_label(w, &info.label, info.label_kind)?;
            if info.is_optional {
                w.write_byte(b'?')?;
            } else if info.is_required {
                w.write_byte(b'!')?;
            }
            w.write_str(": ")?;

            let field_path = PathNode::field(path, &info.label);
            let child_is_def = info.label_kind.is_definition();
            let has_attrs = self.options.include_attributes && !info.attrs.is_empty();

            self.write_value(CueExporterWriteValueArgs {
                value: child,
                w,
                depth: inner_depth,
                path: Some(&field_path),
                is_root: false,
                in_definition: child_is_def,
                allow_multiline: true,
                allow_trailing_comment: !has_attrs,
            })?;

            if has_attrs {
                let field_attrs = collect_dedup_attrs(&info.attrs);
                for attr in field_attrs {
                    w.write_byte(b' ')?;
                    write_attr(w, attr)?;
                }
            }
        }

        if use_braces {
            w.write_byte(b'\n')?;
            self.write_indent(w, depth)?;
            w.write_byte(b'}')?;
            if emit_close {
                w.write_byte(b')')?;
            }
        }

        Ok(())
    }

    fn write_list<V, W>(
        &self,
        CueExporterWriteListArgs {
            value,
            w,
            depth,
            path,
        }: CueExporterWriteListArgs<'_, '_, '_, '_, V, W>,
    ) -> Result<(), ExportError>
    where
        V: ValueView + ?Sized,
        W: FormatWriter + ?Sized,
    {
        let len = value.list_len();
        let has_open_tail = !self.options.concrete_only && value.list_is_open();

        if len == 0 && !has_open_tail {
            return w.write_str("[]");
        }

        // Determine if multiline formatting is nicer (if any element is a struct or multiline list/string).
        let mut multiline = false;
        for i in 0..len {
            if let Some(elem) = value.list_elem(i)
                && element_prefers_multiline(elem)
            {
                multiline = true;
                break;
            }
        }
        if !multiline
            && has_open_tail
            && let Some(tail) = value.list_open_elem()
            && element_prefers_multiline(tail)
        {
            multiline = true;
        }

        w.write_byte(b'[')?;
        let inner_depth = depth + 1;
        let mut wrote_any = false;

        for i in 0..len {
            let Some(elem) = value.list_elem(i) else {
                continue;
            };
            if wrote_any {
                w.write_byte(b',')?;
                if multiline {
                    w.write_byte(b'\n')?;
                    self.write_indent(w, inner_depth)?;
                } else {
                    w.write_byte(b' ')?;
                }
            } else {
                wrote_any = true;
                if multiline {
                    w.write_byte(b'\n')?;
                    self.write_indent(w, inner_depth)?;
                }
            }

            let elem_path = PathNode::index(path, i);
            self.write_value(CueExporterWriteValueArgs {
                value: elem,
                w,
                depth: if multiline { inner_depth } else { depth },
                path: Some(&elem_path),
                is_root: false,
                in_definition: false,
                allow_multiline: multiline,
                allow_trailing_comment: false,
            })?;
        }

        if has_open_tail {
            if wrote_any {
                w.write_byte(b',')?;
                if multiline {
                    w.write_byte(b'\n')?;
                    self.write_indent(w, inner_depth)?;
                } else {
                    w.write_byte(b' ')?;
                }
            } else if multiline {
                w.write_byte(b'\n')?;
                self.write_indent(w, inner_depth)?;
            }

            w.write_str("...")?;
            if let Some(tail) = value.list_open_elem()
                && !tail.is_top()
            {
                self.write_value(CueExporterWriteValueArgs {
                    value: tail,
                    w,
                    depth: if multiline { inner_depth } else { depth },
                    path,
                    is_root: false,
                    in_definition: false,
                    allow_multiline: multiline,
                    allow_trailing_comment: false,
                })?;
            }
        }

        if multiline {
            w.write_str(",\n")?;
            self.write_indent(w, depth)?;
        }
        w.write_byte(b']')
    }

    fn write_bounds<V, W>(
        &self,
        CueExporterWriteBoundsArgs {
            value,
            w,
            depth,
            path,
        }: CueExporterWriteBoundsArgs<'_, '_, '_, '_, V, W>,
    ) -> Result<(), ExportError>
    where
        V: ValueView + ?Sized,
        W: FormatWriter + ?Sized,
    {
        let len = value.bound_len();
        if len == 0 {
            return w.write_byte(b'_');
        }
        for i in 0..len {
            let Some((op, rhs)) = value.bound_at(i) else {
                continue;
            };
            if i > 0 {
                w.write_str(" & ")?;
            }
            write_bound_op(w, op)?;
            let needs_parens = matches!(rhs.kind(), ValueKind::Disjunction)
                || (rhs.kind() == ValueKind::Bound && rhs.bound_len() > 1);
            if needs_parens {
                w.write_byte(b'(')?;
            }
            self.write_value(CueExporterWriteValueArgs {
                value: rhs,
                w,
                depth,
                path,
                is_root: false,
                in_definition: false,
                allow_multiline: false,
                allow_trailing_comment: false,
            })?;
            if needs_parens {
                w.write_byte(b')')?;
            }
        }
        Ok(())
    }

    fn write_disjunction<V, W>(
        &self,
        CueExporterWriteDisjunctionArgs {
            value,
            w,
            depth,
            path,
            in_definition,
        }: CueExporterWriteDisjunctionArgs<'_, '_, '_, '_, V, W>,
    ) -> Result<(), ExportError>
    where
        V: ValueView + ?Sized,
        W: FormatWriter + ?Sized,
    {
        let len = value.disjunction_len();
        if len == 0 {
            return w.write_byte(b'_');
        }
        for i in 0..len {
            let Some((is_default, branch)) = value.disjunction_variant(i) else {
                continue;
            };
            if i > 0 {
                w.write_str(" | ")?;
            }
            if is_default {
                w.write_byte(b'*')?;
            }
            let needs_parens = branch.kind() == ValueKind::Disjunction
                || (is_default && branch.kind() == ValueKind::Bound && branch.bound_len() > 1);
            if needs_parens {
                w.write_byte(b'(')?;
            }
            self.write_value(CueExporterWriteValueArgs {
                value: branch,
                w,
                depth,
                path,
                is_root: false,
                in_definition,
                allow_multiline: false,
                allow_trailing_comment: false,
            })?;
            if needs_parens {
                w.write_byte(b')')?;
            }
        }
        Ok(())
    }

    fn write_multiline_string<W: FormatWriter + ?Sized>(
        &self,
        w: &mut W,
        s: &str,
        depth: usize,
    ) -> Result<(), ExportError> {
        let hashes = required_hash_count(s);
        let content_depth = depth + 1;

        for _ in 0..hashes {
            w.write_byte(b'#')?;
        }
        w.write_str("\"\"\"\n")?;

        for line in s.split('\n') {
            if !line.is_empty() {
                self.write_indent(w, content_depth)?;
                write_cue_string_body(WriteCueStringBodyArgs {
                    w,
                    s: line,
                    multiline: true,
                    hash_count: hashes,
                })?;
            }
            w.write_byte(b'\n')?;
        }

        self.write_indent(w, content_depth)?;
        w.write_str("\"\"\"")?;
        for _ in 0..hashes {
            w.write_byte(b'#')?;
        }
        Ok(())
    }

    #[inline]
    fn should_include_field(&self, info: &rscue_core::FieldInfo) -> bool {
        if info.is_optional && !self.options.include_optional {
            return false;
        }
        match info.label_kind {
            LabelKind::Regular => !info.is_definition && !info.is_hidden,
            LabelKind::Definition => self.options.include_definitions,
            LabelKind::Hidden => self.options.include_hidden,
            LabelKind::HiddenDefinition => {
                self.options.include_definitions && self.options.include_hidden
            }
            LabelKind::Index => !self.options.concrete_only,
            LabelKind::Let | LabelKind::Alias => false,
        }
    }
}

impl Exporter for CueExporter {
    type Options = CueOptions;

    #[inline]
    fn options(&self) -> &Self::Options {
        &self.options
    }

    fn export_to<V, W>(&self, value: &V, writer: &mut W) -> Result<(), ExportError>
    where
        V: ValueView + ?Sized,
        W: FormatWriter + ?Sized,
    {
        self.write_value(CueExporterWriteValueArgs {
            value,
            w: writer,
            depth: 0,
            path: None,
            is_root: true,
            in_definition: false,
            allow_multiline: true,
            allow_trailing_comment: true,
        })?;
        if self.options.trailing_newline {
            writer.write_byte(b'\n')?;
        }
        Ok(())
    }
}

fn element_prefers_multiline(v: &dyn ValueView) -> bool {
    match v.kind() {
        ValueKind::Struct => v.struct_len() > 0 || v.pattern_constraint_len() > 0,
        ValueKind::List => v.list_len() > 0,
        ValueKind::String => v.as_str().is_some_and(|s| s.contains('\n')),
        ValueKind::Disjunction => v.default_view().is_some_and(element_prefers_multiline),
        _ => false,
    }
}

fn collect_dedup_attrs(attrs: &[Attr]) -> Vec<&Attr> {
    let mut out: Vec<&Attr> = Vec::with_capacity(attrs.len());
    for attr in attrs {
        if !out
            .iter()
            .any(|existing| existing.dedup_key() == attr.dedup_key())
        {
            out.push(attr);
        }
    }
    out
}

fn write_attr<W: FormatWriter + ?Sized>(w: &mut W, attr: &Attr) -> Result<(), ExportError> {
    if attr.raw.is_empty() {
        w.write_byte(b'@')?;
        w.write_str(&attr.name)?;
        w.write_byte(b'(')?;
        w.write_str(&attr.body)?;
        w.write_byte(b')')
    } else {
        w.write_str(&attr.raw)
    }
}

fn write_bound_op<W: FormatWriter + ?Sized>(w: &mut W, op: BoundOp) -> Result<(), ExportError> {
    let s = match op {
        BoundOp::Ne => "!=",
        BoundOp::Lt => "<",
        BoundOp::Le => "<=",
        BoundOp::Gt => ">",
        BoundOp::Ge => ">=",
        BoundOp::Match => "=~",
        BoundOp::NotMatch => "!~",
    };
    w.write_str(s)
}

fn write_cue_label<W: FormatWriter + ?Sized>(
    w: &mut W,
    label: &str,
    kind: LabelKind,
) -> Result<(), ExportError> {
    if is_valid_unquoted_label(label, kind) {
        w.write_str(label)
    } else {
        write_cue_string(w, label)
    }
}

fn is_valid_unquoted_label(label: &str, kind: LabelKind) -> bool {
    let mut chars = label.chars();
    let Some(first) = chars.next() else {
        return false;
    };

    match kind {
        LabelKind::Regular => {
            if !(first.is_alphabetic() || first == '$') {
                return false;
            }
            chars.all(|c| c.is_alphanumeric() || c == '_' || c == '$')
        }
        LabelKind::Definition => {
            if first != '#' {
                return false;
            }
            let Some(next) = chars.next() else {
                return false;
            };
            if !(next.is_alphabetic() || next == '$') {
                return false;
            }
            chars.all(|c| c.is_alphanumeric() || c == '_' || c == '$')
        }
        LabelKind::Hidden => {
            if first != '_' || label.starts_with("__") || label.starts_with("_#") {
                return false;
            }
            let Some(next) = chars.next() else {
                return false;
            };
            if !(next.is_alphanumeric() || next == '$') {
                return false;
            }
            chars.all(|c| c.is_alphanumeric() || c == '_' || c == '$')
        }
        LabelKind::HiddenDefinition => {
            if !label.starts_with("_#") {
                return false;
            }
            let mut rest = label[2..].chars();
            let Some(next) = rest.next() else {
                return false;
            };
            if !(next.is_alphabetic() || next == '$') {
                return false;
            }
            rest.all(|c| c.is_alphanumeric() || c == '_' || c == '$')
        }
        LabelKind::Index | LabelKind::Let | LabelKind::Alias => false,
    }
}

fn can_use_cue_multiline(s: &str) -> bool {
    if !s.contains('\n') {
        return false;
    }
    !s.chars().any(|ch| {
        (ch.is_control() && ch != '\n' && ch != '\t')
            || matches!(ch, '\u{0085}' | '\u{2028}' | '\u{2029}' | '\u{007f}')
    })
}

fn required_hash_count(s: &str) -> usize {
    let bytes = s.as_bytes();
    let mut max_hashes = 0usize;
    let mut i = 0usize;
    while i + 2 < bytes.len() {
        if bytes[i] == b'"' && bytes[i + 1] == b'"' && bytes[i + 2] == b'"' {
            i += 3;
            while i < bytes.len() && bytes[i] == b'"' {
                i += 1;
            }
            let mut hashes = 0usize;
            while i < bytes.len() && bytes[i] == b'#' {
                hashes += 1;
                i += 1;
            }
            max_hashes = max_hashes.max(hashes + 1);
        } else {
            i += 1;
        }
    }
    max_hashes
}

fn write_cue_string<W: FormatWriter + ?Sized>(w: &mut W, s: &str) -> Result<(), ExportError> {
    w.write_byte(b'"')?;
    write_cue_string_body(WriteCueStringBodyArgs {
        w,
        s,
        multiline: false,
        hash_count: 0,
    })?;
    w.write_byte(b'"')
}

struct WriteCueStringBodyArgs<'a0, 'a1, W: FormatWriter + ?Sized> {
    w: &'a0 mut W,
    s: &'a1 str,
    multiline: bool,
    hash_count: usize,
}

fn write_cue_string_body<W: FormatWriter + ?Sized>(
    WriteCueStringBodyArgs {
        w,
        s,
        multiline,
        hash_count,
    }: WriteCueStringBodyArgs<'_, '_, W>,
) -> Result<(), ExportError> {
    let mut start = 0usize;
    for (idx, ch) in s.char_indices() {
        let esc = match ch {
            '"' if !multiline => Some("\""),
            '\\' => Some("\\"),
            '\x07' => Some("a"),
            '\x08' => Some("b"),
            '\x0c' => Some("f"),
            '\n' if !multiline => Some("n"),
            '\r' => Some("r"),
            '\t' if !multiline => Some("t"),
            '\x0b' => Some("v"),
            _ if ch == '\t' && multiline => continue,
            _ if ch.is_control()
                || matches!(ch, '\u{0085}' | '\u{2028}' | '\u{2029}' | '\u{007f}') =>
            {
                if start < idx {
                    w.write_str(&s[start..idx])?;
                }
                write_escape_prefix(w, hash_count)?;
                let code = ch as u32;
                if code <= 0xffff {
                    w.write_fmt(format_args!("u{code:04x}"))?;
                } else {
                    w.write_fmt(format_args!("U{code:08x}"))?;
                }
                start = idx + ch.len_utf8();
                continue;
            }
            _ => continue,
        };

        if let Some(code) = esc {
            if start < idx {
                w.write_str(&s[start..idx])?;
            }
            write_escape_prefix(w, hash_count)?;
            w.write_str(code)?;
            start = idx + ch.len_utf8();
        }
    }

    if start < s.len() {
        w.write_str(&s[start..])?;
    }
    Ok(())
}

#[inline]
fn write_escape_prefix<W: FormatWriter + ?Sized>(
    w: &mut W,
    hash_count: usize,
) -> Result<(), ExportError> {
    w.write_byte(b'\\')?;
    for _ in 0..hash_count {
        w.write_byte(b'#')?;
    }
    Ok(())
}

fn write_cue_bytes<W: FormatWriter + ?Sized>(w: &mut W, bytes: &[u8]) -> Result<(), ExportError> {
    w.write_byte(b'\'')?;
    for chunk in bytes.utf8_chunks() {
        for ch in chunk.valid().chars() {
            match ch {
                '\'' => w.write_str("\\'")?,
                '\\' => w.write_str("\\\\")?,
                '\x07' => w.write_str("\\a")?,
                '\x08' => w.write_str("\\b")?,
                '\x0c' => w.write_str("\\f")?,
                '\n' => w.write_str("\\n")?,
                '\r' => w.write_str("\\r")?,
                '\t' => w.write_str("\\t")?,
                '\x0b' => w.write_str("\\v")?,
                c if (c as u32) < 0x20 || c == '\x7f' => {
                    let b = c as u8;
                    let esc = [
                        b'\\',
                        b'x',
                        HEX_LOWER[(b >> 4) as usize],
                        HEX_LOWER[(b & 0x0f) as usize],
                    ];
                    w.write_bytes_raw(&esc)?;
                }
                c if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') => {
                    w.write_fmt(format_args!("\\u{:04x}", c as u32))?;
                }
                c => {
                    let mut utf8_buf = [0u8; 4];
                    let encoded = c.encode_utf8(&mut utf8_buf);
                    w.write_str(encoded)?;
                }
            }
        }
        for &b in chunk.invalid() {
            let esc = [
                b'\\',
                b'x',
                HEX_LOWER[(b >> 4) as usize],
                HEX_LOWER[(b & 0x0f) as usize],
            ];
            w.write_bytes_raw(&esc)?;
        }
    }
    w.write_byte(b'\'')
}

fn write_single_line_comment<W: FormatWriter + ?Sized>(
    w: &mut W,
    msg: &str,
) -> Result<(), ExportError> {
    for ch in msg.chars() {
        match ch {
            '\n' | '\r' => w.write_byte(b' ')?,
            c => {
                let mut utf8_buf = [0u8; 4];
                w.write_str(c.encode_utf8(&mut utf8_buf))?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::options::{Show, TrailingNewline};
    use rscue_core::{BottomKind, MaterializedStruct, MaterializedValue};

    #[test]
    fn cue_label_and_hash_multiline_rules() {
        assert!(is_valid_unquoted_label("foo", LabelKind::Regular));
        assert!(is_valid_unquoted_label("$env", LabelKind::Regular));
        assert!(!is_valid_unquoted_label("_hidden", LabelKind::Regular));
        assert!(!is_valid_unquoted_label("#Def", LabelKind::Regular));
        assert!(is_valid_unquoted_label("#Def", LabelKind::Definition));
        assert!(is_valid_unquoted_label("_h1", LabelKind::Hidden));
        assert!(!is_valid_unquoted_label("__reserved", LabelKind::Hidden));
        assert!(is_valid_unquoted_label(
            "_#HDef",
            LabelKind::HiddenDefinition
        ));

        assert_eq!(required_hash_count("hello\nworld"), 0);
        assert_eq!(required_hash_count("a\n\"\"\"\nb"), 1);
        assert_eq!(required_hash_count("a\n\"\"\"#\nb"), 2);

        let err_val = MaterializedValue::bottom(BottomKind::Conflict, "conflict");
        let without_comment = CueExporter::new(
            CueOptions::eval()
                .with_bottom_comments(Show::No)
                .with_trailing_newline(TrailingNewline::No),
        )
        .export_to_string(&err_val)
        .unwrap();
        assert_eq!(without_comment, "_|_");

        let empty_root = MaterializedValue::Struct(MaterializedStruct::new());
        assert_eq!(
            CueExporter::eval().export_to_string(&empty_root).unwrap(),
            "{}\n"
        );
    }
}
