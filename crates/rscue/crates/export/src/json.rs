//! Fast custom byte-buffer JSON exporter matching Go `cue export --out json` semantics.

use rscue_core::{ValueKind, ValueView};

use crate::common::{
    bottom_error, check_non_optional_bottoms, incomplete_error, resolve_concrete_view,
    write_base64, write_cue_float, write_cue_int,
};
use crate::error::{ExportError, PathNode, format_path};
use crate::format::Exporter;
use crate::options::JsonOptions;
use crate::writer::FormatWriter;

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

/// Lookup table marking ASCII bytes `< 0x20`, `"` (`0x22`), and `\` (`0x5c`) as requiring escaping.
const JSON_ESCAPE_BASIC: [u8; 256] = {
    let mut table = [0u8; 256];
    let mut i = 0usize;
    while i < 0x20 {
        table[i] = 1;
        i += 1;
    }
    table[b'"' as usize] = 1;
    table[b'\\' as usize] = 1;
    table
};

/// Lookup table additionally marking `<`, `>`, `&`, and UTF-8 lead `0xE2` (for U+2028/U+2029).
const JSON_ESCAPE_HTML: [u8; 256] = {
    let mut table = JSON_ESCAPE_BASIC;
    table[b'<' as usize] = 1;
    table[b'>' as usize] = 1;
    table[b'&' as usize] = 1;
    table[0xE2] = 1;
    table
};

/// High-performance JSON exporter operating directly over [`ValueView`] and [`FormatWriter`]
/// without constructing intermediate `serde_json::Value` trees.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JsonExporter {
    options: JsonOptions,
}

impl JsonExporter {
    /// Creates a [`JsonExporter`] with the specified [`JsonOptions`].
    #[inline]
    pub const fn new(options: JsonOptions) -> Self {
        Self { options }
    }

    /// Creates a pretty-printed [`JsonExporter`] matching `cue export --out json` defaults.
    #[inline]
    pub const fn pretty() -> Self {
        Self::new(JsonOptions::pretty())
    }

    /// Creates a compact single-line [`JsonExporter`].
    #[inline]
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
        value: &V,
        w: &mut W,
        depth: usize,
        path: Option<&PathNode<'_>>,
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
                Some(f) => write_cue_float(w, f, true),
                None => self.lenient_null_or_err(w, || incomplete_error(value, path)),
            },
            ValueKind::String => match value.as_str() {
                Some(s) => write_json_string(w, s, self.options.escape_html),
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
            ValueKind::Struct => self.write_struct(value, w, depth, path),
            ValueKind::List => self.write_list(value, w, depth, path),
            ValueKind::Disjunction => match value.default_view() {
                Some(def) if self.options.lenient => self.write_value(def, w, depth, path),
                Some(def) => {
                    let resolved = resolve_concrete_view(def, path)?;
                    self.write_value(resolved, w, depth, path)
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

    fn write_struct<V, W>(
        &self,
        value: &V,
        w: &mut W,
        depth: usize,
        path: Option<&PathNode<'_>>,
    ) -> Result<(), ExportError>
    where
        V: ValueView + ?Sized,
        W: FormatWriter + ?Sized,
    {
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

            write_json_string(w, &info.label, self.options.escape_html)?;
            if pretty {
                w.write_str(": ")?;
            } else {
                w.write_byte(b':')?;
            }

            if info.is_required {
                w.write_str("null")?;
            } else {
                self.write_value(child, w, depth + 1, Some(&field_path))?;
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
        value: &V,
        w: &mut W,
        depth: usize,
        path: Option<&PathNode<'_>>,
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
                self.write_value(elem, w, depth + 1, Some(&elem_path))?;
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
        self.write_value(value, writer, 0, None)?;
        if self.options.trailing_newline {
            writer.write_byte(b'\n')?;
        }
        Ok(())
    }
}

/// Writes a JSON-quoted string directly into `w` with bulk unescaped slice copying.
pub(crate) fn write_json_string<W: FormatWriter + ?Sized>(
    w: &mut W,
    s: &str,
    escape_html: bool,
) -> Result<(), ExportError> {
    w.write_byte(b'"')?;
    let table = if escape_html {
        &JSON_ESCAPE_HTML
    } else {
        &JSON_ESCAPE_BASIC
    };
    let bytes = s.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if table[b as usize] == 0 {
            i += 1;
            continue;
        }

        // Check U+2028 / U+2029 when escape_html is enabled.
        if b == 0xE2 {
            if i + 2 < bytes.len() && bytes[i + 1] == 0x80 && (bytes[i + 2] == 0xA8 || bytes[i + 2] == 0xA9) {
                if start < i {
                    w.write_str(&s[start..i])?;
                }
                if bytes[i + 2] == 0xA8 {
                    w.write_str("\\u2028")?;
                } else {
                    w.write_str("\\u2029")?;
                }
                i += 3;
                start = i;
            } else {
                // Skip remaining bytes of this UTF-8 sequence safely without advancing `start`.
                i += 1;
                while i < bytes.len() && (bytes[i] & 0b1100_0000) == 0b1000_0000 {
                    i += 1;
                }
            }
            continue;
        }

        if start < i {
            w.write_str(&s[start..i])?;
        }
        match b {
            b'"' => w.write_str("\\\"")?,
            b'\\' => w.write_str("\\\\")?,
            0x08 => w.write_str("\\b")?,
            0x0c => w.write_str("\\f")?,
            b'\n' => w.write_str("\\n")?,
            b'\r' => w.write_str("\\r")?,
            b'\t' => w.write_str("\\t")?,
            b'<' => w.write_str("\\u003c")?,
            b'>' => w.write_str("\\u003e")?,
            b'&' => w.write_str("\\u0026")?,
            ctrl => {
                let esc = [
                    b'\\',
                    b'u',
                    b'0',
                    b'0',
                    HEX_LOWER[(ctrl >> 4) as usize],
                    HEX_LOWER[(ctrl & 0x0f) as usize],
                ];
                w.write_bytes_raw(&esc)?;
            }
        }
        i += 1;
        start = i;
    }

    if start < bytes.len() {
        w.write_str(&s[start..])?;
    }
    w.write_byte(b'"')
}

#[cfg(test)]
mod tests {
    use super::*;
    use rscue_core::{MaterializedStruct, MaterializedValue};

    #[test]
    fn json_string_escaping_and_custom_indent() {
        let mut buf = String::new();
        write_json_string(&mut buf, "a<b>c&d\"e\\f\x00\x1fé\u{2028}\u{2029}", true).unwrap();
        assert_eq!(
            buf,
            "\"a\\u003cb\\u003ec\\u0026d\\\"e\\\\f\\u0000\\u001fé\\u2028\\u2029\""
        );

        let mut buf_plain = String::new();
        write_json_string(&mut buf_plain, "a<b>c&d\u{2028}", false).unwrap();
        assert_eq!(buf_plain, "\"a<b>c&d\u{2028}\"");

        let obj = MaterializedValue::Struct(
            MaterializedStruct::new().with_field("k", MaterializedValue::int(1)),
        );
        let out = JsonExporter::new(JsonOptions::pretty().with_indent(2).with_trailing_newline(false))
            .export_to_string(&obj)
            .unwrap();
        assert_eq!(out, "{\n  \"k\": 1\n}");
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
                FieldInfo::regular("req").required(true),
                MaterializedValue::String(None),
            );
        let root_val = MaterializedValue::Struct(root);

        assert!(JsonExporter::compact().export_to_string(&root_val).is_err());
        let out = JsonExporter::new(JsonOptions::compact().with_lenient(true))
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
            JsonExporter::new(JsonOptions::compact().with_lenient(true))
                .export_to_string(&hard)
                .is_err()
        );
    }
}
