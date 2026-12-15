//! Fast, decoupled CUE file header and `@if(...)` build-expression scanner.
//!
//! [`HeaderScanner`] decouples `rscue-loader` from `rscue-parser` during
//! Wave 1 while providing [`FastHeaderScanner`], a zero-allocation-friendly byte
//! scanner for `package`, `import`, `@if(...)`, and `@ignore(...)` headers.

use std::path::Path;

use crate::error::LoaderError;
use crate::import_path::{ImportPath, is_valid_cue_package_ident};
use crate::scan_cursor::{ByteCursor, EscapeError, Separators};

/// An attribute name, body and byte range.
type ScannedAttr = (String, String, (u32, u32));

/// File-level build attribute appearing before the `package` clause (or first decl).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BuildAttr {
    /// `@if(expr)` conditional build tag attribute.
    If {
        /// The expr src.
        expr_src: String,
        /// The byte range.
        byte_range: (u32, u32),
    },
    /// `@ignore()` unconditional exclusion attribute.
    Ignore {
        /// The byte range.
        byte_range: (u32, u32),
    },
}

/// A single `import` specification extracted from a CUE file header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScannedImport {
    /// Optional local alias (`import c "example.com/pkg"` -> `Some("c")`).
    pub alias: Option<String>,
    /// Unquoted import string exactly as written in source.
    pub raw_path: String,
    /// Parsed canonical CUE import path (`path`, `@major`, `:qualifier`).
    pub parsed: ImportPath,
    /// Byte offset of the import specification (the alias, when present).
    pub position: u32,
    /// Byte offsets `[start, end)` of the import path literal in the file.
    pub byte_range: (u32, u32),
}

/// Metadata extracted from the top of a `.cue` source file without parsing the full body.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScannedFileHeader {
    /// Package name declared by `package <ident>`, if present.
    pub package: Option<String>,
    /// Byte offsets `[start, end)` of the package name identifier, if present.
    pub package_range: Option<(u32, u32)>,
    /// All import specifications declared in the file header.
    pub imports: Vec<ScannedImport>,
    /// File-level `@if(...)` or `@ignore(...)` attribute found before `package` / first decl.
    pub build_attr: Option<BuildAttr>,
}

/// Trait abstracting header extraction from `.cue` source files.
///
/// Decoupled from `rscue-parser` so callers can swap in an AST-backed scanner
/// or use [`FastHeaderScanner`] directly.
pub trait HeaderScanner: Send + Sync {
    /// Scans the file header (`@attr`, `package`, `import`) from `source`.
    ///
    /// # Errors
    ///
    /// Returns an error if scan header fails.
    fn scan_header(&self, path: &Path, source: &str) -> Result<ScannedFileHeader, LoaderError>;
}

impl<S: HeaderScanner + ?Sized> HeaderScanner for &S {
    #[inline]
    fn scan_header(&self, path: &Path, source: &str) -> Result<ScannedFileHeader, LoaderError> {
        (**self).scan_header(path, source)
    }
}

impl<S: HeaderScanner + ?Sized> HeaderScanner for std::sync::Arc<S> {
    #[inline]
    fn scan_header(&self, path: &Path, source: &str) -> Result<ScannedFileHeader, LoaderError> {
        (**self).scan_header(path, source)
    }
}

/// Fast built-in CUE header scanner stopping at the first non-header declaration.
#[derive(Copy, Clone, Debug, Default)]
pub struct FastHeaderScanner;

impl HeaderScanner for FastHeaderScanner {
    fn scan_header(&self, path: &Path, source: &str) -> Result<ScannedFileHeader, LoaderError> {
        Scanner::new(path, source).scan()
    }
}

/// The partial header used by Go's modimports ImportsOnly pass.
pub(crate) struct TidyHeader {
    pub(crate) header: ScannedFileHeader,
    pub(crate) duplicate_if: bool,
    pub(crate) invalid_import: Option<String>,
    pub(crate) unexpected_nul: bool,
}

impl FastHeaderScanner {
    /// Scan imports for modimports, leaving import path validation to modpkgload.
    #[expect(
        clippy::trivially_copy_pass_by_ref,
        clippy::unused_self,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    pub(crate) fn scan_tidy_header(&self, path: &Path, source: &str) -> TidyHeader {
        Scanner::new(path, source).scan_tidy()
    }
}

struct Scanner<'a> {
    path: &'a Path,
    cursor: ByteCursor<'a>,
}

impl<'a> Scanner<'a> {
    fn new(path: &'a Path, src: &'a str) -> Self {
        Self {
            path,
            cursor: ByteCursor::new(src),
        }
    }

    fn scan(mut self) -> Result<ScannedFileHeader, LoaderError> {
        let mut header = ScannedFileHeader::default();
        let path = self.path;
        self.scan_into(
            &mut header,
            || {
                Err(LoaderError::InvalidBuildAttr {
                    path: path.to_path_buf(),
                    message: "multiple @if attributes before package clause".to_owned(),
                    span: None,
                })
            },
            Self::scan_import,
        )?;
        Ok(header)
    }

    fn scan_tidy(mut self) -> TidyHeader {
        let mut header = ScannedFileHeader::default();
        let mut duplicate_if = false;
        let mut invalid_import = None;
        // Go's imports-only scan keeps the partial header on a syntax error.
        let _ = self.scan_into(
            &mut header,
            || {
                duplicate_if = true;
                Ok(())
            },
            |scanner| scanner.scan_tidy_import(&mut invalid_import),
        );
        let end = (self.cursor.pos + 1).min(self.cursor.src.len());
        TidyHeader {
            header,
            duplicate_if,
            invalid_import,
            unexpected_nul: self.cursor.bytes[..end].contains(&0),
        }
    }

    fn scan_into(
        &mut self,
        header: &mut ScannedFileHeader,
        mut on_duplicate_if: impl FnMut() -> Result<(), LoaderError>,
        mut scan_import: impl FnMut(&mut Self) -> Result<ScannedImport, LoaderError>,
    ) -> Result<(), LoaderError> {
        let mut duplicate_if = false;
        // Phase 1: pre-package attributes (`@if(...)`, `@ignore()`, `@extern(...)`, etc.)
        // and optional `package <ident>` clause.
        loop {
            self.cursor.skip_trivia(Separators::Yes);
            if self.is_eof() {
                return Ok(());
            }

            if self.cursor.peek() == Some(b'@') {
                let (name, body, range) = self.scan_attr()?;
                if duplicate_if {
                    continue;
                }
                match name.as_str() {
                    "ignore" => {
                        header.build_attr = Some(BuildAttr::Ignore { byte_range: range });
                    }
                    "if" => {
                        if let Some(BuildAttr::If { .. }) = header.build_attr {
                            on_duplicate_if()?;
                            duplicate_if = true;
                            continue;
                        }
                        if header.build_attr.is_none() {
                            header.build_attr = Some(BuildAttr::If {
                                expr_src: body,
                                byte_range: range,
                            });
                        }
                    }
                    _ => {
                        // Other file-level attributes like `@extern(embed)` or `@version(...)`.
                    }
                }
                continue;
            }

            if self.try_keyword("package") {
                let checkpoint = self.cursor.pos;
                self.cursor.skip_trivia(Separators::No);
                // Distinguish `package: ...` or `package = ...` (field label) from `package <ident>`.
                if matches!(self.cursor.peek(), Some(b':' | b'=')) {
                    // Field named `package`: no package clause in this file.
                    self.cursor.pos = checkpoint;
                    return Ok(());
                }
                let (ident, ident_range) =
                    self.scan_ident().ok_or_else(|| LoaderError::SyntaxError {
                        path: self.path.to_path_buf(),
                        message: "expected identifier after 'package'".to_owned(),
                        span: None,
                    })?;
                header.package = Some(ident.to_owned());
                header.package_range = Some(ident_range);
                break;
            }

            // No package clause before `import` or another declaration.
            break;
        }

        // Phase 2: `import` declarations (also skips non-build attributes if after `package`).
        loop {
            self.cursor.skip_trivia(Separators::Yes);
            if self.is_eof() {
                break;
            }

            if self.cursor.peek() == Some(b'@') {
                // Attribute after `package` or at top-level after package: skip without
                // treating as build tag (per CUE spec).
                let _ = self.scan_attr()?;
                continue;
            }

            if self.try_keyword("import") {
                let checkpoint = self.cursor.pos;
                self.cursor.skip_trivia(Separators::No);
                if matches!(self.cursor.peek(), Some(b':' | b'=')) {
                    // Field named `import: ...`, body starts here.
                    self.cursor.pos = checkpoint;
                    break;
                }
                self.scan_import_decl(&mut header.imports, &mut scan_import)?;
                continue;
            }

            // Reached first non-header declaration: stop immediately.
            break;
        }

        Ok(())
    }

    fn scan_import_decl(
        &mut self,
        out: &mut Vec<ScannedImport>,
        scan_import: &mut impl FnMut(&mut Self) -> Result<ScannedImport, LoaderError>,
    ) -> Result<(), LoaderError> {
        self.cursor.skip_trivia(Separators::No);
        if self.cursor.peek() == Some(b'(') {
            self.cursor.pos += 1;
            loop {
                self.cursor.skip_trivia(Separators::Yes);
                if self.cursor.peek() == Some(b')') {
                    self.cursor.pos += 1;
                    break;
                }
                if self.is_eof() {
                    return Err(LoaderError::SyntaxError {
                        path: self.path.to_path_buf(),
                        message: "unterminated import ( ... ) block".to_owned(),
                        span: None,
                    });
                }
                out.push(scan_import(self)?);
            }
        } else {
            out.push(scan_import(self)?);
        }
        Ok(())
    }

    fn scan_import_alias(&mut self) -> Result<Option<String>, LoaderError> {
        self.cursor.skip_trivia(Separators::No);
        if let Some(b) = self.cursor.peek()
            && b != b'"'
            && b != b'#'
            && b != b'\''
        {
            let (ident, _) = self.scan_ident().ok_or_else(|| LoaderError::SyntaxError {
                path: self.path.to_path_buf(),
                message: "expected import alias or string path".to_owned(),
                span: None,
            })?;
            self.cursor.skip_trivia(Separators::No);
            return Ok(Some(ident.to_owned()));
        }
        Ok(None)
    }

    fn scan_import(&mut self) -> Result<ScannedImport, LoaderError> {
        let position = u32::try_from(self.cursor.pos).unwrap_or(u32::MAX);
        let alias = self.scan_import_alias()?;
        let (raw_path, byte_range) = self.scan_string_lit()?;
        let parsed = crate::module::parse_import_path(&raw_path).into();
        Ok(ScannedImport {
            alias,
            raw_path,
            parsed,
            position,
            byte_range,
        })
    }

    fn scan_tidy_import(
        &mut self,
        invalid_import: &mut Option<String>,
    ) -> Result<ScannedImport, LoaderError> {
        let position = u32::try_from(self.cursor.pos).unwrap_or(u32::MAX);
        let alias = self.scan_import_alias().inspect_err(|_| {
            invalid_import.get_or_insert_with(String::new);
        })?;
        let start = self.cursor.pos;
        let (mut raw_path, byte_range) = self.scan_string_lit().inspect_err(|_| {
            invalid_import.get_or_insert_with(|| self.tidy_import_token(start).to_owned());
        })?;
        let token = &self.cursor.src[start..self.cursor.pos];
        if let Some(unquoted) = unquote_go_import(token) {
            raw_path = unquoted;
        } else {
            invalid_import.get_or_insert_with(|| token.to_owned());
        }
        let parsed = crate::module::parse_import_path(&raw_path).into();
        Ok(ScannedImport {
            alias,
            raw_path,
            parsed,
            position,
            byte_range,
        })
    }

    fn tidy_import_token(&self, start: usize) -> &str {
        let rest = self.cursor.src[start..].split('\n').next().unwrap_or("");
        let hashes = rest.bytes().take_while(|&byte| byte == b'#').count();
        let Some(&quote @ (b'"' | b'\'')) = rest.as_bytes().get(hashes) else {
            return "";
        };
        if rest[hashes..].starts_with("\"\"\"") {
            return "";
        }
        let mut cursor = ByteCursor::new(rest);
        cursor.pos = hashes + 1;
        while let Some(byte) = cursor.peek() {
            if byte == quote && cursor.take_delimiter(quote, 1, hashes) {
                return &rest[..cursor.pos];
            }
            cursor.pos += 1;
            if byte == b'\\' && cursor.count_hashes(cursor.pos) == hashes {
                cursor.pos += hashes;
                match cursor.peek() {
                    Some(b'(') => return "",
                    Some(_) => cursor.pos += 1,
                    None => break,
                }
            }
        }
        rest
    }

    fn scan_attr(&mut self) -> Result<ScannedAttr, LoaderError> {
        let start = self.cursor.pos;
        debug_assert_eq!(self.cursor.peek(), Some(b'@'));
        self.cursor.pos += 1;
        let (name, _) = self.scan_ident().ok_or_else(|| LoaderError::SyntaxError {
            path: self.path.to_path_buf(),
            message: "expected attribute name after '@'".to_owned(),
            span: None,
        })?;
        let name = name.to_owned();
        if self.cursor.peek() != Some(b'(') {
            return Err(LoaderError::SyntaxError {
                path: self.path.to_path_buf(),
                message: format!("expected '(' after '@{name}'"),
                span: None,
            });
        }
        self.cursor.pos += 1;
        let body_start = self.cursor.pos;
        let mut depth_paren = 1usize;
        let mut depth_brace = 0usize;
        let mut depth_bracket = 0usize;

        while let Some(b) = self.cursor.peek() {
            match b {
                b'(' => {
                    depth_paren += 1;
                    self.cursor.pos += 1;
                }
                b')' => {
                    depth_paren -= 1;
                    if depth_paren == 0 && depth_brace == 0 && depth_bracket == 0 {
                        let body = self.cursor.src[body_start..self.cursor.pos].to_owned();
                        self.cursor.pos += 1;
                        return Ok((
                            name,
                            body,
                            (
                                u32::try_from(start).unwrap_or(u32::MAX),
                                u32::try_from(self.cursor.pos).unwrap_or(u32::MAX),
                            ),
                        ));
                    }
                    self.cursor.pos += 1;
                }
                b'{' => {
                    depth_brace += 1;
                    self.cursor.pos += 1;
                }
                b'}' => {
                    depth_brace = depth_brace.saturating_sub(1);
                    self.cursor.pos += 1;
                }
                b'[' => {
                    depth_bracket += 1;
                    self.cursor.pos += 1;
                }
                b']' => {
                    depth_bracket = depth_bracket.saturating_sub(1);
                    self.cursor.pos += 1;
                }
                b'/' if self.cursor.bytes.get(self.cursor.pos + 1) == Some(&b'/') => {
                    self.cursor.skip_line_comment();
                }
                b'"' | b'\'' | b'#' => {
                    self.skip_any_string_or_hash()?;
                }
                _ => {
                    self.cursor.pos += 1;
                }
            }
        }

        Err(LoaderError::SyntaxError {
            path: self.path.to_path_buf(),
            message: format!("unterminated '@{name}(...)' attribute"),
            span: None,
        })
    }

    fn skip_any_string_or_hash(&mut self) -> Result<(), LoaderError> {
        let hashes = self.cursor.take_hashes();
        let Some(quote @ (b'"' | b'\'')) = self.cursor.peek() else {
            // Standalone `#` (e.g. `#Def` inside attribute)
            if hashes == 0 {
                self.cursor.pos += 1;
            }
            return Ok(());
        };
        let quotes = if self.cursor.take_delimiter(quote, 3, 0) {
            3
        } else {
            self.cursor.pos += 1;
            1
        };

        while self.cursor.pos < self.cursor.bytes.len() {
            let b = self.cursor.bytes[self.cursor.pos];
            if b == b'\\' {
                // Check if escape matches exact hash count: `\###`
                let esc_hashes = self.cursor.count_hashes(self.cursor.pos + 1);
                if esc_hashes == hashes {
                    self.cursor.pos += 1 + esc_hashes;
                    if self.cursor.bytes.get(self.cursor.pos) == Some(&b'(') {
                        // Interpolation `\(expr)` / `\#(expr)`: skip balanced parens
                        self.cursor.pos += 1;
                        let mut depth = 1usize;
                        while self.cursor.pos < self.cursor.bytes.len() && depth > 0 {
                            match self.cursor.bytes[self.cursor.pos] {
                                b'(' => {
                                    depth += 1;
                                    self.cursor.pos += 1;
                                }
                                b')' => {
                                    depth -= 1;
                                    self.cursor.pos += 1;
                                }
                                b'"' | b'\'' | b'#' => {
                                    self.skip_any_string_or_hash()?;
                                }
                                _ => self.cursor.pos += 1,
                            }
                        }
                        continue;
                    }
                    if self.cursor.pos < self.cursor.bytes.len() {
                        self.cursor.pos += 1;
                    }
                    continue;
                }
                self.cursor.pos += 1;
                continue;
            }
            if b == quote && self.cursor.take_delimiter(quote, quotes, hashes) {
                return Ok(());
            }
            self.cursor.pos += 1;
        }
        Err(LoaderError::SyntaxError {
            path: self.path.to_path_buf(),
            message: "unterminated string literal in attribute".to_owned(),
            span: None,
        })
    }

    fn scan_string_lit(&mut self) -> Result<(String, (u32, u32)), LoaderError> {
        let start = self.cursor.pos;
        let hashes = self.cursor.take_hashes();
        if self.cursor.peek() != Some(b'"') {
            return Err(LoaderError::SyntaxError {
                path: self.path.to_path_buf(),
                message: "expected quoted import path string".to_owned(),
                span: None,
            });
        }
        self.cursor.pos += 1;
        let mut out = String::new();
        while self.cursor.pos < self.cursor.bytes.len() {
            let b = self.cursor.bytes[self.cursor.pos];
            if b == b'\n' {
                return Err(LoaderError::SyntaxError {
                    path: self.path.to_path_buf(),
                    message: "newline inside single-line import string".to_owned(),
                    span: None,
                });
            }
            if b == b'\\' {
                let esc_hashes = self.cursor.count_hashes(self.cursor.pos + 1);
                if esc_hashes == hashes {
                    self.cursor.pos += 1 + esc_hashes;
                    let esc = self.scan_escape()?;
                    out.push(esc);
                    continue;
                }
                out.push('\\');
                self.cursor.pos += 1;
                continue;
            }
            if b == b'"' && self.cursor.take_delimiter(b'"', 1, hashes) {
                return Ok((
                    out,
                    (
                        u32::try_from(start).unwrap_or(u32::MAX),
                        u32::try_from(self.cursor.pos).unwrap_or(u32::MAX),
                    ),
                ));
            }
            let ch = self.cursor.src[self.cursor.pos..]
                .chars()
                .next()
                .ok_or_else(|| LoaderError::SyntaxError {
                    path: self.path.to_path_buf(),
                    message: "unexpected EOF in string literal".to_owned(),
                    span: None,
                })?;
            out.push(ch);
            self.cursor.pos += ch.len_utf8();
        }
        Err(LoaderError::SyntaxError {
            path: self.path.to_path_buf(),
            message: "unterminated import string literal".to_owned(),
            span: None,
        })
    }

    fn scan_escape(&mut self) -> Result<char, LoaderError> {
        self.cursor
            .read_escape()
            .map_err(|err| LoaderError::SyntaxError {
                path: self.path.to_path_buf(),
                message: match err {
                    EscapeError::Unterminated => "unterminated escape sequence".into(),
                    EscapeError::Unknown(esc) => format!("unknown escape '\\{}'", char::from(esc)),
                    EscapeError::ShortHex => "short hex escape in string".into(),
                    EscapeError::InvalidHex(slice) => format!("invalid hex escape '\\{slice}'"),
                    EscapeError::InvalidScalar(code) => {
                        format!("invalid unicode codepoint U+{code:X}")
                    }
                    EscapeError::InvalidOctal => "invalid octal escape in string".into(),
                },
                span: None,
            })
    }

    fn try_keyword(&mut self, kw: &str) -> bool {
        if !self.cursor.src[self.cursor.pos..].starts_with(kw) {
            return false;
        }
        let after = self.cursor.pos + kw.len();
        if let Some(ch) = self.cursor.src[after..].chars().next()
            && is_ident_continue(ch)
        {
            return false;
        }
        self.cursor.pos = after;
        true
    }

    fn scan_ident(&mut self) -> Option<(&'a str, (u32, u32))> {
        let start = self.cursor.pos;
        let rest = &self.cursor.src[self.cursor.pos..];
        let mut iter = rest.char_indices();
        let (_, first) = iter.next()?;
        if !is_ident_start(first) {
            return None;
        }
        let mut end = first.len_utf8();
        for (idx, ch) in iter {
            if is_ident_continue(ch) {
                end = idx + ch.len_utf8();
            } else {
                break;
            }
        }
        self.cursor.pos = start + end;
        Some((
            &self.cursor.src[start..self.cursor.pos],
            (
                u32::try_from(start).unwrap_or(u32::MAX),
                u32::try_from(self.cursor.pos).unwrap_or(u32::MAX),
            ),
        ))
    }

    #[inline]
    fn is_eof(&self) -> bool {
        self.cursor.pos >= self.cursor.bytes.len()
    }
}

/// Ports the strconv.Unquote step in modimports.AllImports.
fn unquote_go_import(token: &str) -> Option<String> {
    let body = token.strip_prefix('"')?.strip_suffix('"')?;
    if !body.contains('\\') {
        return Some(body.to_owned());
    }
    let mut bytes = Vec::with_capacity(body.len());
    let mut cursor = ByteCursor::new(body);
    cursor.pos = 0;
    while let Some(byte) = cursor.peek() {
        cursor.pos += 1;
        if byte != b'\\' {
            bytes.push(byte);
            continue;
        }
        let escape = cursor.peek()?;
        if matches!(escape, b'/' | b'\'') {
            return None;
        }
        let ch = cursor.read_escape().ok()?;
        if matches!(escape, b'x' | b'0'..=b'7') {
            bytes.push(u8::try_from(u32::from(ch)).ok()?);
        } else {
            bytes.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes());
        }
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[inline]
fn is_ident_start(ch: char) -> bool {
    ch == '_' || ch == '$' || ch.is_alphabetic()
}

#[inline]
fn is_ident_continue(ch: char) -> bool {
    ch == '_' || ch == '$' || ch.is_alphanumeric()
}

/// Parsed boolean expression inside `@if(...)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BuildExpr {
    /// The tag variant.
    Tag(String),
    /// The not variant.
    Not(Box<Self>),
    /// The and variant.
    And(Box<Self>, Box<Self>),
    /// The or variant.
    Or(Box<Self>, Box<Self>),
}

/// Parses a CUE `@if(...)` build expression (`tag`, `!expr`, `a && b`, `a || b`, `(expr)`).
///
/// # Errors
///
/// Returns an error if parse build expr fails.
pub fn parse_build_expr(path: &Path, expr_src: &str) -> Result<BuildExpr, LoaderError> {
    let mut parser = BuildExprParser {
        path,
        src: expr_src,
        bytes: expr_src.as_bytes(),
        pos: 0,
    };
    let expr = parser.parse_or()?;
    parser.skip_ws();
    if parser.pos < parser.bytes.len() {
        return Err(LoaderError::InvalidBuildAttr {
            path: path.to_path_buf(),
            message: format!(
                "unexpected token '{}' in @if(...) attribute",
                &expr_src[parser.pos..]
            ),
            span: None,
        });
    }
    Ok(expr)
}

/// Evaluates a parsed [`BuildExpr`] against a tag predicate.
pub fn eval_build_expr(expr: &BuildExpr, tag_is_set: &dyn Fn(&str) -> bool) -> bool {
    match expr {
        BuildExpr::Tag(name) => tag_is_set(name),
        BuildExpr::Not(inner) => !eval_build_expr(inner, tag_is_set),
        BuildExpr::And(lhs, rhs) => {
            eval_build_expr(lhs, tag_is_set) && eval_build_expr(rhs, tag_is_set)
        }
        BuildExpr::Or(lhs, rhs) => {
            eval_build_expr(lhs, tag_is_set) || eval_build_expr(rhs, tag_is_set)
        }
    }
}

struct BuildExprParser<'a> {
    path: &'a Path,
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl BuildExprParser<'_> {
    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if b.is_ascii_whitespace() {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn parse_or(&mut self) -> Result<BuildExpr, LoaderError> {
        let mut lhs = self.parse_and()?;
        loop {
            self.skip_ws();
            if self.bytes.get(self.pos..self.pos + 2) == Some(b"||") {
                self.pos += 2;
                let rhs = self.parse_and()?;
                lhs = BuildExpr::Or(Box::new(lhs), Box::new(rhs));
            } else {
                break;
            }
        }
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<BuildExpr, LoaderError> {
        let mut lhs = self.parse_unary()?;
        loop {
            self.skip_ws();
            if self.bytes.get(self.pos..self.pos + 2) == Some(b"&&") {
                self.pos += 2;
                let rhs = self.parse_unary()?;
                lhs = BuildExpr::And(Box::new(lhs), Box::new(rhs));
            } else {
                break;
            }
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<BuildExpr, LoaderError> {
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b'!') {
            self.pos += 1;
            let inner = self.parse_unary()?;
            return Ok(BuildExpr::Not(Box::new(inner)));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<BuildExpr, LoaderError> {
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b'(') {
            self.pos += 1;
            let inner = self.parse_or()?;
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b')') {
                return Err(LoaderError::InvalidBuildAttr {
                    path: self.path.to_path_buf(),
                    message: "unclosed '(' in @if(...) expression".to_owned(),
                    span: None,
                });
            }
            self.pos += 1;
            return Ok(inner);
        }

        let start = self.pos;
        let rest = &self.src[self.pos..];
        let mut end = 0usize;
        for (idx, ch) in rest.char_indices() {
            if idx == 0 {
                if !is_ident_start(ch) {
                    break;
                }
                end = ch.len_utf8();
            } else if is_ident_continue(ch) {
                end = idx + ch.len_utf8();
            } else {
                break;
            }
        }
        if end == 0 {
            return Err(LoaderError::InvalidBuildAttr {
                path: self.path.to_path_buf(),
                message: format!("invalid token in @if(...) near '{}'", rest),
                span: None,
            });
        }
        let ident = &self.src[start..start + end];
        if !is_valid_cue_package_ident(ident) {
            return Err(LoaderError::InvalidBuildAttr {
                path: self.path.to_path_buf(),
                message: format!("invalid tag identifier '{ident}' in @if(...)"),
                span: None,
            });
        }
        self.pos += end;
        Ok(BuildExpr::Tag(ident.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_headers_with_attributes_comments_and_grouped_imports() {
        let src = r#"
// Header comment
@extern(embed)
@if(linux && (!staging || override))

package cuenv

import (
    "list"
    // alias import
    c "github.com/cuenv/cuenv/contrib/contributors"
    tf "registry.terraform.io/cloudflare/cloudflare:cloudflare_provider"
)

#Base: {
    package: "not a package decl"
    import: "not an import decl"
}
"#;
        let h = FastHeaderScanner
            .scan_header(Path::new("env.cue"), src)
            .unwrap();
        assert_eq!(h.package.as_deref(), Some("cuenv"));
        let expected_start = u32::try_from(src.find("@if(").unwrap()).unwrap_or(u32::MAX);
        let expected_end = expected_start
            + u32::try_from("@if(linux && (!staging || override))".len()).unwrap_or(u32::MAX);
        assert_eq!(
            h.build_attr,
            Some(BuildAttr::If {
                expr_src: "linux && (!staging || override)".to_owned(),
                byte_range: (expected_start, expected_end),
            })
        );
        assert_eq!(h.imports.len(), 3);
        assert_eq!(h.imports[0].alias, None);
        assert_eq!(h.imports[0].raw_path, "list");
        assert_eq!(h.imports[1].alias.as_deref(), Some("c"));
        assert_eq!(
            h.imports[1].raw_path,
            "github.com/cuenv/cuenv/contrib/contributors"
        );
        assert_eq!(h.imports[2].alias.as_deref(), Some("tf"));
        assert_eq!(
            h.imports[2].parsed.qualifier.as_deref(),
            Some("cloudflare_provider")
        );
    }

    #[test]
    fn ignores_if_after_package_and_rejects_multiple_if() {
        let after_pkg = "package demo\n\n@if(foo)\na: 1\n";
        let h = FastHeaderScanner
            .scan_header(Path::new("a.cue"), after_pkg)
            .unwrap();
        assert_eq!(h.package.as_deref(), Some("demo"));
        assert_eq!(h.build_attr, None);

        let multi_if = "@if(a)\n@if(b)\npackage demo\n";
        assert!(matches!(
            FastHeaderScanner.scan_header(Path::new("b.cue"), multi_if),
            Err(LoaderError::InvalidBuildAttr { .. })
        ));
    }

    #[test]
    fn parses_and_evaluates_build_expressions() {
        let expr = parse_build_expr(Path::new("a.cue"), "prod || (!staging && eu_west)").unwrap();
        assert!(eval_build_expr(&expr, &|t| t == "prod"));
        assert!(eval_build_expr(&expr, &|t| t == "eu_west"));
        assert!(!eval_build_expr(&expr, &|t| t == "staging" || t == "eu_west"));
        assert!(!eval_build_expr(&expr, &|_| false));

        assert!(parse_build_expr(Path::new("a.cue"), "foo + bar").is_err());
    }

    #[test]
    fn handles_field_named_package_without_package_clause() {
        let src = "package: \"foo\"\nimport: 1\n";
        let h = FastHeaderScanner
            .scan_header(Path::new("data.cue"), src)
            .unwrap();
        assert_eq!(h.package, None);
        assert_eq!(h.imports, [] as [ScannedImport; 0]);
    }
}

#[cfg(test)]
mod cursor_tests {
    use super::*;

    #[test]
    fn import_string_preserves_byte_range_and_single_line_restriction() {
        let input = r##"// é
#"x/é\#u0061\#142"#"##;
        let mut scanner = Scanner::new(Path::new("test.cue"), input);
        scanner.cursor.skip_trivia(Separators::No);
        let (decoded, (start, end)) = scanner.scan_string_lit().unwrap();
        assert_eq!(decoded, "x/éab");
        assert_eq!(
            &input[start as usize..end as usize],
            &input[input.find('#').unwrap()..]
        );
        assert!(
            Scanner::new(Path::new("test.cue"), "\"a\nb\"")
                .scan_string_lit()
                .is_err()
        );
    }
}
