//! Native zero-dependency YAML 1.2 exporter matching Go `cue export --out yaml` semantics.

use rescue_core::{ValueKind, ValueView};

use crate::common::{
    bottom_error, check_non_optional_bottoms, incomplete_error, resolve_concrete_view,
    write_base64, write_cue_float, write_cue_int,
};
use crate::error::{ExportError, PathNode, format_path};
use crate::format::Exporter;
use crate::options::YamlOptions;
use crate::writer::FormatWriter;

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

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

impl YamlExporter {
    /// Creates a [`YamlExporter`] with the given [`YamlOptions`].
    #[inline]
    pub const fn new(options: YamlOptions) -> Self {
        Self { options }
    }

    fn write_value<V, W>(
        &self,
        value: &V,
        w: &mut W,
        indent: usize,
        pos: YamlPos,
        path: Option<&PathNode<'_>>,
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
                    write_cue_float(w, f, true)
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
            ValueKind::Struct => self.write_struct(value, w, indent, pos, path),
            ValueKind::List => self.write_list(value, w, indent, pos, path),
            ValueKind::Disjunction => match value.default_view() {
                Some(def) => {
                    let resolved = resolve_concrete_view(def, path)?;
                    self.write_value(resolved, w, indent, pos, path)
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
        value: &V,
        w: &mut W,
        indent: usize,
        pos: YamlPos,
        path: Option<&PathNode<'_>>,
    ) -> Result<(), ExportError>
    where
        V: ValueView + ?Sized,
        W: FormatWriter + ?Sized,
    {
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
            self.write_value(child, w, field_indent, YamlPos::MapValue, Some(&field_path))?;
        }

        Ok(())
    }

    fn write_list<V, W>(
        &self,
        value: &V,
        w: &mut W,
        indent: usize,
        pos: YamlPos,
        path: Option<&PathNode<'_>>,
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
                self.write_value(elem, w, item_indent, YamlPos::SeqItem, Some(&elem_path))?;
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
        if needs_yaml_quotes(s, false) {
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
        self.write_value(value, writer, 0, YamlPos::Root, None)?;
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
    if needs_yaml_quotes(key, true) {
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
            || (!ch.is_control() && !matches!(ch, '\u{0085}' | '\u{2028}' | '\u{2029}' | '\u{007f}'))
    })
}

fn needs_yaml_quotes(s: &str, is_key: bool) -> bool {
    if s.is_empty() || s.len() > 512 {
        return true;
    }
    let bytes = s.as_bytes();
    if matches!(bytes[0], b' ' | b'\t') || matches!(bytes[bytes.len() - 1], b' ' | b'\t') {
        return true;
    }

    // YAML indicator prefixes
    match bytes[0] {
        b'#' | b'&' | b'*' | b'!' | b'|' | b'>' | b'\'' | b'"' | b'%' | b'@' | b'`' | b'{'
        | b'}' | b'[' | b']' | b',' => return true,
        b':' | b'?' => return true,
        b'-' if bytes.len() == 1 || matches!(bytes[1], b' ' | b'\t') => return true,
        _ => {}
    }

    if s == "<<" {
        return true;
    }

    // Control characters or non-printable Unicode line/paragraph separators
    for ch in s.chars() {
        if ch.is_control() || matches!(ch, '\u{0085}' | '\u{2028}' | '\u{2029}') {
            return true;
        }
    }

    // Inline comment or mapping indicator anywhere in string
    if bytes[bytes.len() - 1] == b':' {
        return true;
    }
    for i in 0..bytes.len() {
        let b = bytes[i];
        if is_key && matches!(b, b':' | b'{' | b'}' | b'[' | b']' | b',') {
            return true;
        }
        if b == b':' && i + 1 < bytes.len() && matches!(bytes[i + 1], b' ' | b'\t') {
            return true;
        }
        if b == b'#' && i > 0 && matches!(bytes[i - 1], b' ' | b'\t') {
            return true;
        }
    }

    // Ambiguous YAML 1.1 / 1.2 keywords (case-insensitive)
    if s.eq_ignore_ascii_case("true")
        || s.eq_ignore_ascii_case("false")
        || s.eq_ignore_ascii_case("null")
        || s.eq_ignore_ascii_case("yes")
        || s.eq_ignore_ascii_case("no")
        || s.eq_ignore_ascii_case("on")
        || s.eq_ignore_ascii_case("off")
        || s.eq_ignore_ascii_case("y")
        || s.eq_ignore_ascii_case("n")
        || s == "~"
        || s.eq_ignore_ascii_case(".inf")
        || s.eq_ignore_ascii_case("+.inf")
        || s.eq_ignore_ascii_case("-.inf")
        || s.eq_ignore_ascii_case(".nan")
    {
        return true;
    }

    looks_like_yaml_number_or_timestamp(s)
}

fn looks_like_yaml_number_or_timestamp(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return false;
    }

    // YAML timestamp prefix: YYYY-MM... (4 digits + '-')
    if bytes.len() >= 5
        && bytes[0..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
    {
        return true;
    }

    // Only numbers starting with sign, digit, or '.' can be implicitly typed as YAML int/float.
    let unsigned = match bytes[0] {
        b'+' | b'-' => &s[1..],
        _ => s,
    };
    if unsigned.is_empty() {
        return false;
    }
    let ub = unsigned.as_bytes();

    // Radix integers: 0x..., 0o..., 0b...
    if ub.len() > 2 && ub[0] == b'0' && matches!(ub[1], b'x' | b'X' | b'o' | b'O' | b'b' | b'B') {
        let rest = &ub[2..];
        let valid = match ub[1] {
            b'x' | b'X' => rest.iter().all(|&c| c.is_ascii_hexdigit() || c == b'_'),
            b'o' | b'O' => rest.iter().all(|&c| matches!(c, b'0'..=b'7' | b'_')),
            _ => rest.iter().all(|&c| matches!(c, b'0' | b'1' | b'_')),
        };
        if valid {
            return true;
        }
    }

    // Base-60 sexagesimal (YAML 1.1 compatibility, e.g. "12:30")
    if ub[0].is_ascii_digit()
        && ub.contains(&b':')
        && ub
            .iter()
            .all(|&c| c.is_ascii_digit() || c == b':' || c == b'.' || c == b'_')
    {
        return true;
    }

    // Decimal integer or float (with optional '_' separators)
    if !ub[0].is_ascii_digit() && ub[0] != b'.' {
        return false;
    }

    let mut idx = 0usize;
    let mut has_digits = false;
    while idx < ub.len() && (ub[idx].is_ascii_digit() || ub[idx] == b'_') {
        if ub[idx].is_ascii_digit() {
            has_digits = true;
        }
        idx += 1;
    }
    if idx < ub.len() && ub[idx] == b'.' {
        idx += 1;
        while idx < ub.len() && (ub[idx].is_ascii_digit() || ub[idx] == b'_') {
            if ub[idx].is_ascii_digit() {
                has_digits = true;
            }
            idx += 1;
        }
    }
    if !has_digits {
        return false;
    }
    if idx < ub.len() && matches!(ub[idx], b'e' | b'E') {
        idx += 1;
        if idx < ub.len() && matches!(ub[idx], b'+' | b'-') {
            idx += 1;
        }
        let mut exp_digits = false;
        while idx < ub.len() && (ub[idx].is_ascii_digit() || ub[idx] == b'_') {
            if ub[idx].is_ascii_digit() {
                exp_digits = true;
            }
            idx += 1;
        }
        if !exp_digits {
            return false;
        }
    }
    idx == ub.len()
}

fn write_yaml_double_quoted<W: FormatWriter + ?Sized>(
    w: &mut W,
    s: &str,
) -> Result<(), ExportError> {
    w.write_byte(b'"')?;
    let mut start = 0usize;

    for (idx, ch) in s.char_indices() {
        let escape = match ch {
            '"' => Some("\\\""),
            '\\' => Some("\\\\"),
            '\0' => Some("\\0"),
            '\x07' => Some("\\a"),
            '\x08' => Some("\\b"),
            '\t' => Some("\\t"),
            '\n' => Some("\\n"),
            '\x0b' => Some("\\v"),
            '\x0c' => Some("\\f"),
            '\r' => Some("\\r"),
            '\x1b' => Some("\\e"),
            _ if (ch as u32) < 0x20 || ch == '\x7f' => None,
            '\u{0085}' => Some("\\N"),
            '\u{2028}' => Some("\\L"),
            '\u{2029}' => Some("\\P"),
            _ => continue,
        };

        if start < idx {
            w.write_str(&s[start..idx])?;
        }
        if let Some(seq) = escape {
            w.write_str(seq)?;
        } else {
            let b = ch as u8;
            let esc = [
                b'\\',
                b'x',
                HEX_LOWER[(b >> 4) as usize],
                HEX_LOWER[(b & 0x0f) as usize],
            ];
            w.write_bytes_raw(&esc)?;
        }
        start = idx + ch.len_utf8();
    }

    if start < s.len() {
        w.write_str(&s[start..])?;
    }
    w.write_byte(b'"')
}

#[cfg(test)]
mod tests {
    use super::*;
    use rescue_core::{MaterializedList, MaterializedStruct, MaterializedValue};

    #[test]
    fn yaml_quoting_predicates_and_options() {
        assert!(needs_yaml_quotes("", false));
        assert!(needs_yaml_quotes("true", false));
        assert!(needs_yaml_quotes("12:30", false));
        assert!(needs_yaml_quotes("2025-05-01", false));
        assert!(needs_yaml_quotes("foo:bar", true));
        assert!(!needs_yaml_quotes("foo:bar", false));
        assert!(!needs_yaml_quotes("v1.2.3", false));
        assert!(!needs_yaml_quotes("--flag", false));

        let val = MaterializedValue::Struct(MaterializedStruct::new().with_field(
            "items",
            MaterializedValue::List(MaterializedList::closed(vec![
                MaterializedValue::int(1),
                MaterializedValue::int(2),
            ])),
        ));
        let no_indent_seq = YamlExporter::new(
            YamlOptions::new()
                .with_indent_sequences(false)
                .with_trailing_newline(false),
        )
        .export_to_string(&val)
        .unwrap();
        assert_eq!(no_indent_seq, "items:\n- 1\n- 2");
    }
}
