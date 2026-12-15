//! High-performance JSON validation, formatting, marshaling, and arbitrary-precision unmarshaling.

use std::convert::Infallible;
use std::fmt::Write as _;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use rscue_core::encoding::{JsonEscaping, write_json_escaped};
use rscue_core::num::{CueInt, parse_cue_float, parse_cue_int};
use rscue_core::value::{
    BottomKind, MaterializedList, MaterializedStruct, MaterializedValue, ValidatorError, ValueKind,
    ValueView, ValueViewExt,
};

use crate::helpers::{check_not_bottom, is_incomplete_kind, unwrap_default};

/// Returns `true` if `src` is a single valid RFC 8259 JSON value (with optional whitespace).
#[must_use]
pub fn is_valid_json(src: &[u8]) -> bool {
    let Ok(s) = std::str::from_utf8(src) else {
        return false;
    };
    let mut p = JsonScanner::new(s.as_bytes());
    p.skip_ws();
    if p.scan_value().is_err() {
        return false;
    }
    p.skip_ws();
    p.pos == p.bytes.len()
}

/// Elides insignificant whitespace from JSON `src`, matching Go `encoding/json.Compact`.
///
/// # Errors
///
/// Returns an error if compact json fails.
pub fn compact_json(src: &[u8]) -> Result<String, ValidatorError> {
    let s = std::str::from_utf8(src)
        .map_err(|_| ValidatorError::new(BottomKind::EvalError, "json: invalid UTF-8 input"))?;
    let mut out = String::with_capacity(s.len());
    format_json_tokens(s, None, &mut out)?;
    Ok(out)
}

/// Indents JSON `src` with `prefix` and `indent`, matching Go `encoding/json.Indent`.
///
/// # Errors
///
/// Returns an error if indent json fails.
pub fn indent_json(src: &[u8], prefix: &str, indent: &str) -> Result<String, ValidatorError> {
    let s = std::str::from_utf8(src)
        .map_err(|_| ValidatorError::new(BottomKind::EvalError, "json: invalid UTF-8 input"))?;
    let mut out = String::with_capacity(s.len() * 2);
    format_json_tokens(s, Some((prefix, indent)), &mut out)?;
    Ok(out)
}

/// Escapes `<`, `>`, `&`, U+2028, and U+2029 inside `src`, matching Go `encoding/json.HTMLEscape`.
#[must_use]
pub fn html_escape_json(src: &[u8]) -> String {
    let s = String::from_utf8_lossy(src);
    let mut out = String::with_capacity(s.len() + 16);
    append_json_escaped(&s, JsonEscaping::HtmlOnly, &mut out);
    out
}

/// Marshals any concrete [`ValueView`] directly into compact JSON without an intermediate DOM.
///
/// # Errors
///
/// Returns an error if marshal json fails.
pub fn marshal_json(v: &dyn ValueView) -> Result<String, ValidatorError> {
    let mut out = String::with_capacity(128);
    write_value_json(v, &mut out)?;
    Ok(out)
}

/// Marshals a list of values as newline-delimited JSON objects (`encoding/json.MarshalStream`).
///
/// # Errors
///
/// Returns an error if marshal json stream fails.
pub fn marshal_json_stream(v: &dyn ValueView) -> Result<String, ValidatorError> {
    let v = unwrap_default(v);
    check_not_bottom(v)?;
    if v.kind() != ValueKind::List {
        if is_incomplete_kind(v.kind()) {
            return Err(ValidatorError::incomplete(
                "incomplete list in MarshalStream",
            ));
        }
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            format!("json.MarshalStream requires a list, got {:?}", v.kind()),
        ));
    }
    let mut out = String::new();
    for elem in v.iter_list() {
        write_value_json(elem, &mut out)?;
        out.push('\n');
    }
    Ok(out)
}

/// Unmarshals a single strict JSON value into a [`MaterializedValue`],
/// preserving arbitrary-precision integers vs base-10 floats.
///
/// # Errors
///
/// Returns an error if unmarshal json fails.
pub fn unmarshal_json(src: &[u8]) -> Result<MaterializedValue, ValidatorError> {
    let s = std::str::from_utf8(src)
        .map_err(|_| ValidatorError::new(BottomKind::EvalError, "json: invalid UTF-8 input"))?;
    let mut p = JsonParser::new(s);
    p.skip_ws();
    let val = p.parse_value()?;
    p.skip_ws();
    if p.pos != p.bytes.len() {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            "json: unexpected trailing content after top-level value",
        ));
    }
    Ok(val)
}

/// Unmarshals a whitespace-separated stream of JSON values into [`MaterializedValue::List`].
///
/// # Errors
///
/// Returns an error if unmarshal json stream fails.
pub fn unmarshal_json_stream(src: &[u8]) -> Result<MaterializedValue, ValidatorError> {
    let s = std::str::from_utf8(src)
        .map_err(|_| ValidatorError::new(BottomKind::EvalError, "json: invalid UTF-8 input"))?;
    let mut p = JsonParser::new(s);
    let mut items = Vec::new();
    loop {
        p.skip_ws();
        if p.pos >= p.bytes.len() {
            break;
        }
        items.push(p.parse_value()?);
    }
    Ok(MaterializedValue::List(MaterializedList::closed(items)))
}

fn write_value_json(v: &dyn ValueView, out: &mut String) -> Result<(), ValidatorError> {
    let v = unwrap_default(v);
    check_not_bottom(v)?;
    match v.kind() {
        ValueKind::Null => out.push_str("null"),
        ValueKind::Bool => {
            let b = v
                .as_bool()
                .ok_or_else(|| ValidatorError::incomplete("non-concrete bool in json.Marshal"))?;
            out.push_str(if b { "true" } else { "false" });
        }
        ValueKind::Int => {
            let i = v
                .as_int()
                .ok_or_else(|| ValidatorError::incomplete("non-concrete int in json.Marshal"))?;
            let _ = write!(out, "{i}");
        }
        ValueKind::Float => {
            let f = v
                .as_float()
                .ok_or_else(|| ValidatorError::incomplete("non-concrete float in json.Marshal"))?;
            let _ = write!(out, "{f}");
        }
        ValueKind::String => {
            let s = v
                .as_str()
                .ok_or_else(|| ValidatorError::incomplete("non-concrete string in json.Marshal"))?;
            write_json_string(s, out);
        }
        ValueKind::Bytes => {
            let b = v
                .as_bytes()
                .ok_or_else(|| ValidatorError::incomplete("non-concrete bytes in json.Marshal"))?;
            out.push('"');
            BASE64_STD.encode_string(b, out);
            out.push('"');
        }
        ValueKind::List => {
            out.push('[');
            for (idx, elem) in v.iter_list().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_value_json(elem, out)?;
            }
            out.push(']');
        }
        ValueKind::Struct => {
            out.push('{');
            let mut first = true;
            for (info, field_val) in v.iter_fields() {
                if info.is_required {
                    return Err(ValidatorError::incomplete(format!(
                        "missing required field '{}' in json.Marshal",
                        info.label
                    )));
                }
                if !info.is_exported_data() {
                    continue;
                }
                if !first {
                    out.push(',');
                }
                first = false;
                write_json_string(&info.label, out);
                out.push(':');
                write_value_json(field_val, out)?;
            }
            out.push('}');
        }
        ValueKind::Top
        | ValueKind::Number
        | ValueKind::Bound
        | ValueKind::Disjunction
        | ValueKind::Validator => {
            return Err(ValidatorError::incomplete(format!(
                "non-concrete value of kind {:?} in json.Marshal",
                v.kind()
            )));
        }
        ValueKind::Bottom => unreachable!("checked above"),
    }
    Ok(())
}

fn write_json_string(s: &str, out: &mut String) {
    out.push('"');
    append_json_escaped(s, JsonEscaping::String, out);
    out.push('"');
}

fn append_json_escaped(s: &str, escaping: JsonEscaping, out: &mut String) {
    write_json_escaped(s, escaping, |part| {
        out.push_str(part);
        Ok::<_, Infallible>(())
    })
    .unwrap();
}

fn format_json_tokens(
    src: &str,
    indent_cfg: Option<(&str, &str)>,
    out: &mut String,
) -> Result<(), ValidatorError> {
    let mut scanner = JsonScanner::new(src.as_bytes());
    scanner.skip_ws();
    let start_pos = scanner.pos;
    if scanner.scan_value().is_err() {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            "json: invalid JSON syntax",
        ));
    }
    let val_end = scanner.pos;
    scanner.skip_ws();
    if scanner.pos != scanner.bytes.len() {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            "json: unexpected trailing content",
        ));
    }
    let trailing_ws = &src[val_end..];

    // Second pass over validated slice [start_pos..val_end] emitting compact/indented output.
    let bytes = &src.as_bytes()[start_pos..val_end];
    let mut i = 0;
    let mut depth = 0usize;
    let mut need_indent = false;

    let write_newline_indent = |out: &mut String, depth: usize, prefix: &str, indent: &str| {
        out.push('\n');
        out.push_str(prefix);
        for _ in 0..depth {
            out.push_str(indent);
        }
    };

    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b' ' | b'\t' | b'\r' | b'\n' => {
                i += 1;
            }
            b'"' => {
                if need_indent && let Some((prefix, indent)) = indent_cfg {
                    write_newline_indent(out, depth, prefix, indent);
                }
                need_indent = false;
                let str_start = i;
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 2;
                    } else if bytes[i] == b'"' {
                        i += 1;
                        break;
                    } else {
                        i += 1;
                    }
                }
                out.push_str(&src[start_pos + str_start..start_pos + i]);
            }
            b'{' | b'[' => {
                if need_indent && let Some((prefix, indent)) = indent_cfg {
                    write_newline_indent(out, depth, prefix, indent);
                }
                need_indent = false;
                out.push(b as char);
                let close = if b == b'{' { b'}' } else { b']' };
                i += 1;
                // Check if empty container `{}` or `[]`
                let mut peek = i;
                while peek < bytes.len() && matches!(bytes[peek], b' ' | b'\t' | b'\r' | b'\n') {
                    peek += 1;
                }
                if peek < bytes.len() && bytes[peek] == close {
                    out.push(close as char);
                    i = peek + 1;
                } else {
                    depth += 1;
                    if indent_cfg.is_some() {
                        need_indent = true;
                    }
                }
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                if let Some((prefix, indent)) = indent_cfg {
                    write_newline_indent(out, depth, prefix, indent);
                }
                need_indent = false;
                out.push(b as char);
                i += 1;
            }
            b',' => {
                out.push(',');
                if indent_cfg.is_some() {
                    need_indent = true;
                }
                i += 1;
            }
            b':' => {
                out.push(':');
                if indent_cfg.is_some() {
                    out.push(' ');
                }
                i += 1;
            }
            _ => {
                if need_indent && let Some((prefix, indent)) = indent_cfg {
                    write_newline_indent(out, depth, prefix, indent);
                }
                need_indent = false;
                let tok_start = i;
                while i < bytes.len()
                    && !matches!(
                        bytes[i],
                        b' ' | b'\t'
                            | b'\r'
                            | b'\n'
                            | b','
                            | b':'
                            | b'{'
                            | b'}'
                            | b'['
                            | b']'
                            | b'"'
                    )
                {
                    i += 1;
                }
                out.push_str(&src[start_pos + tok_start..start_pos + i]);
            }
        }
    }

    if indent_cfg.is_some() {
        // Preserve trailing whitespace characters after the top-level JSON value, matching Go `json.Indent`.
        out.push_str(trailing_ws);
    }
    Ok(())
}

struct JsonScanner<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonScanner<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }

    fn scan_value(&mut self) -> Result<(), ()> {
        let b = *self.bytes.get(self.pos).ok_or(())?;
        match b {
            b'{' => self.scan_object(),
            b'[' => self.scan_array(),
            b'"' => self.scan_string(),
            b't' => self.expect_literal(b"true"),
            b'f' => self.expect_literal(b"false"),
            b'n' => self.expect_literal(b"null"),
            b'-' | b'0'..=b'9' => self.scan_number(),
            _ => Err(()),
        }
    }

    fn expect_literal(&mut self, lit: &[u8]) -> Result<(), ()> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err(())
        }
    }

    #[expect(
        clippy::branches_sharing_code,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    fn scan_string(&mut self) -> Result<(), ()> {
        if self.bytes.get(self.pos) != Some(&b'"') {
            return Err(());
        }
        self.pos += 1;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(());
            }
            if b < 0x20 {
                return Err(());
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = *self.bytes.get(self.pos).ok_or(())?;
                match esc {
                    b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => self.pos += 1,
                    b'u' => {
                        self.pos += 1;
                        for _ in 0..4 {
                            let h = *self.bytes.get(self.pos).ok_or(())?;
                            if !h.is_ascii_hexdigit() {
                                return Err(());
                            }
                            self.pos += 1;
                        }
                    }
                    _ => return Err(()),
                }
            } else {
                self.pos += 1;
            }
        }
        Err(())
    }

    fn scan_number(&mut self) -> Result<(), ()> {
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        let first = *self.bytes.get(self.pos).ok_or(())?;
        match first {
            b'0' => {
                self.pos += 1;
            }
            b'1'..=b'9' => {
                self.pos += 1;
                while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                    self.pos += 1;
                }
            }
            _ => return Err(()),
        }
        if self.bytes.get(self.pos) == Some(&b'.') {
            self.pos += 1;
            let d = *self.bytes.get(self.pos).ok_or(())?;
            if !d.is_ascii_digit() {
                return Err(());
            }
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
        }
        if matches!(self.bytes.get(self.pos), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.bytes.get(self.pos), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let d = *self.bytes.get(self.pos).ok_or(())?;
            if !d.is_ascii_digit() {
                return Err(());
            }
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
        }
        Ok(())
    }

    fn scan_array(&mut self) -> Result<(), ()> {
        self.pos += 1; // '['
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b']') {
            self.pos += 1;
            return Ok(());
        }
        loop {
            self.skip_ws();
            self.scan_value()?;
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(&b',') => self.pos += 1,
                Some(&b']') => {
                    self.pos += 1;
                    return Ok(());
                }
                _ => return Err(()),
            }
        }
    }

    fn scan_object(&mut self) -> Result<(), ()> {
        self.pos += 1; // '{'
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b'}') {
            self.pos += 1;
            return Ok(());
        }
        loop {
            self.skip_ws();
            self.scan_string()?;
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b':') {
                return Err(());
            }
            self.pos += 1;
            self.skip_ws();
            self.scan_value()?;
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(&b',') => self.pos += 1,
                Some(&b'}') => {
                    self.pos += 1;
                    return Ok(());
                }
                _ => return Err(()),
            }
        }
    }
}

struct JsonParser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }

    #[expect(
        clippy::unused_self,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    fn err(&self, msg: impl Into<String>) -> ValidatorError {
        ValidatorError::new(BottomKind::EvalError, format!("json: {}", msg.into()))
    }

    fn parse_value(&mut self) -> Result<MaterializedValue, ValidatorError> {
        let &b = self
            .bytes
            .get(self.pos)
            .ok_or_else(|| self.err("unexpected end of JSON"))?;
        match b {
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b'"' => self.parse_string().map(MaterializedValue::string),
            b't' => {
                if self.bytes[self.pos..].starts_with(b"true") {
                    self.pos += 4;
                    Ok(MaterializedValue::Bool(Some(true)))
                } else {
                    Err(self.err("invalid literal"))
                }
            }
            b'f' => {
                if self.bytes[self.pos..].starts_with(b"false") {
                    self.pos += 5;
                    Ok(MaterializedValue::Bool(Some(false)))
                } else {
                    Err(self.err("invalid literal"))
                }
            }
            b'n' => {
                if self.bytes[self.pos..].starts_with(b"null") {
                    self.pos += 4;
                    Ok(MaterializedValue::Null)
                } else {
                    Err(self.err("invalid literal"))
                }
            }
            b'-' | b'0'..=b'9' => self.parse_number(),
            other => Err(self.err(format!("unexpected character '{}'", other as char))),
        }
    }

    fn parse_number(&mut self) -> Result<MaterializedValue, ValidatorError> {
        let start = self.pos;
        let mut scanner = JsonScanner {
            bytes: self.bytes,
            pos: self.pos,
        };
        scanner
            .scan_number()
            .map_err(|()| self.err("invalid number"))?;
        self.pos = scanner.pos;
        let num_str = &self.src[start..self.pos];
        if num_str.contains(['.', 'e', 'E']) {
            let f = parse_cue_float(num_str).map_err(|e| self.err(e.to_string()))?;
            Ok(MaterializedValue::Float(Some(f)))
        } else {
            let i: CueInt = if num_str == "-0" {
                CueInt::Small(0)
            } else {
                parse_cue_int(num_str).map_err(|e| self.err(e.to_string()))?
            };
            Ok(MaterializedValue::Int(Some(i)))
        }
    }

    fn parse_string(&mut self) -> Result<String, ValidatorError> {
        if self.bytes.get(self.pos) != Some(&b'"') {
            return Err(self.err("expected string"));
        }
        self.pos += 1;
        let mut out = String::new();
        let mut chunk_start = self.pos;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                out.push_str(&self.src[chunk_start..self.pos]);
                self.pos += 1;
                return Ok(out);
            }
            if b < 0x20 {
                return Err(self.err("unescaped control character in string"));
            }
            if b == b'\\' {
                out.push_str(&self.src[chunk_start..self.pos]);
                self.pos += 1;
                let &esc = self
                    .bytes
                    .get(self.pos)
                    .ok_or_else(|| self.err("unterminated escape sequence"))?;
                match esc {
                    b'"' => {
                        out.push('"');
                        self.pos += 1;
                    }
                    b'\\' => {
                        out.push('\\');
                        self.pos += 1;
                    }
                    b'/' => {
                        out.push('/');
                        self.pos += 1;
                    }
                    b'b' => {
                        out.push('\x08');
                        self.pos += 1;
                    }
                    b'f' => {
                        out.push('\x0c');
                        self.pos += 1;
                    }
                    b'n' => {
                        out.push('\n');
                        self.pos += 1;
                    }
                    b'r' => {
                        out.push('\r');
                        self.pos += 1;
                    }
                    b't' => {
                        out.push('\t');
                        self.pos += 1;
                    }
                    b'u' => {
                        self.pos += 1;
                        let code = self.parse_hex4()?;
                        if (0xd800..=0xdbff).contains(&code) {
                            if self.bytes.get(self.pos..self.pos + 2) == Some(b"\\u") {
                                let saved = self.pos;
                                self.pos += 2;
                                if let Ok(low) = self.parse_hex4()
                                    && (0xdc00..=0xdfff).contains(&low)
                                {
                                    let combined = 0x10000
                                        + (((u32::from(code) - 0xd800) << 10)
                                            | (u32::from(low) - 0xdc00));
                                    out.push(char::from_u32(combined).unwrap_or('\u{FFFD}'));
                                    chunk_start = self.pos;
                                    continue;
                                }
                                self.pos = saved;
                            }
                            out.push('\u{FFFD}');
                        } else if (0xdc00..=0xdfff).contains(&code) {
                            out.push('\u{FFFD}');
                        } else {
                            out.push(char::from_u32(u32::from(code)).unwrap_or('\u{FFFD}'));
                        }
                    }
                    _ => return Err(self.err("invalid escape sequence")),
                }
                chunk_start = self.pos;
            } else {
                self.pos += 1;
            }
        }
        Err(self.err("unterminated string"))
    }

    fn parse_hex4(&mut self) -> Result<u16, ValidatorError> {
        let slice = self
            .src
            .get(self.pos..self.pos + 4)
            .ok_or_else(|| self.err("truncated \\uXXXX escape"))?;
        let val = u16::from_str_radix(slice, 16)
            .map_err(|_| self.err("invalid hex in \\uXXXX escape"))?;
        self.pos += 4;
        Ok(val)
    }

    fn parse_array(&mut self) -> Result<MaterializedValue, ValidatorError> {
        self.pos += 1;
        self.skip_ws();
        let mut elems = Vec::new();
        if self.bytes.get(self.pos) == Some(&b']') {
            self.pos += 1;
            return Ok(MaterializedValue::List(MaterializedList::closed(elems)));
        }
        loop {
            self.skip_ws();
            elems.push(self.parse_value()?);
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(&b',') => self.pos += 1,
                Some(&b']') => {
                    self.pos += 1;
                    return Ok(MaterializedValue::List(MaterializedList::closed(elems)));
                }
                _ => return Err(self.err("expected ',' or ']' in array")),
            }
        }
    }

    fn parse_object(&mut self) -> Result<MaterializedValue, ValidatorError> {
        self.pos += 1;
        self.skip_ws();
        let mut st = MaterializedStruct::new();
        if self.bytes.get(self.pos) == Some(&b'}') {
            self.pos += 1;
            return Ok(MaterializedValue::Struct(st));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b':') {
                return Err(self.err("expected ':' after object key"));
            }
            self.pos += 1;
            self.skip_ws();
            let val = self.parse_value()?;
            if let Some((_, existing)) = st.fields.get(&key) {
                let unified = crate::helpers::unify_values(existing, &val)?;
                st = st.with_field(key, unified);
            } else {
                st = st.with_field(key, val);
            }
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(&b',') => self.pos += 1,
                Some(&b'}') => {
                    self.pos += 1;
                    return Ok(MaterializedValue::Struct(st));
                }
                _ => return Err(self.err("expected ',' or '}' in object")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rscue_core::FieldInfo;
    use rscue_core::value::Required;

    #[test]
    fn json_duplicate_fields_and_exact_number_spelling() {
        let json = br#"{"dup":{"x":1},"dup":{"y":2},"int":1234567890123456789012345678901234567890,"float":1234567890123456789012345678901234567890.5}"#;
        let value = unmarshal_json(json).unwrap();
        let kinds: Vec<_> = value.iter_fields().map(|(_, child)| child.kind()).collect();
        assert_eq!(kinds, [ValueKind::Struct, ValueKind::Int, ValueKind::Float]);
        assert_eq!(
            marshal_json(&value).unwrap(),
            r#"{"dup":{"x":1,"y":2},"int":1234567890123456789012345678901234567890,"float":1234567890123456789012345678901234567890.5}"#
        );
        assert_eq!(
            unmarshal_json(br#"{"x":1,"x":2}"#).unwrap_err().kind,
            BottomKind::Conflict
        );
    }

    #[test]
    fn json_surrogate_pairs_and_malformed_escapes() {
        let decoded = unmarshal_json(br#""\ud800\u0041\udf00\ud83d\ude00""#).unwrap();
        assert_eq!(decoded.as_str(), Some("�A�😀"));
        assert!(unmarshal_json(br#""\ud800\u00""#).is_err());
    }

    #[test]
    fn json_escaping_and_field_policy() {
        let mut hidden = FieldInfo::regular("_hidden");
        hidden.is_hidden = true;
        let value = MaterializedStruct::new()
            .with_field("<key>", MaterializedValue::string("<>&\u{2028}\u{2029}"))
            .with_field_info(hidden.clone(), MaterializedValue::int(1))
            .with_field_info(FieldInfo::definition("#Def"), MaterializedValue::int(2));

        let marshaled = marshal_json(&MaterializedValue::Struct(value.clone())).unwrap();
        assert_eq!(marshaled, "{\"<key>\":\"<>&\u{2028}\u{2029}\"}");
        assert_eq!(
            html_escape_json(marshaled.as_bytes()),
            r#"{"\u003ckey\u003e":"\u003c\u003e\u0026\u2028\u2029"}"#
        );

        let value =
            value.with_field_info(hidden.required(Required::Yes), MaterializedValue::int(1));
        let error = marshal_json(&MaterializedValue::Struct(value)).unwrap_err();
        assert_eq!(error.kind, BottomKind::Incomplete);
    }
}
