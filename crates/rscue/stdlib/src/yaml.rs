//! Clean, spec-compliant YAML 1.2 parser and emitter for `encoding/yaml`.
//!
//! Preserves CUE's distinction between `int` and `float`, uses YAML 1.2 scalar
//! typing (so `yes`/`no`/`on`/`off` remain strings), supports multi-document
//! streams (`---` / `...`), anchors/aliases, flow collections, block scalars
//! (`|`, `>`), and `!!binary` byte sequences.

use rscue_core::encoding::IsKey;
use std::collections::HashMap;
use std::convert::Infallible;
use std::fmt::Write as _;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use num_bigint::BigInt;
use rscue_core::encoding::{YamlScalarStyle, write_yaml_quoted, yaml_needs_quotes};
use rscue_core::num::{CueInt, parse_cue_float, parse_cue_int};
use rscue_core::value::{
    BottomKind, MaterializedList, MaterializedStruct, MaterializedValue, ValidatorError, ValueKind,
    ValueView, ValueViewExt,
};

use crate::helpers::{check_not_bottom, is_incomplete_kind, unify_values, unwrap_default};

/// Returns `true` if `src` is valid YAML (single document or stream).
#[must_use]
pub fn is_valid_yaml(src: &[u8]) -> bool {
    unmarshal_yaml_stream(src).is_ok()
}

/// Marshals a concrete [`ValueView`] to a YAML 1.2 string.
///
/// # Errors
///
/// Returns an error if marshal yaml fails.
pub fn marshal_yaml(v: &dyn ValueView) -> Result<String, ValidatorError> {
    let mut out = String::with_capacity(128);
    emit_yaml_root(v, &mut out)?;
    if !out.ends_with('\n') {
        out.push('\n');
    }
    Ok(out)
}

/// Marshals a list of concrete [`ValueView`]s into a multi-document YAML stream (`---\n`).
///
/// # Errors
///
/// Returns an error if marshal yaml stream fails.
pub fn marshal_yaml_stream(v: &dyn ValueView) -> Result<String, ValidatorError> {
    let v = unwrap_default(v);
    check_not_bottom(v)?;
    if v.kind() != ValueKind::List {
        if is_incomplete_kind(v.kind()) {
            return Err(ValidatorError::incomplete(
                "incomplete list in yaml.MarshalStream",
            ));
        }
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            format!("yaml.MarshalStream requires a list, got {:?}", v.kind()),
        ));
    }
    let mut out = String::new();
    for (idx, elem) in v.iter_list().enumerate() {
        if idx > 0 {
            out.push_str("---\n");
        }
        emit_yaml_root(elem, &mut out)?;
        if !out.ends_with('\n') {
            out.push('\n');
        }
    }
    Ok(out)
}

/// Unmarshals a single YAML 1.2 document into a [`MaterializedValue`].
///
/// Fails if the stream contains more than one document.
///
/// # Errors
///
/// Returns an error if unmarshal yaml fails.
pub fn unmarshal_yaml(src: &[u8]) -> Result<MaterializedValue, ValidatorError> {
    let docs = parse_yaml_documents(src)?;
    if docs.len() > 1 {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            "yaml: expected a single YAML document",
        ));
    }
    Ok(docs.into_iter().next().unwrap_or(MaterializedValue::Null))
}

/// Unmarshals a multi-document YAML 1.2 stream into [`MaterializedValue::List`].
///
/// # Errors
///
/// Returns an error if unmarshal yaml stream fails.
pub fn unmarshal_yaml_stream(src: &[u8]) -> Result<MaterializedValue, ValidatorError> {
    let docs = parse_yaml_documents(src)?;
    Ok(MaterializedValue::List(MaterializedList::closed(docs)))
}

/// Decodes a YAML 1.2 stream into a `Vec<MaterializedValue>` of documents.
///
/// # Errors
///
/// Returns an error if parse yaml documents fails.
pub fn parse_yaml_documents(src: &[u8]) -> Result<Vec<MaterializedValue>, ValidatorError> {
    let s = std::str::from_utf8(src)
        .map_err(|_| ValidatorError::new(BottomKind::EvalError, "yaml: invalid UTF-8 input"))?;
    let mut parser = YamlParser::new(s);
    parser.parse_stream()
}

// ============================================================================
// YAML 1.2 Emitter
// ============================================================================

fn emit_yaml_root(v: &dyn ValueView, out: &mut String) -> Result<(), ValidatorError> {
    emit_yaml_value(EmitYamlValueArgs {
        v,
        indent: 0,
        is_root_or_after_newline: true,
        out,
    })
}

struct EmitYamlValueArgs<'a0, 'a1> {
    v: &'a0 dyn ValueView,
    indent: usize,
    is_root_or_after_newline: bool,
    out: &'a1 mut String,
}

#[expect(
    clippy::match_same_arms,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn emit_yaml_value(
    EmitYamlValueArgs {
        v,
        indent,
        is_root_or_after_newline,
        out,
    }: EmitYamlValueArgs<'_, '_>,
) -> Result<(), ValidatorError> {
    let v = unwrap_default(v);
    check_not_bottom(v)?;

    match v.kind() {
        ValueKind::Null => out.push_str("null"),
        ValueKind::Bool => {
            let b = v
                .as_bool()
                .ok_or_else(|| ValidatorError::incomplete("non-concrete bool in yaml.Marshal"))?;
            out.push_str(if b { "true" } else { "false" });
        }
        ValueKind::Int => {
            let i = v
                .as_int()
                .ok_or_else(|| ValidatorError::incomplete("non-concrete int in yaml.Marshal"))?;
            let _ = write!(out, "{i}");
        }
        ValueKind::Float => {
            let f = v
                .as_float()
                .ok_or_else(|| ValidatorError::incomplete("non-concrete float in yaml.Marshal"))?;
            let s = f.to_string();
            out.push_str(&s);
        }
        ValueKind::Bytes => {
            let b = v
                .as_bytes()
                .ok_or_else(|| ValidatorError::incomplete("non-concrete bytes in yaml.Marshal"))?;
            out.push_str("!!binary ");
            out.push_str(&BASE64_STD.encode(b));
        }
        ValueKind::String => {
            let s = v
                .as_str()
                .ok_or_else(|| ValidatorError::incomplete("non-concrete string in yaml.Marshal"))?;
            emit_yaml_string(EmitYamlStringArgs {
                s,
                indent,
                _at_line_start: is_root_or_after_newline,
                out,
            });
        }
        ValueKind::List => {
            if v.list_len() == 0 {
                out.push_str("[]");
                return Ok(());
            }
            for (idx, elem) in v.iter_list().enumerate() {
                if idx > 0 {
                    out.push('\n');
                    push_spaces(out, indent);
                }
                out.push_str("- ");
                let elem_u = unwrap_default(elem);
                match elem_u.kind() {
                    ValueKind::Struct => {
                        let has_fields = elem_u.iter_fields().any(|(i, _)| i.is_exported_data());
                        if has_fields {
                            emit_yaml_value(EmitYamlValueArgs {
                                v: elem_u,
                                indent: indent + 2,
                                is_root_or_after_newline: false,
                                out,
                            })?;
                        } else {
                            out.push_str("{}");
                        }
                    }
                    ValueKind::List if elem_u.list_len() == 0 => {
                        out.push_str("[]");
                    }
                    ValueKind::List => {
                        emit_yaml_value(EmitYamlValueArgs {
                            v: elem_u,
                            indent: indent + 2,
                            is_root_or_after_newline: false,
                            out,
                        })?;
                    }
                    _ => {
                        emit_yaml_value(EmitYamlValueArgs {
                            v: elem_u,
                            indent: indent + 2,
                            is_root_or_after_newline: false,
                            out,
                        })?;
                    }
                }
            }
        }
        ValueKind::Struct => {
            let fields: Vec<_> = v
                .iter_fields()
                .filter(|(info, _)| info.is_required || info.is_exported_data())
                .collect();
            for (info, _) in &fields {
                if info.is_required {
                    return Err(ValidatorError::incomplete(format!(
                        "missing required field '{}' in yaml.Marshal",
                        info.label
                    )));
                }
            }
            if fields.is_empty() {
                out.push_str("{}");
                return Ok(());
            }
            for (idx, (info, field_val)) in fields.into_iter().enumerate() {
                if idx > 0 {
                    out.push('\n');
                    push_spaces(out, indent);
                }
                emit_yaml_key(&info.label, out);
                let fv = unwrap_default(field_val);
                check_not_bottom(fv)?;
                match fv.kind() {
                    ValueKind::Struct => {
                        let child_has_fields = fv
                            .iter_fields()
                            .any(|(i, _)| i.is_exported_data() || i.is_required);
                        if child_has_fields {
                            out.push_str(":\n");
                            push_spaces(out, indent + 2);
                            emit_yaml_value(EmitYamlValueArgs {
                                v: fv,
                                indent: indent + 2,
                                is_root_or_after_newline: true,
                                out,
                            })?;
                        } else {
                            out.push_str(": {}");
                        }
                    }
                    ValueKind::List => {
                        if fv.list_len() == 0 {
                            out.push_str(": []");
                        } else {
                            out.push_str(":\n");
                            push_spaces(out, indent + 2);
                            emit_yaml_value(EmitYamlValueArgs {
                                v: fv,
                                indent: indent + 2,
                                is_root_or_after_newline: true,
                                out,
                            })?;
                        }
                    }
                    _ => {
                        out.push_str(": ");
                        emit_yaml_value(EmitYamlValueArgs {
                            v: fv,
                            indent: indent + 2,
                            is_root_or_after_newline: false,
                            out,
                        })?;
                    }
                }
            }
        }
        ValueKind::Top
        | ValueKind::Number
        | ValueKind::Bound
        | ValueKind::Disjunction
        | ValueKind::Validator => {
            return Err(ValidatorError::incomplete(format!(
                "non-concrete value of kind {:?} in yaml.Marshal",
                v.kind()
            )));
        }
        ValueKind::Bottom => unreachable!("checked above"),
    }
    Ok(())
}

fn push_spaces(out: &mut String, n: usize) {
    for _ in 0..n {
        out.push(' ');
    }
}

fn emit_yaml_key(key: &str, out: &mut String) {
    if is_safe_plain_yaml_scalar(key, IsKey::Yes) {
        out.push_str(key);
    } else {
        emit_yaml_double_quoted(key, out);
    }
}

struct EmitYamlStringArgs<'a0, 'a1> {
    s: &'a0 str,
    indent: usize,
    _at_line_start: bool,
    out: &'a1 mut String,
}

fn emit_yaml_string(
    EmitYamlStringArgs {
        s,
        indent,
        _at_line_start,
        out,
    }: EmitYamlStringArgs<'_, '_>,
) {
    if s.contains('\n')
        && !s.contains('\r')
        && !s.chars().any(|c| c != '\n' && c != '\t' && c.is_control())
    {
        // Use YAML literal block scalar (`|`, `|-`, or `|+`).
        let trailing_newlines = s.bytes().rev().take_while(|&b| b == b'\n').count();
        let chomp = match trailing_newlines {
            0 => "-",
            1 => "",
            _ => "+",
        };
        let body = &s[..s.len() - trailing_newlines];
        let body_indent = if indent == 0 { 2 } else { indent };
        let needs_explicit_indent = body
            .lines()
            .find(|l| !l.is_empty())
            .is_some_and(|l| l.starts_with(' '));
        out.push('|');
        if needs_explicit_indent {
            let _ = write!(out, "2");
        }
        out.push_str(chomp);
        for line in body.split('\n') {
            out.push('\n');
            if !line.is_empty() {
                push_spaces(out, body_indent);
                out.push_str(line);
            }
        }
        for _ in 1..trailing_newlines {
            out.push('\n');
        }
        return;
    }

    if is_safe_plain_yaml_scalar(s, IsKey::No) {
        out.push_str(s);
    } else {
        emit_yaml_double_quoted(s, out);
    }
}

fn emit_yaml_double_quoted(s: &str, out: &mut String) {
    write_yaml_quoted(s, YamlScalarStyle::Marshal, |part| {
        out.push_str(part);
        Ok::<_, Infallible>(())
    })
    .unwrap();
}

fn is_safe_plain_yaml_scalar(s: &str, is_key: IsKey) -> bool {
    let is_key = matches!(is_key, IsKey::Yes);
    !yaml_needs_quotes(
        s,
        if is_key { IsKey::Yes } else { IsKey::No },
        YamlScalarStyle::Marshal,
    ) && !looks_like_yaml_number(s)
}

fn looks_like_yaml_number(s: &str) -> bool {
    let rest = s.strip_prefix(['+', '-']).unwrap_or(s);
    if rest.is_empty() {
        return false;
    }
    if rest.starts_with("0x")
        || rest.starts_with("0X")
        || rest.starts_with("0o")
        || rest.starts_with("0O")
    {
        return true;
    }
    let first = rest.as_bytes()[0];
    if first.is_ascii_digit() || first == b'.' {
        return parse_yaml_int(s).is_some() || parse_yaml_float(s).is_some();
    }
    false
}

// ============================================================================
// YAML 1.2 Parser
// ============================================================================

struct YamlParser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    anchors: HashMap<String, MaterializedValue>,
}

impl<'a> YamlParser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            anchors: HashMap::new(),
        }
    }

    fn err(&self, msg: impl Into<String>) -> ValidatorError {
        let line = self.src[..self.pos].bytes().filter(|&b| b == b'\n').count() + 1;
        ValidatorError::new(
            BottomKind::EvalError,
            format!("yaml: line {line}: {}", msg.into()),
        )
    }

    fn at_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn current_col(&self) -> usize {
        let mut p = self.pos;
        while p > 0 && self.bytes[p - 1] != b'\n' {
            p -= 1;
        }
        self.pos - p
    }

    fn skip_spaces(&mut self) {
        while let Some(b) = self.peek() {
            if b == b' ' {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn skip_spaces_and_comment(&mut self) {
        self.skip_spaces();
        if self.peek() == Some(b'#') {
            while let Some(b) = self.peek() {
                if b == b'\n' || b == b'\r' {
                    break;
                }
                self.pos += 1;
            }
        }
    }

    fn skip_newline(&mut self) -> bool {
        if self.bytes.get(self.pos) == Some(&b'\r') {
            self.pos += 1;
        }
        if self.bytes.get(self.pos) == Some(&b'\n') {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn skip_blank_and_comment_lines(&mut self) -> Result<(), ValidatorError> {
        loop {
            let line_start = self.pos;
            while let Some(b) = self.peek() {
                if b == b' ' {
                    self.pos += 1;
                } else if b == b'\t' {
                    // Check if rest of line is blank/comment.
                    let mut look = self.pos;
                    while look < self.bytes.len() && matches!(self.bytes[look], b' ' | b'\t') {
                        look += 1;
                    }
                    if look >= self.bytes.len() || matches!(self.bytes[look], b'\r' | b'\n' | b'#')
                    {
                        self.pos = look;
                        break;
                    }
                    return Err(self.err("tabs are not allowed for YAML indentation"));
                } else {
                    break;
                }
            }
            if self.peek() == Some(b'#') {
                while let Some(b) = self.peek() {
                    if b == b'\n' || b == b'\r' {
                        break;
                    }
                    self.pos += 1;
                }
            }
            if self.skip_newline() {
                continue;
            }
            if self.at_eof() {
                return Ok(());
            }
            self.pos = line_start;
            return Ok(());
        }
    }

    fn line_indent(&self) -> Result<usize, ValidatorError> {
        let mut p = self.pos;
        while p > 0 && self.bytes[p - 1] != b'\n' {
            p -= 1;
        }
        let mut indent = 0;
        while p < self.bytes.len() {
            match self.bytes[p] {
                b' ' => {
                    indent += 1;
                    p += 1;
                }
                b'\t' => return Err(self.err("tabs are not allowed for YAML indentation")),
                _ => break,
            }
        }
        Ok(indent)
    }

    fn starts_doc_marker(&self, marker: &[u8]) -> bool {
        if self.current_col() != 0 {
            return false;
        }
        if !self.bytes[self.pos..].starts_with(marker) {
            return false;
        }
        match self.bytes.get(self.pos + marker.len()) {
            None => true,
            Some(&b) => matches!(b, b' ' | b'\t' | b'\r' | b'\n'),
        }
    }

    fn parse_stream(&mut self) -> Result<Vec<MaterializedValue>, ValidatorError> {
        // Strip UTF-8 BOM if present.
        if self.src.starts_with('\u{FEFF}') {
            self.pos += '\u{FEFF}'.len_utf8();
        }
        let mut docs = Vec::new();
        let mut saw_any_doc = false;

        loop {
            self.skip_blank_and_comment_lines()?;
            if self.at_eof() {
                break;
            }
            // Handle %YAML / %TAG directives.
            while self.current_col() == 0 && self.peek() == Some(b'%') {
                while let Some(b) = self.peek() {
                    if b == b'\n' || b == b'\r' {
                        break;
                    }
                    self.pos += 1;
                }
                self.skip_newline();
                self.skip_blank_and_comment_lines()?;
            }
            if self.at_eof() {
                break;
            }

            if self.starts_doc_marker(b"...") {
                self.pos += 3;
                self.skip_spaces_and_comment();
                self.skip_newline();
                continue;
            }

            let mut explicit_start = false;
            if self.starts_doc_marker(b"---") {
                explicit_start = true;
                self.pos += 3;
                self.skip_spaces_and_comment();
                if self.peek().is_some_and(|b| b == b'\r' || b == b'\n') {
                    self.skip_newline();
                }
            }

            self.anchors.clear();
            saw_any_doc = true;
            self.skip_blank_and_comment_lines()?;
            if self.at_eof()
                || (explicit_start
                    && (self.starts_doc_marker(b"---") || self.starts_doc_marker(b"...")))
            {
                docs.push(MaterializedValue::Null);
                continue;
            }
            if self.starts_doc_marker(b"...") {
                self.pos += 3;
                self.skip_spaces_and_comment();
                self.skip_newline();
                docs.push(MaterializedValue::Null);
                continue;
            }

            let doc = self.parse_node(0, NodeCtx::Block)?;
            docs.push(doc);

            self.skip_blank_and_comment_lines()?;
            if self.starts_doc_marker(b"...") {
                self.pos += 3;
                self.skip_spaces_and_comment();
                self.skip_newline();
            }
        }

        if !saw_any_doc {
            docs.push(MaterializedValue::Null);
        }
        Ok(docs)
    }

    fn parse_properties(&mut self) -> Result<(Option<String>, Option<String>), ValidatorError> {
        let mut tag: Option<String> = None;
        let mut anchor: Option<String> = None;
        loop {
            self.skip_spaces();
            match self.peek() {
                Some(b'!') if tag.is_none() => {
                    self.pos += 1;
                    let start = self.pos;
                    if self.peek() == Some(b'<') {
                        self.pos += 1;
                        while let Some(b) = self.peek() {
                            if b == b'>' {
                                self.pos += 1;
                                break;
                            }
                            self.pos += 1;
                        }
                        tag = Some(self.src[start..self.pos].to_string());
                    } else {
                        while let Some(b) = self.peek() {
                            if matches!(
                                b,
                                b' ' | b'\t' | b'\r' | b'\n' | b',' | b'[' | b']' | b'{' | b'}'
                            ) {
                                break;
                            }
                            self.pos += 1;
                        }
                        tag = Some(format!("!{}", &self.src[start..self.pos]));
                    }
                }
                Some(b'&') if anchor.is_none() => {
                    self.pos += 1;
                    let start = self.pos;
                    while let Some(b) = self.peek() {
                        if matches!(
                            b,
                            b' ' | b'\t' | b'\r' | b'\n' | b',' | b'[' | b']' | b'{' | b'}'
                        ) {
                            break;
                        }
                        self.pos += 1;
                    }
                    let name = &self.src[start..self.pos];
                    if name.is_empty() {
                        return Err(self.err("empty anchor name"));
                    }
                    anchor = Some(name.to_string());
                }
                _ => break,
            }
        }
        Ok((tag, anchor))
    }

    fn parse_node(
        &mut self,
        min_indent: usize,
        ctx: NodeCtx,
    ) -> Result<MaterializedValue, ValidatorError> {
        if ctx == NodeCtx::Block {
            self.skip_blank_and_comment_lines()?;
        } else {
            self.skip_flow_ws();
        }
        if self.at_eof()
            || (ctx == NodeCtx::Block
                && (self.starts_doc_marker(b"---") || self.starts_doc_marker(b"...")))
        {
            return Ok(MaterializedValue::Null);
        }

        let (tag, anchor) = self.parse_properties()?;

        if ctx == NodeCtx::Block {
            self.skip_spaces_and_comment();
            if self.peek().is_some_and(|b| b == b'\r' || b == b'\n')
                && (tag.is_some() || anchor.is_some())
            {
                self.skip_newline();
                self.skip_blank_and_comment_lines()?;
            }
        } else {
            self.skip_flow_ws();
        }

        // Alias `*name`
        if self.peek() == Some(b'*') {
            self.pos += 1;
            let start = self.pos;
            while let Some(b) = self.peek() {
                if matches!(
                    b,
                    b' ' | b'\t' | b'\r' | b'\n' | b',' | b'[' | b']' | b'{' | b'}' | b':'
                ) {
                    break;
                }
                self.pos += 1;
            }
            let name = &self.src[start..self.pos];
            let val = self
                .anchors
                .get(name)
                .cloned()
                .ok_or_else(|| self.err(format!("undefined alias *{name}")))?;
            return Ok(val);
        }

        let val = match self.peek() {
            Some(b'[') => self.parse_flow_seq()?,
            Some(b'{') => self.parse_flow_map()?,
            Some(b'"') => {
                let s = self.parse_double_quoted()?;
                apply_tag(ApplyTagArgs {
                    tag: tag.as_deref(),
                    val: MaterializedValue::string(s),
                    _quoted: true,
                    parser: self,
                })?
            }
            Some(b'\'') => {
                let s = self.parse_single_quoted()?;
                apply_tag(ApplyTagArgs {
                    tag: tag.as_deref(),
                    val: MaterializedValue::string(s),
                    _quoted: true,
                    parser: self,
                })?
            }
            Some(b'|' | b'>') if ctx == NodeCtx::Block => {
                let s = self.parse_block_scalar(min_indent)?;
                apply_tag(ApplyTagArgs {
                    tag: tag.as_deref(),
                    val: MaterializedValue::string(s),
                    _quoted: true,
                    parser: self,
                })?
            }
            _ => {
                if ctx == NodeCtx::Flow {
                    let raw = self.parse_plain_scalar_flow()?;
                    let base = interpret_plain_scalar(&raw)?;
                    apply_tag(ApplyTagArgs {
                        tag: tag.as_deref(),
                        val: base,
                        _quoted: false,
                        parser: self,
                    })?
                } else {
                    self.parse_block_value(min_indent, tag.as_deref())?
                }
            }
        };

        if let Some(name) = anchor {
            self.anchors.insert(name, val.clone());
        }
        Ok(val)
    }

    fn parse_block_value(
        &mut self,
        min_indent: usize,
        tag: Option<&str>,
    ) -> Result<MaterializedValue, ValidatorError> {
        self.skip_blank_and_comment_lines()?;
        if self.at_eof() || self.starts_doc_marker(b"---") || self.starts_doc_marker(b"...") {
            return apply_tag(ApplyTagArgs {
                tag,
                val: MaterializedValue::Null,
                _quoted: false,
                parser: self,
            });
        }

        let indent = self.current_col();
        if indent < min_indent {
            return apply_tag(ApplyTagArgs {
                tag,
                val: MaterializedValue::Null,
                _quoted: false,
                parser: self,
            });
        }

        // Block sequence `- ...`
        if self.is_seq_entry_start() {
            return self.parse_block_seq(indent);
        }

        // Check if current line starts a block mapping entry `key: ...`.
        if self.line_is_block_mapping() {
            return self.parse_block_map(indent);
        }

        // Plain scalar (possibly multiline).
        let raw = self.parse_plain_scalar_block(min_indent)?;
        let base = interpret_plain_scalar(&raw)?;
        apply_tag(ApplyTagArgs {
            tag,
            val: base,
            _quoted: false,
            parser: self,
        })
    }

    fn is_seq_entry_start(&self) -> bool {
        self.peek() == Some(b'-')
            && match self.bytes.get(self.pos + 1) {
                None => true,
                Some(&b) => matches!(b, b' ' | b'\t' | b'\r' | b'\n'),
            }
            && !self.starts_doc_marker(b"---")
    }

    #[expect(
        clippy::similar_names,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    fn line_is_block_mapping(&self) -> bool {
        if self.peek() == Some(b'?')
            && self
                .bytes
                .get(self.pos + 1)
                .is_none_or(|&b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
        {
            return true;
        }
        let mut p = self.pos;
        let mut in_sq = false;
        let mut in_dq = false;
        while p < self.bytes.len() {
            let b = self.bytes[p];
            if b == b'\n' || b == b'\r' {
                return false;
            }
            if in_dq {
                if b == b'\\' {
                    p += 2;
                    continue;
                }
                if b == b'"' {
                    in_dq = false;
                }
                p += 1;
                continue;
            }
            if in_sq {
                if b == b'\'' {
                    if self.bytes.get(p + 1) == Some(&b'\'') {
                        p += 2;
                        continue;
                    }
                    in_sq = false;
                }
                p += 1;
                continue;
            }
            match b {
                b'"' if p == self.pos => in_dq = true,
                b'\'' if p == self.pos => in_sq = true,
                b'#' if p > self.pos && self.bytes[p - 1] == b' ' => return false,
                b':' => {
                    let next = self.bytes.get(p + 1).copied();
                    if next.is_none_or(|c| matches!(c, b' ' | b'\t' | b'\r' | b'\n')) {
                        return true;
                    }
                    // Also allow quoted key followed immediately by `:` in YAML 1.2
                    if p > self.pos && matches!(self.bytes[p - 1], b'"' | b'\'') {
                        return true;
                    }
                }
                _ => {}
            }
            p += 1;
        }
        false
    }

    fn parse_block_seq(&mut self, seq_indent: usize) -> Result<MaterializedValue, ValidatorError> {
        let mut items = Vec::new();
        let mut first = true;
        loop {
            if !first {
                self.skip_blank_and_comment_lines()?;
            }
            if self.at_eof() || self.starts_doc_marker(b"---") || self.starts_doc_marker(b"...") {
                break;
            }
            if first {
                first = false;
                if self.current_col() != seq_indent {
                    break;
                }
            } else {
                let indent = self.line_indent()?;
                if indent != seq_indent {
                    break;
                }
                if self.current_col() < indent {
                    self.pos += indent - self.current_col();
                }
            }
            if !self.is_seq_entry_start() {
                break;
            }
            self.pos += 1; // consume '-'
            self.skip_spaces_and_comment();

            if self.at_eof() || self.peek().is_some_and(|b| b == b'\r' || b == b'\n') {
                self.skip_newline();
                self.skip_blank_and_comment_lines()?;
                if self.at_eof() || self.starts_doc_marker(b"---") || self.starts_doc_marker(b"...")
                {
                    items.push(MaterializedValue::Null);
                } else {
                    let next_indent = self.line_indent()?;
                    if next_indent <= seq_indent {
                        items.push(MaterializedValue::Null);
                    } else {
                        items.push(self.parse_node(next_indent, NodeCtx::Block)?);
                    }
                }
            } else {
                // Item starts on same line at column `self.current_col()`!
                let item_col = self.current_col();
                items.push(self.parse_node(item_col, NodeCtx::Block)?);
            }
        }
        Ok(MaterializedValue::List(MaterializedList::closed(items)))
    }

    fn parse_block_map(&mut self, map_indent: usize) -> Result<MaterializedValue, ValidatorError> {
        let mut st = MaterializedStruct::new();
        let mut first = true;
        loop {
            if !first {
                self.skip_blank_and_comment_lines()?;
            }
            if self.at_eof() || self.starts_doc_marker(b"---") || self.starts_doc_marker(b"...") {
                break;
            }
            if first {
                first = false;
                if self.current_col() != map_indent {
                    break;
                }
            } else {
                let indent = self.line_indent()?;
                if indent != map_indent {
                    break;
                }
                // Move to first non-space on this line if we started at line start.
                if self.current_col() < indent {
                    self.pos += indent - self.current_col();
                }
            }
            if !self.line_is_block_mapping() {
                break;
            }

            let key = self.parse_block_map_key()?;
            self.skip_spaces();
            if self.peek() != Some(b':') {
                return Err(self.err("expected ':' after mapping key"));
            }
            self.pos += 1; // consume ':'
            self.skip_spaces_and_comment();

            let val = if self.at_eof() || self.peek().is_some_and(|b| b == b'\r' || b == b'\n') {
                self.skip_newline();
                self.skip_blank_and_comment_lines()?;
                if self.at_eof() || self.starts_doc_marker(b"---") || self.starts_doc_marker(b"...")
                {
                    MaterializedValue::Null
                } else {
                    let next_indent = self.line_indent()?;
                    match next_indent.cmp(&map_indent) {
                        std::cmp::Ordering::Less => MaterializedValue::Null,
                        std::cmp::Ordering::Equal => {
                            // YAML allows a block sequence `-` directly under a mapping key at the SAME indent!
                            let saved = self.pos;
                            self.pos += next_indent - self.current_col();
                            if self.is_seq_entry_start() {
                                self.parse_block_seq(next_indent)?
                            } else {
                                self.pos = saved;
                                MaterializedValue::Null
                            }
                        }
                        std::cmp::Ordering::Greater => {
                            self.parse_node(next_indent, NodeCtx::Block)?
                        }
                    }
                }
            } else {
                self.parse_node(map_indent + 1, NodeCtx::Block)?
            };

            if key == "<<" {
                apply_merge_key(&mut st, val)?;
            } else {
                insert_map_field(&mut st, key, val)?;
            }
        }
        Ok(MaterializedValue::Struct(st))
    }

    fn parse_block_map_key(&mut self) -> Result<String, ValidatorError> {
        if self.peek() == Some(b'?')
            && self
                .bytes
                .get(self.pos + 1)
                .is_none_or(|&b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
        {
            self.pos += 1;
            let key_val = self.parse_node(self.current_col(), NodeCtx::Block)?;
            self.skip_blank_and_comment_lines()?;
            return value_to_map_key(&key_val);
        }
        match self.peek() {
            Some(b'"') => self.parse_double_quoted(),
            Some(b'\'') => self.parse_single_quoted(),
            _ => {
                let start = self.pos;
                let mut end = start;
                while self.pos < self.bytes.len() {
                    let b = self.bytes[self.pos];
                    if b == b'\n' || b == b'\r' {
                        break;
                    }
                    if b == b':'
                        && self
                            .bytes
                            .get(self.pos + 1)
                            .is_none_or(|&c| matches!(c, b' ' | b'\t' | b'\r' | b'\n'))
                    {
                        end = self.pos;
                        break;
                    }
                    self.pos += 1;
                }
                Ok(self.src[start..end].trim_end_matches(' ').to_string())
            }
        }
    }

    fn skip_flow_ws(&mut self) {
        loop {
            while let Some(b) = self.peek() {
                if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if self.peek() == Some(b'#') {
                while let Some(b) = self.peek() {
                    if b == b'\n' || b == b'\r' {
                        break;
                    }
                    self.pos += 1;
                }
            } else {
                break;
            }
        }
    }

    fn parse_flow_seq(&mut self) -> Result<MaterializedValue, ValidatorError> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        loop {
            self.skip_flow_ws();
            if self.peek() == Some(b']') {
                self.pos += 1;
                return Ok(MaterializedValue::List(MaterializedList::closed(items)));
            }
            if self.at_eof() {
                return Err(self.err("unterminated flow sequence '['"));
            }
            items.push(self.parse_node(0, NodeCtx::Flow)?);
            self.skip_flow_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(MaterializedValue::List(MaterializedList::closed(items)));
                }
                _ => return Err(self.err("expected ',' or ']' in flow sequence")),
            }
        }
    }

    fn parse_flow_map(&mut self) -> Result<MaterializedValue, ValidatorError> {
        self.pos += 1; // '{'
        let mut st = MaterializedStruct::new();
        loop {
            self.skip_flow_ws();
            if self.peek() == Some(b'}') {
                self.pos += 1;
                return Ok(MaterializedValue::Struct(st));
            }
            if self.at_eof() {
                return Err(self.err("unterminated flow mapping '{'"));
            }
            let key_val = self.parse_flow_map_key()?;
            self.skip_flow_ws();
            let val = if self.peek() == Some(b':') {
                self.pos += 1;
                self.skip_flow_ws();
                if matches!(self.peek(), Some(b',' | b'}')) {
                    MaterializedValue::Null
                } else {
                    self.parse_node(0, NodeCtx::Flow)?
                }
            } else {
                MaterializedValue::Null
            };
            if key_val == "<<" {
                apply_merge_key(&mut st, val)?;
            } else {
                insert_map_field(&mut st, key_val, val)?;
            }
            self.skip_flow_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(MaterializedValue::Struct(st));
                }
                _ => return Err(self.err("expected ',' or '}' in flow mapping")),
            }
        }
    }

    fn parse_flow_map_key(&mut self) -> Result<String, ValidatorError> {
        match self.peek() {
            Some(b'"') => self.parse_double_quoted(),
            Some(b'\'') => self.parse_single_quoted(),
            _ => {
                let start = self.pos;
                while let Some(b) = self.peek() {
                    if matches!(b, b':' | b',' | b'}' | b'\r' | b'\n') {
                        break;
                    }
                    self.pos += 1;
                }
                Ok(self.src[start..self.pos].trim().to_string())
            }
        }
    }

    #[expect(
        clippy::unnecessary_wraps,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    fn parse_plain_scalar_flow(&mut self) -> Result<String, ValidatorError> {
        let start = self.pos;
        while let Some(b) = self.peek() {
            if matches!(b, b',' | b']' | b'}' | b'\r' | b'\n') {
                break;
            }
            if b == b':'
                && self
                    .bytes
                    .get(self.pos + 1)
                    .is_some_and(|&c| matches!(c, b' ' | b'\t' | b',' | b']' | b'}'))
            {
                break;
            }
            if b == b'#' && self.pos > start && self.bytes[self.pos - 1] == b' ' {
                break;
            }
            self.pos += 1;
        }
        Ok(self.src[start..self.pos].trim().to_string())
    }

    #[expect(
        clippy::unnecessary_wraps,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    fn parse_plain_scalar_block(&mut self, min_indent: usize) -> Result<String, ValidatorError> {
        let mut lines: Vec<String> = Vec::new();
        loop {
            let line_start = self.pos;
            let mut end = self.pos;
            while end < self.bytes.len() {
                let b = self.bytes[end];
                if b == b'\n' || b == b'\r' {
                    break;
                }
                if b == b'#' && end > line_start && self.bytes[end - 1] == b' ' {
                    break;
                }
                end += 1;
            }
            let part = self.src[line_start..end].trim_end_matches([' ', '\t']);
            lines.push(part.to_string());
            self.pos = end;
            if self.peek() == Some(b'#') {
                while let Some(b) = self.peek() {
                    if b == b'\n' || b == b'\r' {
                        break;
                    }
                    self.pos += 1;
                }
            }
            if !self.skip_newline() {
                break;
            }
            // Check continuation lines.
            let mut empty_lines = 0usize;
            let saved = self.pos;
            loop {
                let lstart = self.pos;
                self.skip_spaces();
                if self.peek().is_some_and(|b| b == b'\r' || b == b'\n') {
                    empty_lines += 1;
                    self.skip_newline();
                    continue;
                }
                if self.at_eof()
                    || self.peek() == Some(b'#')
                    || self.starts_doc_marker(b"---")
                    || self.starts_doc_marker(b"...")
                {
                    self.pos = saved;
                    return Ok(join_folded_plain_lines(&lines));
                }
                let next_indent = self.pos - lstart;
                if next_indent < min_indent
                    || self.is_seq_entry_start()
                    || self.line_is_block_mapping()
                {
                    self.pos = saved;
                    return Ok(join_folded_plain_lines(&lines));
                }
                for _ in 0..empty_lines {
                    lines.push(String::new());
                }
                break;
            }
        }
        Ok(join_folded_plain_lines(&lines))
    }

    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn parse_double_quoted(&mut self) -> Result<String, ValidatorError> {
        self.pos += 1; // '"'
        let mut out = String::new();
        while let Some(b) = self.peek() {
            match b {
                b'"' => {
                    self.pos += 1;
                    return Ok(out);
                }
                b'\\' => {
                    self.pos += 1;
                    let esc = self.peek().ok_or_else(|| self.err("unterminated escape"))?;
                    self.pos += 1;
                    match esc {
                        b'0' => out.push('\0'),
                        b'a' => out.push('\x07'),
                        b'b' => out.push('\x08'),
                        b't' | b'\t' => out.push('\t'),
                        b'n' => out.push('\n'),
                        b'v' => out.push('\x0b'),
                        b'f' => out.push('\x0c'),
                        b'r' => out.push('\r'),
                        b'e' => out.push('\x1b'),
                        b' ' => out.push(' '),
                        b'"' => out.push('"'),
                        b'/' => out.push('/'),
                        b'\\' => out.push('\\'),
                        b'N' => out.push('\u{0085}'),
                        b'_' => out.push('\u{00A0}'),
                        b'L' => out.push('\u{2028}'),
                        b'P' => out.push('\u{2029}'),
                        b'x' => {
                            let c = self.parse_hex_digits(2)?;
                            out.push(char::from_u32(c).unwrap_or('\u{FFFD}'));
                        }
                        b'u' => {
                            let c = self.parse_hex_digits(4)?;
                            out.push(char::from_u32(c).unwrap_or('\u{FFFD}'));
                        }
                        b'U' => {
                            let c = self.parse_hex_digits(8)?;
                            out.push(
                                char::from_u32(c).ok_or_else(|| self.err("invalid \\U scalar"))?,
                            );
                        }
                        b'\r' | b'\n' => {
                            if esc == b'\r' && self.peek() == Some(b'\n') {
                                self.pos += 1;
                            }
                            while matches!(self.peek(), Some(b' ' | b'\t')) {
                                self.pos += 1;
                            }
                        }
                        other => {
                            return Err(self.err(format!("unknown escape \\{}", other as char)));
                        }
                    }
                }
                b'\r' | b'\n' => {
                    // Fold newline in quoted string.
                    while out.ends_with([' ', '\t']) {
                        out.pop();
                    }
                    let mut blank_lines = 0usize;
                    while self.skip_newline() {
                        while matches!(self.peek(), Some(b' ' | b'\t')) {
                            self.pos += 1;
                        }
                        if matches!(self.peek(), Some(b'\r' | b'\n')) {
                            blank_lines += 1;
                        } else {
                            break;
                        }
                    }
                    if blank_lines == 0 {
                        out.push(' ');
                    } else {
                        for _ in 0..blank_lines {
                            out.push('\n');
                        }
                    }
                }
                _ => {
                    let ch = self.src[self.pos..].chars().next().expect("valid utf8");
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
        Err(self.err("unterminated double-quoted string"))
    }

    fn parse_hex_digits(&mut self, count: usize) -> Result<u32, ValidatorError> {
        let slice = self
            .src
            .get(self.pos..self.pos + count)
            .ok_or_else(|| self.err("truncated hex escape"))?;
        let val =
            u32::from_str_radix(slice, 16).map_err(|_| self.err("invalid hex digit in escape"))?;
        self.pos += count;
        Ok(val)
    }

    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn parse_single_quoted(&mut self) -> Result<String, ValidatorError> {
        self.pos += 1; // '\''
        let mut out = String::new();
        while let Some(b) = self.peek() {
            match b {
                b'\'' => {
                    self.pos += 1;
                    if self.peek() == Some(b'\'') {
                        out.push('\'');
                        self.pos += 1;
                    } else {
                        return Ok(out);
                    }
                }
                b'\r' | b'\n' => {
                    while out.ends_with(' ') {
                        out.pop();
                    }
                    let mut blank_lines = 0usize;
                    while self.skip_newline() {
                        while matches!(self.peek(), Some(b' ' | b'\t')) {
                            self.pos += 1;
                        }
                        if matches!(self.peek(), Some(b'\r' | b'\n')) {
                            blank_lines += 1;
                        } else {
                            break;
                        }
                    }
                    if blank_lines == 0 {
                        out.push(' ');
                    } else {
                        for _ in 0..blank_lines {
                            out.push('\n');
                        }
                    }
                }
                _ => {
                    let ch = self.src[self.pos..].chars().next().expect("valid utf8");
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
        Err(self.err("unterminated single-quoted string"))
    }

    fn parse_block_scalar(&mut self, min_indent: usize) -> Result<String, ValidatorError> {
        let folded = self.peek() == Some(b'>');
        self.pos += 1;
        let mut chomp = Chomp::Clip;
        let mut explicit_indent: Option<usize> = None;

        for _ in 0..2 {
            match self.peek() {
                Some(b'-') => {
                    chomp = Chomp::Strip;
                    self.pos += 1;
                }
                Some(b'+') => {
                    chomp = Chomp::Keep;
                    self.pos += 1;
                }
                Some(d @ b'1'..=b'9') => {
                    explicit_indent = Some((d - b'0') as usize);
                    self.pos += 1;
                }
                _ => break,
            }
        }
        self.skip_spaces_and_comment();
        if !self.at_eof() && !self.skip_newline() {
            return Err(self.err("unexpected content on block scalar header line"));
        }

        let parent_indent = min_indent.saturating_sub(1);
        let mut raw_lines: Vec<(usize, String)> = Vec::new();
        let mut determined_indent = explicit_indent.map(|n| parent_indent + n);

        while !self.at_eof() {
            if self.starts_doc_marker(b"---") || self.starts_doc_marker(b"...") {
                break;
            }
            let line_start = self.pos;
            let mut spaces = 0usize;
            while self.pos < self.bytes.len() && self.bytes[self.pos] == b' ' {
                spaces += 1;
                self.pos += 1;
            }
            if self.at_eof() || self.peek().is_some_and(|b| b == b'\r' || b == b'\n') {
                self.skip_newline();
                raw_lines.push((spaces, String::new()));
                continue;
            }
            if determined_indent.is_none() {
                if spaces < min_indent && spaces == 0 && min_indent > 0 {
                    self.pos = line_start;
                    break;
                }
                determined_indent = Some(spaces.max(min_indent));
            }
            let block_indent = determined_indent.unwrap_or(min_indent);
            if spaces < block_indent {
                self.pos = line_start;
                break;
            }
            let content_start = line_start + block_indent;
            let mut end = self.pos;
            while end < self.bytes.len() && !matches!(self.bytes[end], b'\r' | b'\n') {
                end += 1;
            }
            let line = self.src[content_start..end].to_string();
            raw_lines.push((spaces, line));
            self.pos = end;
            self.skip_newline();
        }

        let mut trailing_empty = 0usize;
        while raw_lines.last().is_some_and(|(_, l)| l.is_empty()) {
            raw_lines.pop();
            trailing_empty += 1;
        }

        let mut out = if folded {
            fold_block_lines(&raw_lines)
        } else {
            raw_lines
                .into_iter()
                .map(|(_, l)| l)
                .collect::<Vec<_>>()
                .join("\n")
        };

        if !out.is_empty() || chomp == Chomp::Keep {
            match chomp {
                Chomp::Strip => {}
                Chomp::Clip => {
                    if !out.is_empty() {
                        out.push('\n');
                    }
                }
                Chomp::Keep => {
                    if !out.is_empty() {
                        out.push('\n');
                    }
                    for _ in 0..trailing_empty {
                        out.push('\n');
                    }
                }
            }
        }
        Ok(out)
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum NodeCtx {
    Block,
    Flow,
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum Chomp {
    Strip,
    Clip,
    Keep,
}

fn join_folded_plain_lines(lines: &[String]) -> String {
    let mut out = String::new();
    let mut blank_run = 0usize;
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            blank_run += 1;
            continue;
        }
        if idx > 0 {
            if blank_run > 0 {
                for _ in 0..blank_run {
                    out.push('\n');
                }
            } else if !out.is_empty() {
                out.push(' ');
            }
        }
        blank_run = 0;
        out.push_str(trimmed);
    }
    out
}

fn fold_block_lines(lines: &[(usize, String)]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < lines.len() {
        let (_, ref text) = lines[i];
        if i > 0 {
            if text.is_empty()
                || lines[i - 1].1.is_empty()
                || text.starts_with([' ', '\t'])
                || lines[i - 1].1.starts_with([' ', '\t'])
            {
                out.push('\n');
            } else {
                out.push(' ');
            }
        }
        out.push_str(text);
        i += 1;
    }
    out
}

fn value_to_map_key(v: &MaterializedValue) -> Result<String, ValidatorError> {
    match v {
        MaterializedValue::String(Some(s)) => Ok(s.clone()),
        MaterializedValue::Int(Some(i)) => Ok(i.to_string()),
        MaterializedValue::Float(Some(f)) => Ok(f.to_string()),
        MaterializedValue::Bool(Some(b)) => Ok(b.to_string()),
        MaterializedValue::Null => Ok("null".to_string()),
        _ => Err(ValidatorError::new(
            BottomKind::EvalError,
            "yaml: non-scalar mapping key",
        )),
    }
}

fn insert_map_field(
    st: &mut MaterializedStruct,
    key: String,
    val: MaterializedValue,
) -> Result<(), ValidatorError> {
    if let Some((_, existing)) = st.fields.get(&key) {
        let unified = unify_values(existing, &val)?;
        let info = rscue_core::value::FieldInfo::regular(key.clone());
        st.fields.insert(key, (info, unified));
    } else {
        let info = rscue_core::value::FieldInfo::regular(key.clone());
        st.fields.insert(key, (info, val));
    }
    Ok(())
}

fn apply_merge_key(
    st: &mut MaterializedStruct,
    val: MaterializedValue,
) -> Result<(), ValidatorError> {
    match val {
        MaterializedValue::Struct(m) => {
            for (k, (info, v)) in m.fields {
                st.fields.entry(k).or_insert((info, v));
            }
            Ok(())
        }
        MaterializedValue::List(l) => {
            for item in l.elements {
                apply_merge_key(st, item)?;
            }
            Ok(())
        }
        _ => Err(ValidatorError::new(
            BottomKind::EvalError,
            "yaml: merge key '<<' value must be a mapping or sequence of mappings",
        )),
    }
}

struct ApplyTagArgs<'a0, 'a1, 'a2> {
    tag: Option<&'a0 str>,
    val: MaterializedValue,
    _quoted: bool,
    parser: &'a1 YamlParser<'a2>,
}

fn apply_tag(
    ApplyTagArgs {
        tag,
        val,
        _quoted,
        parser,
    }: ApplyTagArgs<'_, '_, '_>,
) -> Result<MaterializedValue, ValidatorError> {
    let Some(tag) = tag else {
        return Ok(val);
    };
    match tag {
        "!!str" | "tag:yaml.org,2002:str" => match val {
            MaterializedValue::String(_) => Ok(val),
            MaterializedValue::Null => Ok(MaterializedValue::string("")),
            MaterializedValue::Bool(Some(b)) => Ok(MaterializedValue::string(b.to_string())),
            MaterializedValue::Int(Some(i)) => Ok(MaterializedValue::string(i.to_string())),
            MaterializedValue::Float(Some(f)) => Ok(MaterializedValue::string(f.to_string())),
            other => Ok(other),
        },
        "!!null" | "tag:yaml.org,2002:null" => Ok(MaterializedValue::Null),
        "!!bool" | "tag:yaml.org,2002:bool" => match val {
            MaterializedValue::Bool(_) => Ok(val),
            MaterializedValue::String(Some(ref s)) => match s.as_str() {
                "true" | "True" | "TRUE" => Ok(MaterializedValue::Bool(Some(true))),
                "false" | "False" | "FALSE" => Ok(MaterializedValue::Bool(Some(false))),
                _ => Err(parser.err(format!("invalid !!bool value {s:?}"))),
            },
            _ => Err(parser.err("invalid !!bool value")),
        },
        "!!int" | "tag:yaml.org,2002:int" => match val {
            MaterializedValue::Int(_) => Ok(val),
            MaterializedValue::String(Some(ref s)) => parse_yaml_int(s)
                .map(|i| MaterializedValue::Int(Some(i)))
                .ok_or_else(|| parser.err(format!("invalid !!int value {s:?}"))),
            _ => Err(parser.err("invalid !!int value")),
        },
        "!!float" | "tag:yaml.org,2002:float" => match val {
            MaterializedValue::Float(_) => Ok(val),
            MaterializedValue::Int(Some(i)) => Ok(MaterializedValue::Float(Some(
                rscue_core::num::CueFloat::from_cue_int(&i),
            ))),
            MaterializedValue::String(Some(ref s)) => parse_yaml_float(s)
                .map(|f| MaterializedValue::Float(Some(f)))
                .ok_or_else(|| parser.err(format!("invalid !!float value {s:?}"))),
            _ => Err(parser.err("invalid !!float value")),
        },
        "!!binary" | "tag:yaml.org,2002:binary" => {
            let MaterializedValue::String(Some(s)) = val else {
                return Err(parser.err("!!binary expects base64 string"));
            };
            let cleaned: String = s.chars().filter(|c| !c.is_whitespace()).collect();
            let decoded = BASE64_STD
                .decode(cleaned.as_bytes())
                .map_err(|e| parser.err(format!("invalid !!binary base64: {e}")))?;
            Ok(MaterializedValue::bytes(decoded))
        }
        _ => Ok(val),
    }
}

fn interpret_plain_scalar(raw: &str) -> Result<MaterializedValue, ValidatorError> {
    match raw {
        "" | "null" | "Null" | "NULL" | "~" => Ok(MaterializedValue::Null),
        "true" | "True" | "TRUE" => Ok(MaterializedValue::Bool(Some(true))),
        "false" | "False" | "FALSE" => Ok(MaterializedValue::Bool(Some(false))),
        ".inf" | ".Inf" | ".INF" | "+.inf" | "+.Inf" | "+.INF" | "-.inf" | "-.Inf" | "-.INF"
        | ".nan" | ".NaN" | ".NAN" => Err(ValidatorError::new(
            BottomKind::EvalError,
            format!("yaml: unsupported non-finite float literal {raw:?}"),
        )),
        _ => {
            if let Some(i) = parse_yaml_int(raw) {
                return Ok(MaterializedValue::Int(Some(i)));
            }
            if let Some(f) = parse_yaml_float(raw) {
                return Ok(MaterializedValue::Float(Some(f)));
            }
            Ok(MaterializedValue::string(raw.to_string()))
        }
    }
}

fn parse_yaml_int(raw: &str) -> Option<CueInt> {
    let (neg, rest) = if let Some(r) = raw.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = raw.strip_prefix('+') {
        (false, r)
    } else {
        (false, raw)
    };
    if rest.is_empty() {
        return None;
    }
    if let Some(hex) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
        if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit() || b == b'_') {
            return None;
        }
        let clean: String = hex.chars().filter(|&c| c != '_').collect();
        if clean.is_empty() {
            return None;
        }
        let big = BigInt::parse_bytes(clean.as_bytes(), 16)?;
        return Some(CueInt::from_bigint(if neg { -big } else { big }));
    }
    if let Some(oct) = rest.strip_prefix("0o").or_else(|| rest.strip_prefix("0O")) {
        if oct.is_empty() || !oct.bytes().all(|b| matches!(b, b'0'..=b'7' | b'_')) {
            return None;
        }
        let clean: String = oct.chars().filter(|&c| c != '_').collect();
        if clean.is_empty() {
            return None;
        }
        let big = BigInt::parse_bytes(clean.as_bytes(), 8)?;
        return Some(CueInt::from_bigint(if neg { -big } else { big }));
    }
    // Go yaml.v3 / CUE also decodes leading-zero `010` as octal 8.
    if rest.len() > 1 && rest.starts_with('0') && rest.bytes().all(|b| matches!(b, b'0'..=b'7')) {
        let big = BigInt::parse_bytes(rest.as_bytes(), 8)?;
        return Some(CueInt::from_bigint(if neg { -big } else { big }));
    }
    if rest == "0" {
        return Some(CueInt::Small(0));
    }
    if rest.bytes().all(|b| b.is_ascii_digit()) {
        return parse_cue_int(raw).ok();
    }
    None
}

fn parse_yaml_float(raw: &str) -> Option<rscue_core::num::CueFloat> {
    let rest = raw.strip_prefix(['+', '-']).unwrap_or(raw);
    if !rest.contains(['.', 'e', 'E']) {
        return None;
    }
    // Reject underscore in YAML floats unless strictly valid numeric syntax.
    if rest.contains('_') {
        return None;
    }
    // Validate digits around '.' and 'e'/'E'.
    let (mant, exp) = match rest.find(['e', 'E']) {
        Some(idx) => (&rest[..idx], Some(&rest[idx + 1..])),
        None => (rest, None),
    };
    if let Some((ip, fp)) = mant.split_once('.') {
        if (ip.is_empty() && fp.is_empty())
            || !ip.bytes().all(|b| b.is_ascii_digit())
            || !fp.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
    } else if mant.is_empty() || !mant.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if let Some(e) = exp {
        let e = e.strip_prefix(['+', '-']).unwrap_or(e);
        if e.is_empty() || !e.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
    }
    parse_cue_float(raw).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yaml_marshal_scalar_quoting_policy() {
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
            marshal_yaml(&value).unwrap(),
            format!(
                "{medium_key}: 2025-05-01\n\"{long_key}\": \"on\"\nkey:part: \"a\\0\\x85\u{2028}\u{2029}z\"\n"
            )
        );
    }
}
