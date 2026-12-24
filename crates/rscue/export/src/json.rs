//! Fast custom byte-buffer JSON exporter matching Go `cue export --out json` semantics.

use rscue_core::encoding::{JsonEscaping, write_json_escaped};
use rscue_core::{ValueKind, ValueView};

use crate::common::{
    bottom_error, check_non_optional_bottoms, incomplete_error, resolve_concrete_view,
    write_base64, write_cue_float, write_cue_int,
};
use crate::error::{ExportError, PathNode, format_path};
use crate::format::Exporter;
use crate::options::JsonOptions;
use crate::writer::FormatWriter;

/// High-performance JSON exporter operating directly over [`ValueView`] and [`FormatWriter`]
/// without constructing intermediate `serde_json::Value` trees.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JsonExporter {
    options: JsonOptions,
}

struct JsonExporterWriteValueArgs<'a0, 'a1, 'a2, 'a3, V, W>
where
    V: ValueView + ?Sized,
    W: FormatWriter + ?Sized,
{
    value: &'a0 V,
    w: &'a1 mut W,
    depth: usize,
    path: Option<&'a2 PathNode<'a3>>,
}

struct JsonExporterWriteStructArgs<'a0, 'a1, 'a2, 'a3, V, W>
where
    V: ValueView + ?Sized,
    W: FormatWriter + ?Sized,
{
    value: &'a0 V,
    w: &'a1 mut W,
    depth: usize,
    path: Option<&'a2 PathNode<'a3>>,
}

struct JsonExporterWriteListArgs<'a0, 'a1, 'a2, 'a3, V, W>
where
    V: ValueView + ?Sized,
    W: FormatWriter + ?Sized,
{
    value: &'a0 V,
    w: &'a1 mut W,
    depth: usize,
    path: Option<&'a2 PathNode<'a3>>,
}

impl JsonExporter {
    /// Creates a [`JsonExporter`] with the specified [`JsonOptions`].
    #[inline]
    #[must_use]
    pub const fn new(options: JsonOptions) -> Self {
        Self { options }
    }

    /// Creates a pretty-printed [`JsonExporter`] matching `cue export --out json` defaults.
    #[inline]
    #[must_use]
    pub const fn pretty() -> Self {
        Self::new(JsonOptions::pretty())
    }

    /// Creates a compact single-line [`JsonExporter`].
    #[inline]
    #[must_use]
    pub const fn compact() -> Self {
        Self::new(JsonOptions::compact())
    }

    #[inline]
    fn lenient_null_or_err<W: FormatWriter + ?Sized>(
        &self,
        w: &mut W,
        err: impl FnOnce() -> ExportError,
    ) -> Result<(), ExportError> {
        if self.options.lenient {
            w.write_str("null")
        } else {
            Err(err())
        }
    }

    fn write_value<V, W>(
        &self,
        JsonExporterWriteValueArgs {
            value,
            w,
            depth,
            path,
        }: JsonExporterWriteValueArgs<'_, '_, '_, '_, V, W>,
    ) -> Result<(), ExportError>
    where
        V: ValueView + ?Sized,
        W: FormatWriter + ?Sized,
    {
        if self.options.lenient && depth > 256 {
            return w.write_str("null");
        }
        match value.kind() {
            ValueKind::Null => w.write_str("null"),
            ValueKind::Bool => match value.as_bool() {
                Some(true) => w.write_str("true"),
                Some(false) => w.write_str("false"),
                None => self.lenient_null_or_err(w, || incomplete_error(value, path)),
            },
            ValueKind::Int => match value.as_int() {
                Some(n) => write_cue_int(w, n),
                None => self.lenient_null_or_err(w, || incomplete_error(value, path)),
            },
            ValueKind::Float => match value.as_float() {
                Some(f) => write_cue_float(w, f),
                None => self.lenient_null_or_err(w, || incomplete_error(value, path)),
            },
            ValueKind::String => match value.as_str() {
                Some(s) => write_json_string(
                    w,
                    s,
                    if self.options.escape_html {
                        EscapeHtml::Yes
                    } else {
                        EscapeHtml::No
                    },
                ),
                None => self.lenient_null_or_err(w, || incomplete_error(value, path)),
            },
            ValueKind::Bytes => match value.as_bytes() {
                Some(bytes) => {
                    w.write_byte(b'"')?;
                    write_base64(w, bytes)?;
                    w.write_byte(b'"')
                }
                None => self.lenient_null_or_err(w, || incomplete_error(value, path)),
            },
            ValueKind::Struct => self.write_struct(JsonExporterWriteStructArgs {
                value,
                w,
                depth,
                path,
            }),
            ValueKind::List => self.write_list(JsonExporterWriteListArgs {
                value,
                w,
                depth,
                path,
            }),
            ValueKind::Disjunction => match value.default_view() {
                Some(def) if self.options.lenient => self.write_value(JsonExporterWriteValueArgs {
                    value: def,
                    w,
                    depth,
                    path,
                }),
                Some(def) => {
                    let resolved = resolve_concrete_view(def, path)?;
                    self.write_value(JsonExporterWriteValueArgs {
                        value: resolved,
                        w,
                        depth,
                        path,
                    })
                }
                None => self.lenient_null_or_err(w, || ExportError::AmbiguousDisjunction {
                    path: format_path(path),
                }),
            },
            ValueKind::Bottom => {
                if self.options.lenient
                    && value
                        .bottom_info()
                        .is_some_and(|info| info.kind.is_incomplete() || info.kind.is_cycle())
                {
                    w.write_str("null")
                } else {
                    Err(bottom_error(value, path))
                }
            }
            ValueKind::Top | ValueKind::Number | ValueKind::Bound | ValueKind::Validator => {
                self.lenient_null_or_err(w, || incomplete_error(value, path))
            }
        }
    }

    #[expect(
        clippy::branches_sharing_code,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    fn write_struct<V, W>(
        &self,
        JsonExporterWriteStructArgs {
            value,
            w,
            depth,
            path,
        }: JsonExporterWriteStructArgs<'_, '_, '_, '_, V, W>,
    ) -> Result<(), ExportError>
    where
        V: ValueView + ?Sized,
        W: FormatWriter + ?Sized,
    {
        if !self.options.lenient && value.struct_has_pending_fields() {
            return Err(incomplete_error(value, path));
        }
        w.write_byte(b'{')?;
        let pretty = self.options.pretty && self.options.indent > 0;
        let child_indent = (depth + 1) * self.options.indent;
        let mut wrote_any = false;
        let len = value.struct_len();

        for i in 0..len {
            let Some((info, child)) = value.struct_field(i) else {
                continue;
            };
            let field_path = PathNode::field(path, &info.label);
            if !info.is_exported_data() {
                if !self.options.lenient && !info.is_optional {
                    check_non_optional_bottoms(child, Some(&field_path))?;
                }
                continue;
            }
            if info.is_required && !self.options.lenient {
                return Err(ExportError::RequiredField {
                    path: format_path(Some(&field_path)),
                });
            }

            if wrote_any {
                w.write_byte(b',')?;
                if pretty {
                    w.write_byte(b'\n')?;
                    w.write_spaces(child_indent)?;
                }
            } else {
                wrote_any = true;
                if pretty {
                    w.write_byte(b'\n')?;
                    w.write_spaces(child_indent)?;
                }
            }

            write_json_string(
                w,
                &info.label,
                if self.options.escape_html {
                    EscapeHtml::Yes
                } else {
                    EscapeHtml::No
                },
            )?;
            if pretty {
                w.write_str(": ")?;
            } else {
                w.write_byte(b':')?;
            }

            if info.is_required {
                w.write_str("null")?;
            } else {
                self.write_value(JsonExporterWriteValueArgs {
                    value: child,
                    w,
                    depth: depth + 1,
                    path: Some(&field_path),
                })?;
            }
        }

        if wrote_any && pretty {
            w.write_byte(b'\n')?;
            w.write_spaces(depth * self.options.indent)?;
        }
        w.write_byte(b'}')
    }

    fn write_list<V, W>(
        &self,
        JsonExporterWriteListArgs {
            value,
            w,
            depth,
            path,
        }: JsonExporterWriteListArgs<'_, '_, '_, '_, V, W>,
    ) -> Result<(), ExportError>
    where
        V: ValueView + ?Sized,
        W: FormatWriter + ?Sized,
    {
        let len = value.list_len();
        if len == 0 {
            return w.write_str("[]");
        }

        w.write_byte(b'[')?;
        let pretty = self.options.pretty && self.options.indent > 0;
        let child_indent = (depth + 1) * self.options.indent;
        let elided_here = self
            .options
            .elided_lists
            .filter(|elided| path.and_then(PathNode::field_label) == Some(elided.list_field));

        for i in 0..len {
            if i > 0 {
                w.write_byte(b',')?;
            }
            if pretty {
                w.write_byte(b'\n')?;
                w.write_spaces(child_indent)?;
            }
            if let Some(elem) = value.list_elem(i) {
                let elem_path = PathNode::index(path, i);
                if let Some(elided) = elided_here
                    && let Some(identity) = elided.identity(elem)
                {
                    let label = elided.identity_field;
                    // The element names a definition written where it is
                    // declared: write what names it, not the definition.
                    w.write_byte(b'{')?;
                    write_json_string(w, label, EscapeHtml::No)?;
                    w.write_byte(b':')?;
                    let identity_path = PathNode::field(Some(&elem_path), label);
                    self.write_value(JsonExporterWriteValueArgs {
                        value: identity,
                        w,
                        depth: depth + 2,
                        path: Some(&identity_path),
                    })?;
                    w.write_byte(b'}')?;
                    continue;
                }
                self.write_value(JsonExporterWriteValueArgs {
                    value: elem,
                    w,
                    depth: depth + 1,
                    path: Some(&elem_path),
                })?;
            }
        }

        if pretty {
            w.write_byte(b'\n')?;
            w.write_spaces(depth * self.options.indent)?;
        }
        w.write_byte(b']')
    }
}

impl Exporter for JsonExporter {
    type Options = JsonOptions;

    #[inline]
    fn options(&self) -> &Self::Options {
        &self.options
    }

    fn export_to<V, W>(&self, value: &V, writer: &mut W) -> Result<(), ExportError>
    where
        V: ValueView + ?Sized,
        W: FormatWriter + ?Sized,
    {
        self.write_value(JsonExporterWriteValueArgs {
            value,
            w: writer,
            depth: 0,
            path: None,
        })?;
        if self.options.trailing_newline {
            writer.write_byte(b'\n')?;
        }
        Ok(())
    }
}

/// The `EscapeHtml` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EscapeHtml {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

/// Writes a JSON-quoted string directly into `w` with bulk unescaped slice copying.
pub(crate) fn write_json_string<W: FormatWriter + ?Sized>(
    w: &mut W,
    s: &str,
    escape_html: EscapeHtml,
) -> Result<(), ExportError> {
    let escape_html = matches!(escape_html, EscapeHtml::Yes);
    let escaping = if escape_html {
        JsonEscaping::StringWithHtml
    } else {
        JsonEscaping::String
    };
    w.write_byte(b'"')?;
    write_json_escaped(s, escaping, |part| w.write_str(part))?;
    w.write_byte(b'"')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::options::{ElidedLists, Lenient, TrailingNewline};
    use rscue_core::value::Required;
    use rscue_core::{MaterializedList, MaterializedStruct, MaterializedValue};

    #[test]
    fn json_string_escaping_and_custom_indent() {
        let mut buf = String::new();
        write_json_string(
            &mut buf,
            "a<b>c&d\"e\\f\x00\x1fé\u{2028}\u{2029}",
            EscapeHtml::Yes,
        )
        .unwrap();
        assert_eq!(
            buf,
            "\"a\\u003cb\\u003ec\\u0026d\\\"e\\\\f\\u0000\\u001fé\\u2028\\u2029\""
        );

        let mut buf_plain = String::new();
        write_json_string(&mut buf_plain, "a<b>c&d\u{2028}", EscapeHtml::No).unwrap();
        assert_eq!(buf_plain, "\"a<b>c&d\u{2028}\"");

        let obj = MaterializedValue::Struct(
            MaterializedStruct::new().with_field("k", MaterializedValue::int(1)),
        );
        let out = JsonExporter::new(
            JsonOptions::pretty()
                .with_indent(2)
                .with_trailing_newline(TrailingNewline::No),
        )
        .export_to_string(&obj)
        .unwrap();
        assert_eq!(out, "{\n  \"k\": 1\n}");
    }

    fn task(name: &str, depends_on: Vec<MaterializedValue>) -> MaterializedValue {
        let reference = MaterializedStruct::new()
            .with_field("kind", MaterializedValue::string("task"))
            .with_field("name", MaterializedValue::string(name));
        MaterializedValue::Struct(
            MaterializedStruct::new()
                .with_field("command", MaterializedValue::string("echo"))
                .with_field("cuenvRef", MaterializedValue::Struct(reference))
                .with_field(
                    "dependsOn",
                    MaterializedValue::List(MaterializedList::closed(depends_on)),
                ),
        )
    }

    fn elided() -> JsonOptions {
        JsonOptions::compact().with_elided_lists(ElidedLists {
            list_field: "dependsOn",
            identity_field: "cuenvRef",
        })
    }

    #[test]
    fn a_list_of_shared_definitions_is_written_as_their_identities() {
        let base = task("base", vec![]);
        let left = task("left", vec![base.clone()]);
        let right = task("right", vec![base]);
        let top = task("top", vec![left, right]);

        let whole = JsonExporter::new(JsonOptions::compact())
            .export_to_string(&top)
            .unwrap();
        let named = JsonExporter::new(elided()).export_to_string(&top).unwrap();

        assert!(whole.matches("\"command\"").count() == 5, "{whole}");
        assert_eq!(
            named,
            concat!(
                "{\"command\":\"echo\",",
                "\"cuenvRef\":{\"kind\":\"task\",\"name\":\"top\"},",
                "\"dependsOn\":[",
                "{\"cuenvRef\":{\"kind\":\"task\",\"name\":\"left\"}},",
                "{\"cuenvRef\":{\"kind\":\"task\",\"name\":\"right\"}}]}"
            )
        );
    }

    #[test]
    fn an_element_without_a_name_or_in_another_list_is_written_whole() {
        // An inline task has no name: it is its own definition.
        let inline = task("", vec![]);
        let top = task("top", vec![inline]);
        let out = JsonExporter::new(elided()).export_to_string(&top).unwrap();
        assert!(
            out.contains("\"command\":\"echo\",\"cuenvRef\":{\"kind\":\"task\",\"name\":\"\"}")
        );

        // Only the named list is elided.
        let other = MaterializedValue::Struct(MaterializedStruct::new().with_field(
            "inputs",
            MaterializedValue::List(MaterializedList::closed(vec![task("base", vec![])])),
        ));
        let out = JsonExporter::new(elided())
            .export_to_string(&other)
            .unwrap();
        assert!(out.contains("\"command\":\"echo\""), "{out}");
    }

    #[test]
    fn a_deep_diamond_is_written_in_linear_size() {
        // The test's own value is a tree, so it doubles with each layer too;
        // a few layers show the difference without exhausting memory.
        let mut layer = vec![task("a0", vec![]), task("b0", vec![])];
        for depth in 1..=9 {
            let a = task(&format!("a{depth}"), layer.clone());
            let b = task(&format!("b{depth}"), layer);
            layer = vec![a, b];
        }
        let top = task("top", layer);
        let whole = JsonExporter::new(JsonOptions::compact())
            .export_to_string(&top)
            .unwrap();
        let named = JsonExporter::new(elided()).export_to_string(&top).unwrap();
        assert!(whole.len() > 100_000, "{} bytes", whole.len());
        assert!(named.len() < 300, "{} bytes", named.len());
    }

    #[test]
    fn json_lenient_mode_emits_null_for_incomplete_and_cycle_and_errors_on_conflict() {
        use rscue_core::{BottomData, BottomKind, DisjunctionVariant, FieldInfo};

        let root = MaterializedStruct::new()
            .with_field(
                "incomplete",
                MaterializedValue::Bottom(BottomData::new(
                    BottomKind::Incomplete,
                    "incomplete int",
                )),
            )
            .with_field(
                "cycle",
                MaterializedValue::Bottom(BottomData::new(BottomKind::Cycle, "cycle")),
            )
            .with_field("top", MaterializedValue::Top)
            .with_field("non_concrete_int", MaterializedValue::Int(None))
            .with_field(
                "ambiguous",
                MaterializedValue::Disjunction {
                    variants: vec![
                        DisjunctionVariant {
                            is_default: false,
                            value: MaterializedValue::int(1),
                        },
                        DisjunctionVariant {
                            is_default: false,
                            value: MaterializedValue::int(2),
                        },
                    ],
                    default_index: None,
                },
            )
            .with_field(
                "def_incomplete",
                MaterializedValue::Disjunction {
                    variants: vec![DisjunctionVariant {
                        is_default: true,
                        value: MaterializedValue::Int(None),
                    }],
                    default_index: Some(0),
                },
            )
            .with_field("num", MaterializedValue::int(42))
            .with_field_info(
                FieldInfo::regular("req").required(Required::Yes),
                MaterializedValue::String(None),
            );
        let root_val = MaterializedValue::Struct(root);

        assert!(JsonExporter::compact().export_to_string(&root_val).is_err());
        let out = JsonExporter::new(JsonOptions::compact().with_lenient(Lenient::Yes))
            .export_to_string(&root_val)
            .unwrap();
        assert_eq!(
            out,
            r#"{"incomplete":null,"cycle":null,"top":null,"non_concrete_int":null,"ambiguous":null,"def_incomplete":null,"num":42,"req":null}"#
        );

        let hard = MaterializedValue::Struct(MaterializedStruct::new().with_field(
            "bad",
            MaterializedValue::Bottom(BottomData::new(BottomKind::Conflict, "1 != 2")),
        ));
        assert!(
            JsonExporter::new(JsonOptions::compact().with_lenient(Lenient::Yes))
                .export_to_string(&hard)
                .is_err()
        );
    }
}
