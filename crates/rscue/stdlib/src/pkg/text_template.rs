//! CUE `"text/template"` standard library package.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::fmt::Write as _;

use rscue_core::num::CueInt;
use rscue_core::value::{BottomKind, MaterializedValue, ValidatorError, ValueKind, ValueView};

use crate::helpers::{
    check_not_bottom, cue_values_cmp, cue_values_equal, materialize_view, require_str,
    unwrap_default,
};
use crate::traits::{DefaultStdlibPackage, StdlibPackage};

/// A parsed variable assignment: names, whether it declares, and its pipeline.
type Assignment = (Vec<String>, bool, Pipeline);

/// Builds the `"text/template"` standard library package.
pub fn build_package() -> impl StdlibPackage {
    DefaultStdlibPackage::new("text/template")
        .with_fn("Execute", 2..=2, execute)
        .with_fn("HTMLEscape", 1..=1, html_escape_fn)
        .with_fn("JSEscape", 1..=1, js_escape_fn)
}

fn html_escape_fn(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "text/template.HTMLEscape")?;
    Ok(MaterializedValue::string(go_template_html_escape(s)))
}

fn js_escape_fn(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "text/template.JSEscape")?;
    Ok(MaterializedValue::string(go_template_js_escape(s)))
}

fn execute(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let templ = require_str(args[0], "text/template.Execute template")?;
    check_not_bottom(args[1])?;
    let data = materialize_view(args[1])?;
    render_template(templ, &data).map(MaterializedValue::string)
}

fn go_template_html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '\'' => out.push_str("&#39;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&#34;"),
            '\0' => out.push('\u{FFFD}'),
            _ => out.push(ch),
        }
    }
    out
}

fn go_template_js_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '"' => out.push_str("\\\""),
            '<' => out.push_str("\\u003C"),
            '>' => out.push_str("\\u003E"),
            '&' => out.push_str("\\u0026"),
            '=' => out.push_str("\\u003D"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

// ============================================================================
// Go `text/template` parser and evaluator
// ============================================================================

#[derive(Clone, Debug)]
enum Node {
    Text(String),
    Action(Pipeline),
    Assign {
        names: Vec<String>,
        declare: bool,
        pipe: Pipeline,
    },
    If {
        cond: Pipeline,
        then_body: Vec<Self>,
        else_body: Vec<Self>,
    },
    With {
        pipe: Pipeline,
        then_body: Vec<Self>,
        else_body: Vec<Self>,
    },
    Range {
        vars: Vec<String>,
        pipe: Pipeline,
        body: Vec<Self>,
        else_body: Vec<Self>,
    },
    Template {
        name: String,
        arg: Option<Pipeline>,
    },
    Break,
    Continue,
}

#[derive(Clone, Debug)]
struct Pipeline {
    cmds: Vec<Vec<Expr>>,
}

#[derive(Clone, Debug)]
enum Expr {
    Dot,
    FieldChain(Vec<String>),
    Var(String, Vec<String>),
    Ident(String),
    Str(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    Null,
    Paren(Pipeline),
}

type ParsedTemplate = (Vec<Node>, HashMap<String, Vec<Node>>);

fn parse_template(src: &str) -> Result<ParsedTemplate, ValidatorError> {
    let tokens = lex_template(src)?;
    let mut parser = TplParser {
        tokens: &tokens,
        pos: 0,
        defines: HashMap::new(),
    };
    let root = parser.parse_list(&[])?;
    Ok((root, parser.defines))
}

#[derive(Clone, Debug)]
enum TplToken {
    Text(String),
    Action(String),
}

fn lex_template(src: &str) -> Result<Vec<TplToken>, ValidatorError> {
    let mut tokens = Vec::new();
    let mut rest = src;
    let mut trim_next_leading = false;

    while let Some(open) = rest.find("{{") {
        let mut text = &rest[..open];
        if trim_next_leading {
            text = text.trim_start();
            trim_next_leading = false;
        }
        let after_open = &rest[open + 2..];
        let (trim_prev, body_start) = if let Some(r) = after_open.strip_prefix('-')
            && r.starts_with(char::is_whitespace)
        {
            (true, r)
        } else {
            (false, after_open)
        };
        if trim_prev {
            text = text.trim_end();
        }
        if !text.is_empty() {
            tokens.push(TplToken::Text(text.to_string()));
        }

        // Handle comments `{{/* ... */}}`
        if body_start.trim_start().starts_with("/*") {
            let end_comment = body_start.find("*/").ok_or_else(|| {
                ValidatorError::new(BottomKind::EvalError, "text/template: unclosed comment")
            })?;
            let after_comment = &body_start[end_comment + 2..];
            let close_off = after_comment.find("}}").ok_or_else(|| {
                ValidatorError::new(BottomKind::EvalError, "text/template: unclosed action")
            })?;
            let between = &after_comment[..close_off];
            if between.trim_end().ends_with('-') {
                trim_next_leading = true;
            }
            rest = &after_comment[close_off + 2..];
            continue;
        }

        let close = find_action_close(body_start).ok_or_else(|| {
            ValidatorError::new(BottomKind::EvalError, "text/template: unclosed '{{'")
        })?;
        let mut inner = &body_start[..close];
        if inner.ends_with('-') && inner[..inner.len() - 1].ends_with(char::is_whitespace) {
            inner = inner[..inner.len() - 1].trim_end();
            trim_next_leading = true;
        }
        tokens.push(TplToken::Action(inner.trim().to_string()));
        rest = &body_start[close + 2..];
    }

    let final_text = if trim_next_leading {
        rest.trim_start()
    } else {
        rest
    };
    if !final_text.is_empty() {
        tokens.push(TplToken::Text(final_text.to_string()));
    }
    Ok(tokens)
}

fn find_action_close(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut in_dq = false;
    let mut in_bt = false;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if in_dq => i += 2,
            b'"' if !in_bt => {
                in_dq = !in_dq;
                i += 1;
            }
            b'`' if !in_dq => {
                in_bt = !in_bt;
                i += 1;
            }
            b'}' if !in_dq && !in_bt && bytes.get(i + 1) == Some(&b'}') => return Some(i),
            _ => i += 1,
        }
    }
    None
}

struct TplParser<'a> {
    tokens: &'a [TplToken],
    pos: usize,
    defines: HashMap<String, Vec<Node>>,
}

impl TplParser<'_> {
    fn parse_list(&mut self, stop_keywords: &[&str]) -> Result<Vec<Node>, ValidatorError> {
        let mut nodes = Vec::new();
        while self.pos < self.tokens.len() {
            match &self.tokens[self.pos] {
                TplToken::Text(t) => {
                    nodes.push(Node::Text(t.clone()));
                    self.pos += 1;
                }
                TplToken::Action(act) => {
                    let kw = act.split_whitespace().next().unwrap_or("");
                    if stop_keywords.contains(&kw) {
                        return Ok(nodes);
                    }
                    self.pos += 1;
                    match kw {
                        "if" => {
                            let cond_str = act["if".len()..].trim();
                            let cond = parse_pipeline(cond_str)?;
                            let then_body = self.parse_list(&["else", "end"])?;
                            let else_body = self.parse_else_branch()?;
                            nodes.push(Node::If {
                                cond,
                                then_body,
                                else_body,
                            });
                        }
                        "with" => {
                            let expr_str = act["with".len()..].trim();
                            let pipe = parse_pipeline(expr_str)?;
                            let then_body = self.parse_list(&["else", "end"])?;
                            let else_body = self.parse_else_branch()?;
                            nodes.push(Node::With {
                                pipe,
                                then_body,
                                else_body,
                            });
                        }
                        "range" => {
                            let expr_str = act["range".len()..].trim();
                            let (vars, pipe) = parse_range_header(expr_str)?;
                            let body = self.parse_list(&["else", "end"])?;
                            let else_body = self.parse_else_branch()?;
                            nodes.push(Node::Range {
                                vars,
                                pipe,
                                body,
                                else_body,
                            });
                        }
                        "define" => {
                            let arg = act["define".len()..].trim();
                            let name = unquote_tpl_name(arg)?;
                            let body = self.parse_list(&["end"])?;
                            self.expect_end()?;
                            self.defines.insert(name, body);
                        }
                        "template" => {
                            let rest = act["template".len()..].trim();
                            let (name, arg) = parse_template_call(rest)?;
                            nodes.push(Node::Template { name, arg });
                        }
                        "break" => nodes.push(Node::Break),
                        "continue" => nodes.push(Node::Continue),
                        _ => {
                            if let Some((names, declare, pipe)) = try_parse_assign(act)? {
                                nodes.push(Node::Assign {
                                    names,
                                    declare,
                                    pipe,
                                });
                            } else {
                                nodes.push(Node::Action(parse_pipeline(act)?));
                            }
                        }
                    }
                }
            }
        }
        if !stop_keywords.is_empty() {
            return Err(ValidatorError::new(
                BottomKind::EvalError,
                format!("text/template: expected one of {stop_keywords:?}"),
            ));
        }
        Ok(nodes)
    }

    fn parse_else_branch(&mut self) -> Result<Vec<Node>, ValidatorError> {
        let Some(TplToken::Action(act)) = self.tokens.get(self.pos) else {
            return Err(ValidatorError::new(
                BottomKind::EvalError,
                "text/template: unexpected EOF before {{end}}",
            ));
        };
        let kw = act.split_whitespace().next().unwrap_or("");
        if kw == "end" {
            self.pos += 1;
            return Ok(Vec::new());
        }
        if kw == "else" {
            let rest = act["else".len()..].trim();
            self.pos += 1;
            if let Some(if_rest) = rest.strip_prefix("if")
                && (if_rest.is_empty() || if_rest.starts_with(char::is_whitespace))
            {
                let cond = parse_pipeline(if_rest.trim())?;
                let then_body = self.parse_list(&["else", "end"])?;
                let else_body = self.parse_else_branch()?;
                return Ok(vec![Node::If {
                    cond,
                    then_body,
                    else_body,
                }]);
            }
            if let Some(with_rest) = rest.strip_prefix("with")
                && (with_rest.is_empty() || with_rest.starts_with(char::is_whitespace))
            {
                let pipe = parse_pipeline(with_rest.trim())?;
                let then_body = self.parse_list(&["else", "end"])?;
                let else_body = self.parse_else_branch()?;
                return Ok(vec![Node::With {
                    pipe,
                    then_body,
                    else_body,
                }]);
            }
            let body = self.parse_list(&["end"])?;
            self.expect_end()?;
            return Ok(body);
        }
        Err(ValidatorError::new(
            BottomKind::EvalError,
            format!("text/template: unexpected action {{{{{act}}}}}"),
        ))
    }

    fn expect_end(&mut self) -> Result<(), ValidatorError> {
        match self.tokens.get(self.pos) {
            Some(TplToken::Action(act)) if act.trim() == "end" => {
                self.pos += 1;
                Ok(())
            }
            _ => Err(ValidatorError::new(
                BottomKind::EvalError,
                "text/template: missing {{end}}",
            )),
        }
    }
}

fn unquote_tpl_name(s: &str) -> Result<String, ValidatorError> {
    if (s.starts_with('"') && s.ends_with('"') && s.len() >= 2)
        || (s.starts_with('`') && s.ends_with('`') && s.len() >= 2)
    {
        Ok(s[1..s.len() - 1].to_string())
    } else {
        Err(ValidatorError::new(
            BottomKind::EvalError,
            format!("text/template: invalid template name {s:?}"),
        ))
    }
}

fn parse_template_call(s: &str) -> Result<(String, Option<Pipeline>), ValidatorError> {
    let s = s.trim();
    if let Some(rest) = s.strip_prefix('"')
        && let Some(end) = rest.find('"')
    {
        let name = rest[..end].to_string();
        let after = rest[end + 1..].trim();
        let arg = if after.is_empty() {
            None
        } else {
            Some(parse_pipeline(after)?)
        };
        return Ok((name, arg));
    }
    Err(ValidatorError::new(
        BottomKind::EvalError,
        format!("text/template: invalid template invocation {s:?}"),
    ))
}

fn try_parse_assign(act: &str) -> Result<Option<Assignment>, ValidatorError> {
    if !act.starts_with('$') {
        return Ok(None);
    }
    if let Some((lhs, rhs)) = split_assign_outside_quotes(act, ":=") {
        let vars = lhs
            .split(',')
            .map(|v| v.trim().to_string())
            .collect::<Vec<_>>();
        return Ok(Some((vars, true, parse_pipeline(rhs.trim())?)));
    }
    if let Some((lhs, rhs)) = split_assign_outside_quotes(act, "=") {
        let vars = lhs
            .split(',')
            .map(|v| v.trim().to_string())
            .collect::<Vec<_>>();
        return Ok(Some((vars, false, parse_pipeline(rhs.trim())?)));
    }
    Ok(None)
}

fn parse_range_header(s: &str) -> Result<(Vec<String>, Pipeline), ValidatorError> {
    if let Some((lhs, rhs)) = split_assign_outside_quotes(s, ":=") {
        let vars = lhs
            .split(',')
            .map(|v| v.trim().to_string())
            .collect::<Vec<_>>();
        return Ok((vars, parse_pipeline(rhs.trim())?));
    }
    Ok((Vec::new(), parse_pipeline(s)?))
}

fn split_assign_outside_quotes<'a>(s: &'a str, op: &str) -> Option<(&'a str, &'a str)> {
    let bytes = s.as_bytes();
    let mut in_dq = false;
    let mut in_bt = false;
    let mut depth = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if in_dq => {
                i += 2;
                continue;
            }
            b'"' if !in_bt => in_dq = !in_dq,
            b'`' if !in_dq => in_bt = !in_bt,
            b'(' if !in_dq && !in_bt => depth += 1,
            b')' if !in_dq && !in_bt => depth = depth.saturating_sub(1),
            _ if !in_dq && !in_bt && depth == 0 && bytes[i..].starts_with(op.as_bytes()) => {
                if op == "="
                    && (bytes.get(i + 1) == Some(&b'=')
                        || (i > 0 && matches!(bytes[i - 1], b':' | b'!' | b'<' | b'>' | b'=')))
                {
                    i += 1;
                    continue;
                }
                return Some((&s[..i], &s[i + op.len()..]));
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn parse_pipeline(s: &str) -> Result<Pipeline, ValidatorError> {
    let stages = split_outside_quotes(s, b'|');
    let mut cmds = Vec::with_capacity(stages.len());
    for stage in stages {
        let args = lex_exprs(stage.trim())?;
        if args.is_empty() {
            return Err(ValidatorError::new(
                BottomKind::EvalError,
                "text/template: empty command in pipeline",
            ));
        }
        cmds.push(args);
    }
    Ok(Pipeline { cmds })
}

fn split_outside_quotes(s: &str, sep: u8) -> Vec<&str> {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut in_dq = false;
    let mut in_bt = false;
    let mut depth = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if in_dq => {
                i += 2;
                continue;
            }
            b'"' if !in_bt => in_dq = !in_dq,
            b'`' if !in_dq => in_bt = !in_bt,
            b'(' if !in_dq && !in_bt => depth += 1,
            b')' if !in_dq && !in_bt => depth = depth.saturating_sub(1),
            b if !in_dq && !in_bt && depth == 0 && b == sep => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    out.push(&s[start..]);
    out
}

#[expect(
    clippy::expect_used,
    reason = "invariant checked by the surrounding code; the message names it"
)]
fn lex_exprs(s: &str) -> Result<Vec<Expr>, ValidatorError> {
    let mut exprs = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        match bytes[i] {
            b'(' => {
                let mut depth = 1usize;
                let start = i + 1;
                i += 1;
                let mut in_dq = false;
                let mut in_bt = false;
                while i < bytes.len() && depth > 0 {
                    match bytes[i] {
                        b'\\' if in_dq => {
                            i += 2;
                            continue;
                        }
                        b'"' if !in_bt => in_dq = !in_dq,
                        b'`' if !in_dq => in_bt = !in_bt,
                        b'(' if !in_dq && !in_bt => depth += 1,
                        b')' if !in_dq && !in_bt => depth -= 1,
                        _ => {}
                    }
                    i += 1;
                }
                if depth != 0 {
                    return Err(ValidatorError::new(
                        BottomKind::EvalError,
                        "text/template: unclosed '('",
                    ));
                }
                let inner = &s[start..i - 1];
                exprs.push(Expr::Paren(parse_pipeline(inner)?));
            }
            b'"' => {
                let start = i;
                i += 1;
                let mut unescaped = String::new();
                while i < bytes.len() && bytes[i] != b'"' {
                    if bytes[i] == b'\\' {
                        i += 1;
                        let esc = *bytes.get(i).ok_or_else(|| {
                            ValidatorError::new(BottomKind::EvalError, "unterminated string")
                        })?;
                        match esc {
                            b'n' => unescaped.push('\n'),
                            b'r' => unescaped.push('\r'),
                            b't' => unescaped.push('\t'),
                            b'\\' => unescaped.push('\\'),
                            b'"' => unescaped.push('"'),
                            other if other.is_ascii() => unescaped.push(other as char),
                            _ => {
                                // The escaped character is a whole UTF-8 sequence:
                                // taking its first byte alone would split it.
                                let ch = s[i..].chars().next().expect("utf8");
                                unescaped.push(ch);
                                i += ch.len_utf8() - 1;
                            }
                        }
                        i += 1;
                    } else {
                        let ch = s[i..].chars().next().expect("utf8");
                        unescaped.push(ch);
                        i += ch.len_utf8();
                    }
                }
                if bytes.get(i) != Some(&b'"') {
                    return Err(ValidatorError::new(
                        BottomKind::EvalError,
                        format!("text/template: unclosed string at {}", &s[start..]),
                    ));
                }
                i += 1;
                exprs.push(Expr::Str(unescaped));
            }
            b'`' => {
                let start = i + 1;
                i += 1;
                while i < bytes.len() && bytes[i] != b'`' {
                    i += 1;
                }
                if bytes.get(i) != Some(&b'`') {
                    return Err(ValidatorError::new(
                        BottomKind::EvalError,
                        "text/template: unclosed raw string",
                    ));
                }
                let text = s[start..i].to_string();
                i += 1;
                exprs.push(Expr::Str(text));
            }
            _ => {
                let start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b')' {
                    i += 1;
                }
                let tok = &s[start..i];
                exprs.push(parse_atom_token(tok)?);
            }
        }
    }
    Ok(exprs)
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn parse_atom_token(tok: &str) -> Result<Expr, ValidatorError> {
    if tok == "." {
        return Ok(Expr::Dot);
    }
    if tok == "true" {
        return Ok(Expr::Bool(true));
    }
    if tok == "false" {
        return Ok(Expr::Bool(false));
    }
    if tok == "nil" {
        return Ok(Expr::Null);
    }
    if let Some(rest) = tok.strip_prefix('$') {
        let mut parts = rest.split('.');
        let var = format!("${}", parts.next().unwrap_or(""));
        let fields = parts.map(str::to_string).collect();
        return Ok(Expr::Var(var, fields));
    }
    if let Some(rest) = tok.strip_prefix('.') {
        let fields = rest.split('.').map(str::to_string).collect();
        return Ok(Expr::FieldChain(fields));
    }
    if let Ok(iv) = tok.parse::<i64>() {
        return Ok(Expr::Int(iv));
    }
    if let Ok(fv) = tok.parse::<f64>()
        && tok.contains(['.', 'e', 'E'])
    {
        return Ok(Expr::Float(fv));
    }
    Ok(Expr::Ident(tok.to_string()))
}

enum FlowControl {
    None,
    Break,
    Continue,
}

struct EvalCtx<'a> {
    root: &'a MaterializedValue,
    defines: &'a HashMap<String, Vec<Node>>,
    vars: Vec<HashMap<String, MaterializedValue>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Declare {
    Yes,
    No,
}

impl EvalCtx<'_> {
    fn get_var(&self, name: &str) -> Option<&MaterializedValue> {
        if name == "$" {
            return Some(self.root);
        }
        for scope in self.vars.iter().rev() {
            if let Some(v) = scope.get(name) {
                return Some(v);
            }
        }
        None
    }

    fn set_var(&mut self, name: String, val: MaterializedValue, declare: Declare) {
        let declare = matches!(declare, Declare::Yes);
        if declare {
            if let Some(top) = self.vars.last_mut() {
                top.insert(name, val);
            }
            return;
        }
        for scope in self.vars.iter_mut().rev() {
            if let std::collections::hash_map::Entry::Occupied(mut entry) =
                scope.entry(name.clone())
            {
                entry.insert(val);
                return;
            }
        }
        if let Some(top) = self.vars.last_mut() {
            top.insert(name, val);
        }
    }
}

fn render_template(templ: &str, data: &MaterializedValue) -> Result<String, ValidatorError> {
    let (nodes, defines) = parse_template(templ)?;
    let mut ctx = EvalCtx {
        root: data,
        defines: &defines,
        vars: vec![HashMap::new()],
    };
    let mut out = String::new();
    eval_nodes(EvalNodesArgs {
        nodes: &nodes,
        dot: data,
        ctx: &mut ctx,
        out: &mut out,
    })?;
    Ok(out)
}

struct EvalNodesArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    nodes: &'a0 [Node],
    dot: &'a1 MaterializedValue,
    ctx: &'a2 mut EvalCtx<'a3>,
    out: &'a4 mut String,
}

#[expect(
    clippy::branches_sharing_code,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn eval_nodes(
    EvalNodesArgs {
        nodes,
        dot,
        ctx,
        out,
    }: EvalNodesArgs<'_, '_, '_, '_, '_>,
) -> Result<FlowControl, ValidatorError> {
    for node in nodes {
        match node {
            Node::Text(t) => out.push_str(t),
            Node::Action(pipe) => {
                let val = eval_pipeline(pipe, dot, ctx)?;
                write_tpl_value(&val, out);
            }
            Node::Assign {
                names,
                declare,
                pipe,
            } => {
                let val = eval_pipeline(pipe, dot, ctx)?;
                if let Some(name) = names.last() {
                    ctx.set_var(
                        name.clone(),
                        val,
                        if *declare { Declare::Yes } else { Declare::No },
                    );
                }
            }
            Node::If {
                cond,
                then_body,
                else_body,
            } => {
                let cv = eval_pipeline(cond, dot, ctx)?;
                let branch = if is_truthy(&cv) { then_body } else { else_body };
                ctx.vars.push(HashMap::new());
                let fc = eval_nodes(EvalNodesArgs {
                    nodes: branch,
                    dot,
                    ctx,
                    out,
                })?;
                ctx.vars.pop();
                if !matches!(fc, FlowControl::None) {
                    return Ok(fc);
                }
            }
            Node::With {
                pipe,
                then_body,
                else_body,
            } => {
                let v = eval_pipeline(pipe, dot, ctx)?;
                if is_truthy(&v) {
                    ctx.vars.push(HashMap::new());
                    let fc = eval_nodes(EvalNodesArgs {
                        nodes: then_body,
                        dot: &v,
                        ctx,
                        out,
                    })?;
                    ctx.vars.pop();
                    if !matches!(fc, FlowControl::None) {
                        return Ok(fc);
                    }
                } else {
                    ctx.vars.push(HashMap::new());
                    let fc = eval_nodes(EvalNodesArgs {
                        nodes: else_body,
                        dot,
                        ctx,
                        out,
                    })?;
                    ctx.vars.pop();
                    if !matches!(fc, FlowControl::None) {
                        return Ok(fc);
                    }
                }
            }
            Node::Range {
                vars,
                pipe,
                body,
                else_body,
            } => {
                let seq = eval_pipeline(pipe, dot, ctx)?;
                let mut entries: Vec<(MaterializedValue, MaterializedValue)> = Vec::new();
                match &seq {
                    MaterializedValue::List(l) => {
                        for (idx, item) in l.elements.iter().enumerate() {
                            entries.push((
                                MaterializedValue::int(i64::try_from(idx).unwrap_or(i64::MAX)),
                                item.clone(),
                            ));
                        }
                    }
                    MaterializedValue::Struct(s) => {
                        let mut keys: Vec<(&String, &MaterializedValue)> = s
                            .fields
                            .iter()
                            .filter(|(_, (info, _))| info.is_exported_data())
                            .map(|(k, (_, v))| (k, v))
                            .collect();
                        keys.sort_by(|a, b| a.0.cmp(b.0));
                        for (k, v) in keys {
                            entries.push((MaterializedValue::string(k.clone()), v.clone()));
                        }
                    }
                    MaterializedValue::Int(Some(n)) => {
                        if let Some(count) = n.to_i64()
                            && count > 0
                        {
                            for i in 0..count {
                                entries
                                    .push((MaterializedValue::int(i), MaterializedValue::int(i)));
                            }
                        }
                    }
                    _ => {}
                }
                if entries.is_empty() {
                    ctx.vars.push(HashMap::new());
                    let fc = eval_nodes(EvalNodesArgs {
                        nodes: else_body,
                        dot,
                        ctx,
                        out,
                    })?;
                    ctx.vars.pop();
                    if !matches!(fc, FlowControl::None) {
                        return Ok(fc);
                    }
                } else {
                    for (k, v) in entries {
                        ctx.vars.push(HashMap::new());
                        if vars.len() == 1 {
                            ctx.set_var(vars[0].clone(), v.clone(), Declare::Yes);
                        } else if vars.len() >= 2 {
                            ctx.set_var(vars[0].clone(), k, Declare::Yes);
                            ctx.set_var(vars[1].clone(), v.clone(), Declare::Yes);
                        }
                        let fc = eval_nodes(EvalNodesArgs {
                            nodes: body,
                            dot: &v,
                            ctx,
                            out,
                        })?;
                        ctx.vars.pop();
                        match fc {
                            FlowControl::None | FlowControl::Continue => {}
                            FlowControl::Break => break,
                        }
                    }
                }
            }
            Node::Template { name, arg } => {
                let target_dot = match arg {
                    Some(p) => eval_pipeline(p, dot, ctx)?,
                    None => MaterializedValue::Null,
                };
                let body = ctx.defines.get(name).cloned().ok_or_else(|| {
                    ValidatorError::new(
                        BottomKind::EvalError,
                        format!("text/template: template {name:?} not defined"),
                    )
                })?;
                ctx.vars.push(HashMap::new());
                eval_nodes(EvalNodesArgs {
                    nodes: &body,
                    dot: &target_dot,
                    ctx,
                    out,
                })?;
                ctx.vars.pop();
            }
            Node::Break => return Ok(FlowControl::Break),
            Node::Continue => return Ok(FlowControl::Continue),
        }
    }
    Ok(FlowControl::None)
}

fn eval_pipeline(
    pipe: &Pipeline,
    dot: &MaterializedValue,
    ctx: &EvalCtx<'_>,
) -> Result<MaterializedValue, ValidatorError> {
    let mut piped: Option<MaterializedValue> = None;
    for cmd in &pipe.cmds {
        let val = eval_command(EvalCommandArgs {
            cmd,
            piped: piped.take(),
            dot,
            ctx,
        })?;
        piped = Some(val);
    }
    Ok(piped.unwrap_or(MaterializedValue::Null))
}

struct EvalCommandArgs<'a0, 'a1, 'a2, 'a3> {
    cmd: &'a0 [Expr],
    piped: Option<MaterializedValue>,
    dot: &'a1 MaterializedValue,
    ctx: &'a2 EvalCtx<'a3>,
}

fn eval_command(
    EvalCommandArgs {
        cmd,
        piped,
        dot,
        ctx,
    }: EvalCommandArgs<'_, '_, '_, '_>,
) -> Result<MaterializedValue, ValidatorError> {
    if cmd.len() == 1 && piped.is_none() {
        if let Expr::Ident(fn_name) = &cmd[0] {
            return call_tpl_fn(fn_name, &[]);
        }
        return eval_expr(&cmd[0], dot, ctx);
    }
    match &cmd[0] {
        Expr::Ident(fn_name) => {
            let mut args = Vec::with_capacity(cmd.len() - 1 + usize::from(piped.is_some()));
            for e in &cmd[1..] {
                args.push(eval_expr(e, dot, ctx)?);
            }
            if let Some(p) = piped {
                args.push(p);
            }
            call_tpl_fn(fn_name, &args)
        }
        other => {
            if cmd.len() > 1 || piped.is_some() {
                return Err(ValidatorError::new(
                    BottomKind::EvalError,
                    "text/template: cannot pass arguments to non-function",
                ));
            }
            eval_expr(other, dot, ctx)
        }
    }
}

fn eval_expr(
    expr: &Expr,
    dot: &MaterializedValue,
    ctx: &EvalCtx<'_>,
) -> Result<MaterializedValue, ValidatorError> {
    match expr {
        Expr::Dot => Ok(dot.clone()),
        Expr::FieldChain(fields) => lookup_chain(dot, fields),
        Expr::Var(name, fields) => {
            let base = ctx.get_var(name).ok_or_else(|| {
                ValidatorError::new(
                    BottomKind::EvalError,
                    format!("text/template: undefined variable {name}"),
                )
            })?;
            lookup_chain(base, fields)
        }
        Expr::Ident(name) => Err(ValidatorError::new(
            BottomKind::EvalError,
            format!("text/template: function {name:?} not defined"),
        )),
        Expr::Str(s) => Ok(MaterializedValue::string(s.clone())),
        Expr::Int(i) => Ok(MaterializedValue::int(*i)),
        Expr::Float(f) => {
            let mut s = format!("{f}");
            if !s.contains(['.', 'e', 'E']) {
                s.push_str(".0");
            }
            let cf = rscue_core::parse_cue_float(&s)
                .map_err(|e| ValidatorError::new(BottomKind::EvalError, e.to_string()))?;
            Ok(MaterializedValue::Float(Some(cf)))
        }
        Expr::Bool(b) => Ok(MaterializedValue::Bool(Some(*b))),
        Expr::Null => Ok(MaterializedValue::Null),
        Expr::Paren(pipe) => eval_pipeline(pipe, dot, ctx),
    }
}

fn lookup_chain(
    base: &MaterializedValue,
    fields: &[String],
) -> Result<MaterializedValue, ValidatorError> {
    let mut cur: &dyn ValueView = base;
    for f in fields {
        cur = unwrap_default(cur);
        match cur.kind() {
            ValueKind::Struct => match cur.lookup_field(f) {
                Some(next) => cur = next,
                None => return Ok(MaterializedValue::Null),
            },
            _ => {
                return Err(ValidatorError::new(
                    BottomKind::EvalError,
                    format!(
                        "text/template: can't evaluate field {f} in type {:?}",
                        cur.kind()
                    ),
                ));
            }
        }
    }
    materialize_view(cur)
}

fn call_tpl_fn(
    name: &str,
    args: &[MaterializedValue],
) -> Result<MaterializedValue, ValidatorError> {
    match name {
        "and" => {
            let mut last = MaterializedValue::Bool(Some(false));
            for a in args {
                last = a.clone();
                if !is_truthy(a) {
                    return Ok(last);
                }
            }
            Ok(last)
        }
        "or" => {
            let mut last = MaterializedValue::Bool(Some(false));
            for a in args {
                last = a.clone();
                if is_truthy(a) {
                    return Ok(last);
                }
            }
            Ok(last)
        }
        "not" => {
            if args.len() != 1 {
                return Err(ValidatorError::new(
                    BottomKind::EvalError,
                    "text/template: not takes 1 argument",
                ));
            }
            Ok(MaterializedValue::Bool(Some(!is_truthy(&args[0]))))
        }
        "eq" => {
            if args.len() < 2 {
                return Err(ValidatorError::new(
                    BottomKind::EvalError,
                    "text/template: eq takes at least 2 arguments",
                ));
            }
            for b in &args[1..] {
                if cue_values_equal(&args[0], b).unwrap_or(false) {
                    return Ok(MaterializedValue::Bool(Some(true)));
                }
            }
            Ok(MaterializedValue::Bool(Some(false)))
        }
        "ne" => {
            if args.len() != 2 {
                return Err(ValidatorError::new(
                    BottomKind::EvalError,
                    "text/template: ne takes 2 arguments",
                ));
            }
            Ok(MaterializedValue::Bool(Some(
                !cue_values_equal(&args[0], &args[1]).unwrap_or(false),
            )))
        }
        "lt" | "le" | "gt" | "ge" => {
            if args.len() != 2 {
                return Err(ValidatorError::new(
                    BottomKind::EvalError,
                    format!("text/template: {name} takes 2 arguments"),
                ));
            }
            let ord = cue_values_cmp(&args[0], &args[1])?;
            let ok = match name {
                "lt" => ord == Ordering::Less,
                "le" => ord != Ordering::Greater,
                "gt" => ord == Ordering::Greater,
                "ge" => ord != Ordering::Less,
                _ => unreachable!(),
            };
            Ok(MaterializedValue::Bool(Some(ok)))
        }
        "len" => {
            if args.len() != 1 {
                return Err(ValidatorError::new(
                    BottomKind::EvalError,
                    "text/template: len takes 1 argument",
                ));
            }
            let n = match &args[0] {
                MaterializedValue::String(Some(s)) => s.len(),
                MaterializedValue::Bytes(Some(b)) => b.len(),
                MaterializedValue::List(l) => l.elements.len(),
                MaterializedValue::Struct(s) => s
                    .fields
                    .values()
                    .filter(|(i, _)| i.is_exported_data())
                    .count(),
                MaterializedValue::Null => 0,
                other => {
                    return Err(ValidatorError::new(
                        BottomKind::EvalError,
                        format!("text/template: len of type {:?}", other.kind()),
                    ));
                }
            };
            Ok(MaterializedValue::Int(Some(CueInt::Small(n as i128))))
        }
        "index" => {
            if args.is_empty() {
                return Err(ValidatorError::new(
                    BottomKind::EvalError,
                    "text/template: index takes at least 1 argument",
                ));
            }
            let mut cur = args[0].clone();
            for idx_val in &args[1..] {
                match (&cur, idx_val) {
                    (MaterializedValue::List(l), MaterializedValue::Int(Some(i))) => {
                        let idx = i
                            .to_i64()
                            .and_then(|v| usize::try_from(v).ok())
                            .ok_or_else(|| {
                                ValidatorError::new(
                                    BottomKind::EvalError,
                                    "text/template: index out of range",
                                )
                            })?;
                        cur = l.elements.get(idx).cloned().ok_or_else(|| {
                            ValidatorError::new(
                                BottomKind::EvalError,
                                "text/template: index out of range",
                            )
                        })?;
                    }
                    (MaterializedValue::Struct(s), MaterializedValue::String(Some(k))) => {
                        cur = s
                            .fields
                            .get(k)
                            .map_or(MaterializedValue::Null, |(_, v)| v.clone());
                    }
                    _ => {
                        return Err(ValidatorError::new(
                            BottomKind::EvalError,
                            "text/template: invalid index target/key",
                        ));
                    }
                }
            }
            Ok(cur)
        }
        "print" => {
            let mut buf = String::new();
            for (idx, a) in args.iter().enumerate() {
                if idx > 0 {
                    // Go fmt.Sprint inserts space between two non-string arguments.
                    let prev_str = matches!(args[idx - 1], MaterializedValue::String(_));
                    let cur_str = matches!(a, MaterializedValue::String(_));
                    if !prev_str && !cur_str {
                        buf.push(' ');
                    }
                }
                write_tpl_value(a, &mut buf);
            }
            Ok(MaterializedValue::string(buf))
        }
        "println" => {
            let mut buf = String::new();
            for (idx, a) in args.iter().enumerate() {
                if idx > 0 {
                    buf.push(' ');
                }
                write_tpl_value(a, &mut buf);
            }
            buf.push('\n');
            Ok(MaterializedValue::string(buf))
        }
        "printf" => {
            if args.is_empty() {
                return Err(ValidatorError::new(
                    BottomKind::EvalError,
                    "text/template: printf requires format string",
                ));
            }
            let fmt_str = require_str(&args[0], "printf format")?;
            Ok(MaterializedValue::string(go_printf(fmt_str, &args[1..])))
        }
        "html" => {
            let mut buf = String::new();
            for a in args {
                write_tpl_value(a, &mut buf);
            }
            Ok(MaterializedValue::string(go_template_html_escape(&buf)))
        }
        "js" => {
            let mut buf = String::new();
            for a in args {
                write_tpl_value(a, &mut buf);
            }
            Ok(MaterializedValue::string(go_template_js_escape(&buf)))
        }
        "urlquery" => {
            let mut buf = String::new();
            for a in args {
                write_tpl_value(a, &mut buf);
            }
            let mut escaped = String::with_capacity(buf.len());
            for &b in buf.as_bytes() {
                if b == b' ' {
                    escaped.push('+');
                } else if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                    escaped.push(b as char);
                } else {
                    let _ = write!(escaped, "%{b:02X}");
                }
            }
            Ok(MaterializedValue::string(escaped))
        }
        other => Err(ValidatorError::new(
            BottomKind::EvalError,
            format!("text/template: function {other:?} not defined"),
        )),
    }
}

#[expect(
    clippy::match_same_arms,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn go_printf(fmt: &str, args: &[MaterializedValue]) -> String {
    let mut out = String::new();
    let mut chars = fmt.chars().peekable();
    let mut arg_idx = 0usize;
    while let Some(ch) = chars.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        if chars.peek() == Some(&'%') {
            chars.next();
            out.push('%');
            continue;
        }
        // Parse minimal flags/width/prec then verb
        while chars
            .peek()
            .is_some_and(|c| matches!(c, '-' | '+' | ' ' | '#' | '0'..='9' | '.'))
        {
            chars.next();
        }
        let verb = chars.next().unwrap_or('v');
        let Some(arg) = args.get(arg_idx) else {
            out.push('%');
            out.push(verb);
            continue;
        };
        arg_idx += 1;
        match verb {
            's' | 'v' | 'd' | 't' | 'f' | 'g' => write_tpl_value(arg, &mut out),
            'q' => {
                let mut s = String::new();
                write_tpl_value(arg, &mut s);
                let _ = write!(out, "{s:?}");
            }
            'x' => {
                if let Some(i) = arg.as_int().and_then(CueInt::to_i128) {
                    let _ = write!(out, "{i:x}");
                } else {
                    write_tpl_value(arg, &mut out);
                }
            }
            'X' => {
                if let Some(i) = arg.as_int().and_then(CueInt::to_i128) {
                    let _ = write!(out, "{i:X}");
                } else {
                    write_tpl_value(arg, &mut out);
                }
            }
            _ => write_tpl_value(arg, &mut out),
        }
    }
    out
}

#[expect(
    clippy::match_same_arms,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn is_truthy(v: &MaterializedValue) -> bool {
    match v {
        MaterializedValue::Null => false,
        MaterializedValue::Bool(Some(b)) => *b,
        MaterializedValue::Int(Some(i)) => !i.is_zero(),
        MaterializedValue::Float(Some(f)) => !f.is_zero(),
        MaterializedValue::String(Some(s)) => !s.is_empty(),
        MaterializedValue::Bytes(Some(b)) => !b.is_empty(),
        MaterializedValue::List(l) => !l.elements.is_empty(),
        MaterializedValue::Struct(s) => s.fields.values().any(|(i, _)| i.is_exported_data()),
        _ => false,
    }
}

fn write_tpl_value(v: &MaterializedValue, out: &mut String) {
    match v {
        MaterializedValue::Null => out.push_str("<no value>"),
        MaterializedValue::Bool(Some(b)) => out.push_str(if *b { "true" } else { "false" }),
        MaterializedValue::Int(Some(i)) => {
            let _ = write!(out, "{i}");
        }
        MaterializedValue::Float(Some(f)) => {
            let _ = write!(out, "{f}");
        }
        MaterializedValue::String(Some(s)) => out.push_str(s),
        MaterializedValue::Bytes(Some(b)) => {
            let _ = write!(out, "{b:?}");
        }
        MaterializedValue::List(l) => {
            out.push('[');
            for (idx, elem) in l.elements.iter().enumerate() {
                if idx > 0 {
                    out.push(' ');
                }
                write_tpl_value(elem, out);
            }
            out.push(']');
        }
        MaterializedValue::Struct(s) => {
            out.push_str("map[");
            let mut entries: Vec<_> = s
                .fields
                .iter()
                .filter(|(_, (i, _))| i.is_exported_data())
                .map(|(k, (_, val))| (k, val))
                .collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            for (idx, (k, val)) in entries.into_iter().enumerate() {
                if idx > 0 {
                    out.push(' ');
                }
                out.push_str(k);
                out.push(':');
                write_tpl_value(val, out);
            }
            out.push(']');
        }
        _ => {
            let _ = write!(out, "{v:?}");
        }
    }
}
