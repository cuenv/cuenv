//! Native zero-dependency YAML 1.2 exporter matching Go `cue export --out yaml` semantics.

use rscue_core::encoding::{IsKey, YamlScalarStyle, write_yaml_quoted, yaml_needs_quotes};
use rscue_core::{ValueKind, ValueView};

use crate::common::{
    bottom_error, check_non_optional_bottoms, incomplete_error, resolve_concrete_view,
    write_base64, write_cue_float, write_cue_int,
};
use crate::error::{ExportError, PathNode, format_path};
use crate::format::Exporter;
use crate::options::YamlOptions;
use crate::writer::FormatWriter;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum YamlPos {
    Root,
    MapValue,
    SeqItem,
}

/// High-performance native YAML 1.2 exporter over [`ValueView`] and [`FormatWriter`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct YamlExporter {
    options: YamlOptions,
}

struct YamlExporterWriteValueArgs<'a0, 'a1, 'a2, 'a3, V, W>
where
    V: ValueView + ?Sized,
    W: FormatWriter + ?Sized,
{
    value: &'a0 V,
    w: &'a1 mut W,
    indent: usize,
    pos: YamlPos,
    path: Option<&'a2 PathNode<'a3>>,
}

struct YamlExporterWriteStructArgs<'a0, 'a1, 'a2, 'a3, V, W>
where
    V: ValueView + ?Sized,
    W: FormatWriter + ?Sized,
{
    value: &'a0 V,
    w: &'a1 mut W,
    indent: usize,
    pos: YamlPos,
    path: Option<&'a2 PathNode<'a3>>,
}

struct YamlExporterWriteListArgs<'a0, 'a1, 'a2, 'a3, V, W>
where
    V: ValueView + ?Sized,
    W: FormatWriter + ?Sized,
{
    value: &'a0 V,
    w: &'a1 mut W,
    indent: usize,
    pos: YamlPos,
    path: Option<&'a2 PathNode<'a3>>,
}

impl YamlExporter {
    /// Creates a [`YamlExporter`] with the given [`YamlOptions`].
    #[inline]
    #[must_use]
    pub const fn new(options: YamlOptions) -> Self {
        Self { options }
    }

    fn write_value<V, W>(
        &self,
        YamlExporterWriteValueArgs {
            value,
            w,
            indent,
            pos,
            path,
        }: YamlExporterWriteValueArgs<'_, '_, '_, '_, V, W>,
    ) -> Result<(), ExportError>
    where
        V: ValueView + ?Sized,
        W: FormatWriter + ?Sized,
    {
        match value.kind() {
            ValueKind::Null => {
                self.write_inline_prefix(w, pos)?;
                w.write_str("null")
            }
            ValueKind::Bool => match value.as_bool() {
                Some(b) => {
                    self.write_inline_prefix(w, pos)?;
                    w.write_str(if b { "true" } else { "false" })
                }
                None => Err(incomplete_error(value, path)),
            },
            ValueKind::Int => match value.as_int() {
                Some(n) => {
                    self.write_inline_prefix(w, pos)?;
                    write_cue_int(w, n)
                }
                None => Err(incomplete_error(value, path)),
            },
            ValueKind::Float => match value.as_float() {
                Some(f) => {
                    self.write_inline_prefix(w, pos)?;
                    write_cue_float(w, f)
                }
                None => Err(incomplete_error(value, path)),
            },
            ValueKind::String => match value.as_str() {
                Some(s) => {
                    self.write_inline_prefix(w, pos)?;
                    self.write_yaml_string(w, s, indent)
                }
                None => Err(incomplete_error(value, path)),
            },
            ValueKind::Bytes => match value.as_bytes() {
                Some(bytes) => {
                    self.write_inline_prefix(w, pos)?;
                    if bytes.is_empty() {
                        w.write_str("!!binary")
                    } else {
                        w.write_str("!!binary ")?;
                        write_base64(w, bytes)
                    }
                }
                None => Err(incomplete_error(value, path)),
            },
            ValueKind::Struct => self.write_struct(YamlExporterWriteStructArgs {
                value,
                w,
                indent,
                pos,
                path,
            }),
            ValueKind::List => self.write_list(YamlExporterWriteListArgs {
                value,
                w,
                indent,
                pos,
                path,
            }),
            ValueKind::Disjunction => match value.default_view() {
                Some(def) => {
                    let resolved = resolve_concrete_view(def, path)?;
                    self.write_value(YamlExporterWriteValueArgs {
                        value: resolved,
                        w,
                        indent,
                        pos,
                        path,
                    })
                }
                None => Err(ExportError::AmbiguousDisjunction {
                    path: format_path(path),
                }),
            },
            ValueKind::Bottom => Err(bottom_error(value, path)),
            ValueKind::Top | ValueKind::Number | ValueKind::Bound | ValueKind::Validator => {
                Err(incomplete_error(value, path))
            }
        }
    }

    #[inline]
    #[expect(
        clippy::unused_self,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    fn write_inline_prefix<W: FormatWriter + ?Sized>(
        &self,
        w: &mut W,
        pos: YamlPos,
    ) -> Result<(), ExportError> {
        if pos == YamlPos::MapValue {
            w.write_byte(b' ')?;
        }
        Ok(())
    }

    fn write_struct<V, W>(
        &self,
        YamlExporterWriteStructArgs {
            value,
            w,
            indent,
            pos,
            path,
        }: YamlExporterWriteStructArgs<'_, '_, '_, '_, V, W>,
    ) -> Result<(), ExportError>
    where
        V: ValueView + ?Sized,
        W: FormatWriter + ?Sized,
    {
        if value.struct_has_pending_fields() {
            return Err(incomplete_error(value, path));
        }
        let exported_count = analyze_struct_fields(value, path)?;
        if exported_count == 0 {
            self.write_inline_prefix(w, pos)?;
            return w.write_str("{}");
        }

        let field_indent = match pos {
            YamlPos::Root => indent,
            YamlPos::MapValue => indent + self.options.indent,
            YamlPos::SeqItem => indent + 2,
        };

        let mut first = true;
        let len = value.struct_len();
        for i in 0..len {
            let Some((info, child)) = value.struct_field(i) else {
                continue;
            };
            if !info.is_exported_data() {
                continue;
            }
            let field_path = PathNode::field(path, &info.label);

            if first {
                first = false;
                match pos {
                    YamlPos::Root => {
                        if field_indent > 0 {
                            w.write_spaces(field_indent)?;
                        }
                    }
                    YamlPos::MapValue => {
                        w.write_byte(b'\n')?;
                        w.write_spaces(field_indent)?;
                    }
                    YamlPos::SeqItem => {
                        // First key of a map inside a sequence item sits on the same line after `- `.
                    }
                }
            } else {
                w.write_byte(b'\n')?;
                w.write_spaces(field_indent)?;
            }

            write_yaml_key(w, &info.label)?;
            w.write_byte(b':')?;
            self.write_value(YamlExporterWriteValueArgs {
                value: child,
                w,
                indent: field_indent,
                pos: YamlPos::MapValue,
                path: Some(&field_path),
            })?;
        }

        Ok(())
    }

    fn write_list<V, W>(
        &self,
        YamlExporterWriteListArgs {
            value,
            w,
            indent,
            pos,
            path,
        }: YamlExporterWriteListArgs<'_, '_, '_, '_, V, W>,
    ) -> Result<(), ExportError>
    where
        V: ValueView + ?Sized,
        W: FormatWriter + ?Sized,
    {
        let len = value.list_len();
        if len == 0 {
            self.write_inline_prefix(w, pos)?;
            return w.write_str("[]");
        }

        let item_indent = match pos {
            YamlPos::Root => indent,
            YamlPos::MapValue => {
                if self.options.indent_sequences {
                    indent + self.options.indent
                } else {
                    indent
                }
            }
            YamlPos::SeqItem => indent + 2,
        };

        for i in 0..len {
            if i == 0 {
                match pos {
                    YamlPos::Root => {
                        if item_indent > 0 {
                            w.write_spaces(item_indent)?;
                        }
                    }
                    YamlPos::MapValue => {
                        w.write_byte(b'\n')?;
                        w.write_spaces(item_indent)?;
                    }
                    YamlPos::SeqItem => {
                        // First item of nested sequence sits directly after outer `- `.
                    }
                }
            } else {
                w.write_byte(b'\n')?;
                w.write_spaces(item_indent)?;
            }
            w.write_str("- ")?;
            if let Some(elem) = value.list_elem(i) {
                let elem_path = PathNode::index(path, i);
                self.write_value(YamlExporterWriteValueArgs {
                    value: elem,
                    w,
                    indent: item_indent,
                    pos: YamlPos::SeqItem,
                    path: Some(&elem_path),
                })?;
            }
        }

        Ok(())
    }

    fn write_yaml_string<W: FormatWriter + ?Sized>(
        &self,
        w: &mut W,
        s: &str,
        parent_indent: usize,
    ) -> Result<(), ExportError> {
        if can_use_block_scalar(s) {
            return self.write_block_scalar(w, s, parent_indent);
        }
        if needs_yaml_quotes(s, IsKey::No) {
            write_yaml_double_quoted(w, s)
        } else {
            w.write_str(s)
        }
    }

    fn write_block_scalar<W: FormatWriter + ?Sized>(
        &self,
        w: &mut W,
        s: &str,
        parent_indent: usize,
    ) -> Result<(), ExportError> {
        let trailing_nls = s.bytes().rev().take_while(|&b| b == b'\n').count();
        let chomp = match trailing_nls {
            0 => "-",
            1 => "",
            _ => "+",
        };
        let core = &s[..s.len() - trailing_nls];
        let first_non_empty_starts_with_space = core
            .split('\n')
            .find(|line| !line.is_empty())
            .is_some_and(|line| line.starts_with(' ') || line.starts_with('\t'));

        w.write_byte(b'|')?;
        if first_non_empty_starts_with_space {
            w.write_fmt(format_args!("{}", self.options.indent))?;
        }
        w.write_str(chomp)?;

        let content_indent = parent_indent + self.options.indent;
        for line in core.split('\n') {
            w.write_byte(b'\n')?;
            if !line.is_empty() {
                w.write_spaces(content_indent)?;
                w.write_str(line)?;
            }
        }

        for _ in 1..trailing_nls {
            w.write_byte(b'\n')?;
        }
        Ok(())
    }
}

impl Exporter for YamlExporter {
    type Options = YamlOptions;

    #[inline]
    fn options(&self) -> &Self::Options {
        &self.options
    }

    fn export_to<V, W>(&self, value: &V, writer: &mut W) -> Result<(), ExportError>
    where
        V: ValueView + ?Sized,
        W: FormatWriter + ?Sized,
    {
        if self.options.document_start {
            writer.write_str("---\n")?;
        }
        self.write_value(YamlExporterWriteValueArgs {
            value,
            w: writer,
            indent: 0,
            pos: YamlPos::Root,
            path: None,
        })?;
        if self.options.trailing_newline {
            writer.write_byte(b'\n')?;
        }
        Ok(())
    }
}

fn analyze_struct_fields<V: ValueView + ?Sized>(
    value: &V,
    path: Option<&PathNode<'_>>,
) -> Result<usize, ExportError> {
    let mut exported = 0usize;
    for i in 0..value.struct_len() {
        let Some((info, child)) = value.struct_field(i) else {
            continue;
        };
        let field_path = PathNode::field(path, &info.label);
        if !info.is_exported_data() {
            if !info.is_optional {
                check_non_optional_bottoms(child, Some(&field_path))?;
            }
            continue;
        }
        if info.is_required {
            return Err(ExportError::RequiredField {
                path: format_path(Some(&field_path)),
            });
        }
        exported += 1;
    }
    Ok(exported)
}

fn write_yaml_key<W: FormatWriter + ?Sized>(w: &mut W, key: &str) -> Result<(), ExportError> {
    if needs_yaml_quotes(key, IsKey::Yes) {
        write_yaml_double_quoted(w, key)
    } else {
        w.write_str(key)
    }
}

fn can_use_block_scalar(s: &str) -> bool {
    if !s.contains('\n') {
        return false;
    }
    let mut has_non_empty_line = false;
    for line in s.split('\n') {
        if line.ends_with(' ') || line.ends_with('\t') {
            return false;
        }
        if !line.is_empty() {
            has_non_empty_line = true;
        }
    }
    if !has_non_empty_line {
        return false;
    }
    s.chars().all(|ch| {
        ch == '\n'
            || ch == '\t'
            || (!ch.is_control()
                && !matches!(ch, '\u{0085}' | '\u{2028}' | '\u{2029}' | '\u{007f}'))
    })
}

fn needs_yaml_quotes(s: &str, is_key: IsKey) -> bool {
    let is_key = matches!(is_key, IsKey::Yes);
    yaml_needs_quotes(
        s,
        if is_key { IsKey::Yes } else { IsKey::No },
        YamlScalarStyle::Export,
    )
}

fn write_yaml_double_quoted<W: FormatWriter + ?Sized>(
    w: &mut W,
    s: &str,
) -> Result<(), ExportError> {
    write_yaml_quoted(s, YamlScalarStyle::Export, |part| w.write_str(part))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::options::{IndentSequences, TrailingNewline};
    use rscue_core::{MaterializedList, MaterializedStruct, MaterializedValue};

    #[test]
    fn yaml_export_scalar_quoting_policy() {
        let medium_key = "k".repeat(513);
        let long_key = "k".repeat(1025);
        let value = MaterializedValue::Struct(
            MaterializedStruct::new()
                .with_field(&medium_key, MaterializedValue::string("2025-05-01"))
                .with_field(&long_key, MaterializedValue::string("on"))
                .with_field(
                    "key:part",
                    MaterializedValue::string("a\x00\u{85}\u{2028}\u{2029}z"),
                ),
        );
        assert_eq!(
            YamlExporter::default().export_to_string(&value).unwrap(),
            format!(
                "\"{medium_key}\": \"2025-05-01\"\n\"{long_key}\": \"on\"\n\"key:part\": \"a\\0\\N\\L\\Pz\"\n"
            )
        );
    }

    #[test]
    fn yaml_quoting_predicates_and_options() {
        assert!(needs_yaml_quotes("", IsKey::No));
        assert!(needs_yaml_quotes("true", IsKey::No));
        assert!(needs_yaml_quotes("12:30", IsKey::No));
        assert!(needs_yaml_quotes("2025-05-01", IsKey::No));
        assert!(needs_yaml_quotes("foo:bar", IsKey::Yes));
        assert!(!needs_yaml_quotes("foo:bar", IsKey::No));
        assert!(!needs_yaml_quotes("v1.2.3", IsKey::No));
        assert!(!needs_yaml_quotes("--flag", IsKey::No));

        let val = MaterializedValue::Struct(MaterializedStruct::new().with_field(
            "items",
            MaterializedValue::List(MaterializedList::closed(vec![
                MaterializedValue::int(1),
                MaterializedValue::int(2),
            ])),
        ));
        let no_indent_seq = YamlExporter::new(
            YamlOptions::new()
                .with_indent_sequences(IndentSequences::No)
                .with_trailing_newline(TrailingNewline::No),
        )
        .export_to_string(&val)
        .unwrap();
        assert_eq!(no_indent_seq, "items:\n- 1\n- 2");
    }
}
