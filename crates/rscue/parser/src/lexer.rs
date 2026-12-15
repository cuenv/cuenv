//! High-performance zero-copy CUE lexer and token stream traits.
//!
//! Uses 256-byte ASCII lookup tables, SIMD [`memchr`] scanning for comments and
//! string bodies, zero-copy `&'src str` slices, CUE auto-comma insertion, and a
//! quote stack for arbitrarily nested string/bytes interpolations.

use memchr::{memchr, memchr3};
use rscue_core::{DiagnosticSink, FileId, Span};

use crate::token::{Token, TokenFlags, TokenKind, TokenNewArgs, lookup_keyword};

/// ASCII lookup table for identifier start bytes (`a-z`, `A-Z`, `$`).
/// Note: `_` and `#` are handled specially for `_|_`, `_#`, `#Def`, and `#"..."#`.
static ASCII_IDENT_START: [bool; 256] = {
    let mut t = [false; 256];
    let mut b = b'a';
    while b <= b'z' {
        t[b as usize] = true;
        b += 1;
    }
    b = b'A';
    while b <= b'Z' {
        t[b as usize] = true;
        b += 1;
    }
    t[b'$' as usize] = true;
    t
};

/// ASCII lookup table for identifier continuation bytes (`a-z`, `A-Z`, `0-9`, `_`, `$`).
static ASCII_IDENT_CONT: [bool; 256] = {
    let mut t = ASCII_IDENT_START;
    let mut b = b'0';
    while b <= b'9' {
        t[b as usize] = true;
        b += 1;
    }
    t[b'_' as usize] = true;
    t
};

/// Unicode General Category `Nd` (Decimal_Number) code point ranges (`>= 0x80`).
static UNICODE_ND_RANGES: [(u32, u32); 63] = [
    (0x0660, 0x0669),
    (0x06f0, 0x06f9),
    (0x07c0, 0x07c9),
    (0x0966, 0x096f),
    (0x09e6, 0x09ef),
    (0x0a66, 0x0a6f),
    (0x0ae6, 0x0aef),
    (0x0b66, 0x0b6f),
    (0x0be6, 0x0bef),
    (0x0c66, 0x0c6f),
    (0x0ce6, 0x0cef),
    (0x0d66, 0x0d6f),
    (0x0de6, 0x0def),
    (0x0e50, 0x0e59),
    (0x0ed0, 0x0ed9),
    (0x0f20, 0x0f29),
    (0x1040, 0x1049),
    (0x1090, 0x1099),
    (0x17e0, 0x17e9),
    (0x1810, 0x1819),
    (0x1946, 0x194f),
    (0x19d0, 0x19d9),
    (0x1a80, 0x1a89),
    (0x1a90, 0x1a99),
    (0x1b50, 0x1b59),
    (0x1bb0, 0x1bb9),
    (0x1c40, 0x1c49),
    (0x1c50, 0x1c59),
    (0xa620, 0xa629),
    (0xa8d0, 0xa8d9),
    (0xa900, 0xa909),
    (0xa9d0, 0xa9d9),
    (0xa9f0, 0xa9f9),
    (0xaa50, 0xaa59),
    (0xabf0, 0xabf9),
    (0xff10, 0xff19),
    (0x104a0, 0x104a9),
    (0x10d30, 0x10d39),
    (0x11066, 0x1106f),
    (0x110f0, 0x110f9),
    (0x11136, 0x1113f),
    (0x111d0, 0x111d9),
    (0x112f0, 0x112f9),
    (0x11450, 0x11459),
    (0x114d0, 0x114d9),
    (0x11650, 0x11659),
    (0x116c0, 0x116c9),
    (0x11730, 0x11739),
    (0x118e0, 0x118e9),
    (0x11950, 0x11959),
    (0x11c50, 0x11c59),
    (0x11d50, 0x11d59),
    (0x11da0, 0x11da9),
    (0x11f50, 0x11f59),
    (0x16a60, 0x16a69),
    (0x16ac0, 0x16ac9),
    (0x16b50, 0x16b59),
    (0x1d7ce, 0x1d7ff),
    (0x1e140, 0x1e149),
    (0x1e2f0, 0x1e2f9),
    (0x1e4f0, 0x1e4f9),
    (0x1e950, 0x1e959),
    (0x1fbf0, 0x1fbf9),
];

#[inline]
fn is_unicode_digit(ch: char) -> bool {
    let cp = ch as u32;
    if cp < 0x80 {
        return ch.is_ascii_digit();
    }
    UNICODE_ND_RANGES
        .binary_search_by(|&(lo, hi)| {
            if cp < lo {
                std::cmp::Ordering::Greater
            } else if cp > hi {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

#[inline]
fn is_unicode_letter(ch: char) -> bool {
    if ch.is_ascii() {
        ASCII_IDENT_START[ch as usize]
    } else {
        ch.is_alphabetic()
    }
}

#[inline]
fn is_unicode_ident_cont(ch: char) -> bool {
    if ch.is_ascii() {
        ASCII_IDENT_CONT[ch as usize]
    } else {
        ch.is_alphabetic() || is_unicode_digit(ch)
    }
}

#[inline]
fn digit_val(b: u8) -> u8 {
    match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        b'A'..=b'F' => b - b'A' + 10,
        _ => 0xff,
    }
}

/// Core lexical scanning trait supporting static dispatch on hot parser paths.
pub trait Lexer<'src> {
    /// Scans and returns the next [`Token`] from the input stream.
    fn next_token<D: DiagnosticSink>(&mut self, diags: &mut D) -> Token<'src>;

    /// Resumes scanning the enclosing string or bytes literal immediately after an
    /// interpolation's closing `)` token was consumed.
    fn resume_interpolation<D: DiagnosticSink>(&mut self, diags: &mut D) -> Token<'src>;

    /// Returns the full underlying source text.
    fn source(&self) -> &'src str;

    /// Returns the [`FileId`] of the source being scanned.
    fn file_id(&self) -> FileId;

    /// Returns the current byte offset within the source text.
    fn offset(&self) -> usize;

    /// Returns `true` if a `float_lit` or `si_lit` is permitted after the previously scanned token.
    fn allows_float_or_si(&self) -> bool;
}

/// Lookahead token stream interface driving the CUE parser.
pub trait TokenStream<'src> {
    /// Returns the current token without advancing.
    fn current(&self) -> Token<'src>;

    /// Peeks one non-comment token ahead without advancing [`Self::current`].
    fn peek<D: DiagnosticSink>(&mut self, diags: &mut D) -> Token<'src>;

    /// Consumes the current token and advances to the next non-comment token.
    fn bump<D: DiagnosticSink>(&mut self, diags: &mut D) -> Token<'src>;

    /// Resumes string/bytes literal scanning immediately after consuming the `)` that
    /// closes an interpolation expression, advancing [`Self::current`] to the next
    /// [`TokenKind::Interpolation`], [`TokenKind::String`], or [`TokenKind::Bytes`].
    fn resume_interpolation<D: DiagnosticSink>(&mut self, diags: &mut D) -> Token<'src>;

    /// Returns the underlying source text.
    fn source(&self) -> &'src str;

    /// Returns the [`FileId`] of the source being parsed.
    fn file_id(&self) -> FileId;

    /// Drains all collected comment tokens scanned so far.
    fn take_comments(&mut self) -> Vec<Token<'src>>;
}

/// Configuration flags for [`CueLexer`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct LexerConfig {
    /// Whether `// ...` comments are emitted as [`TokenKind::Comment`] tokens.
    pub scan_comments: bool,
    /// Whether automatic commas are inserted at EOL/EOF per the CUE spec.
    pub insert_commas: bool,
}

impl Default for LexerConfig {
    #[inline]
    fn default() -> Self {
        Self {
            scan_comments: false,
            insert_commas: true,
        }
    }
}

#[derive(Copy, Clone, Debug)]
struct QuoteState<'src> {
    quote_char: u8,
    num_quotes: u8,
    num_hashes: usize,
    start_offset: usize,
    min_line_ws: Option<&'src str>,
    flags: TokenFlags,
}

/// High-performance zero-copy lexer for the CUE language.
pub struct CueLexer<'src> {
    file_id: FileId,
    src: &'src str,
    bytes: &'src [u8],
    pos: usize,
    config: LexerConfig,
    insert_eol: bool,
    allow_float_or_si: bool,
    quote_stack: Vec<QuoteState<'src>>,
}

struct CueLexerEmitTokenArgs {
    kind: TokenKind,
    start: usize,
    end: usize,
    flags: TokenFlags,
}

struct CueLexerScanStringOpenArgs<'a0, D: DiagnosticSink> {
    start: usize,
    quote_char: u8,
    num_hashes: usize,
    diags: &'a0 mut D,
}

struct CueLexerScanEscapeDigitsArgs<'a0, D: DiagnosticSink> {
    esc_pos: usize,
    count: usize,
    radix: u8,
    max_val: u32,
    _is_unicode: bool,
    diags: &'a0 mut D,
}

struct CueLexerScanStringBodyArgs<'a0, 'src, D: DiagnosticSink> {
    start: usize,
    state: QuoteState<'src>,
    continuation: bool,
    diags: &'a0 mut D,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SeenDot {
    Yes,
    No,
}

impl<'src> CueLexer<'src> {
    /// Creates a new [`CueLexer`] with default configuration (`scan_comments = false`, `insert_commas = true`).
    #[must_use]
    pub fn new(file_id: FileId, src: &'src str) -> Self {
        Self::with_config(file_id, src, LexerConfig::default())
    }

    /// Creates a new [`CueLexer`] with explicit [`LexerConfig`].
    #[must_use]
    pub fn with_config(file_id: FileId, src: &'src str, config: LexerConfig) -> Self {
        let pos = if src.starts_with('\u{FEFF}') { 3 } else { 0 };
        Self {
            file_id,
            src,
            bytes: src.as_bytes(),
            pos,
            config,
            insert_eol: false,
            allow_float_or_si: true,
            quote_stack: Vec::new(),
        }
    }

    #[inline]
    fn span(&self, start: usize, end: usize) -> Span {
        Span::new(
            self.file_id,
            u32::try_from(start).unwrap_or(u32::MAX),
            u32::try_from(end).unwrap_or(u32::MAX),
        )
    }

    #[inline]
    fn emit_token(
        &mut self,
        CueLexerEmitTokenArgs {
            kind,
            start,
            end,
            flags,
        }: CueLexerEmitTokenArgs,
    ) -> Token<'src> {
        if self.config.insert_commas {
            self.insert_eol = kind.triggers_comma();
        }
        self.allow_float_or_si = !kind.disallows_float_or_si();
        Token::new(TokenNewArgs {
            kind,
            slice: &self.src[start..end],
            span: self.span(start, end),
            flags,
        })
    }

    #[inline]
    fn emit_elided_comma(&mut self, at: usize) -> Token<'src> {
        self.insert_eol = false;
        self.allow_float_or_si = true;
        Token::new(TokenNewArgs {
            kind: TokenKind::Comma,
            slice: "",
            span: self.span(at, at),
            flags: TokenFlags::ELIDED_COMMA,
        })
    }

    /// Skips horizontal whitespace and newlines. If an automatic comma should be inserted
    /// before a newline/EOF (and is not suppressed by a following `,` or `:`), returns
    /// `Some(elided_comma_token)`.
    fn skip_whitespace(&mut self) -> Option<Token<'src>> {
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b' ' | b'\t' | b'\r' => {
                    self.pos += 1;
                }
                b'\n' => {
                    let nl_pos = self.pos;
                    self.pos += 1;
                    if self.insert_eol {
                        self.insert_eol = false;
                        // Skip additional whitespace/newlines to check whether `,` or `:` follows.
                        while self.pos < self.bytes.len()
                            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n')
                        {
                            self.pos += 1;
                        }
                        if self.pos < self.bytes.len()
                            && matches!(self.bytes[self.pos], b',' | b':')
                        {
                            return None;
                        }
                        return Some(self.emit_elided_comma(nl_pos));
                    }
                }
                _ => break,
            }
        }
        None
    }

    #[expect(
        clippy::unwrap_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn scan_ascii_or_unicode_ident(&mut self, start: usize) -> usize {
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b < 0x80 {
                if ASCII_IDENT_CONT[b as usize] {
                    self.pos += 1;
                } else {
                    break;
                }
            } else {
                let ch = self.src[self.pos..].chars().next().unwrap();
                if is_unicode_ident_cont(ch) {
                    self.pos += ch.len_utf8();
                } else {
                    break;
                }
            }
        }
        start
    }

    #[expect(
        clippy::unwrap_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn scan_underscore<D: DiagnosticSink>(&mut self, start: usize, diags: &mut D) -> Token<'src> {
        // Check bottom `_|_`
        if self.bytes.get(start + 1) == Some(&b'|') && self.bytes.get(start + 2) == Some(&b'_') {
            self.pos = start + 3;
            return self.emit_token(CueLexerEmitTokenArgs {
                kind: TokenKind::Bottom,
                start,
                end: self.pos,
                flags: TokenFlags::NONE,
            });
        }
        if self.bytes.get(start + 1) == Some(&b'|') {
            self.pos = start + 2;
            diags.error(
                self.span(start, self.pos),
                "illegal token '_|'; expected '_'",
            );
            return Token::new(TokenNewArgs {
                kind: TokenKind::Illegal,
                slice: &self.src[start..self.pos],
                span: self.span(start, self.pos),
                flags: TokenFlags::NONE,
            });
        }

        self.pos = start + 1;
        let has_second_underscore = self.bytes.get(self.pos) == Some(&b'_');
        if self.bytes.get(self.pos) == Some(&b'#') {
            self.pos += 1;
            if self.pos < self.bytes.len() {
                let next_b = self.bytes[self.pos];
                if next_b.is_ascii_digit()
                    || (next_b >= 0x80
                        && is_unicode_digit(self.src[self.pos..].chars().next().unwrap()))
                {
                    return self.emit_token(CueLexerEmitTokenArgs {
                        kind: TokenKind::Ident,
                        start,
                        end: self.pos,
                        flags: TokenFlags::NONE,
                    });
                }
            }
        }
        self.scan_ascii_or_unicode_ident(start);
        let slice = &self.src[start..self.pos];
        if has_second_underscore && slice == "__" && self.bytes.get(self.pos) == Some(&b'#') {
            self.pos += 1;
            self.scan_ascii_or_unicode_ident(start);
            let bad = &self.src[start..self.pos];
            diags.error(self.span(start, self.pos), format!("illegal token {bad:?}"));
            return Token::new(TokenNewArgs {
                kind: TokenKind::Illegal,
                slice: bad,
                span: self.span(start, self.pos),
                flags: TokenFlags::NONE,
            });
        }
        self.emit_token(CueLexerEmitTokenArgs {
            kind: TokenKind::Ident,
            start,
            end: self.pos,
            flags: TokenFlags::NONE,
        })
    }

    #[expect(
        clippy::unwrap_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn scan_hash<D: DiagnosticSink>(&mut self, start: usize, diags: &mut D) -> Token<'src> {
        let mut n_hash = 0usize;
        while self.pos < self.bytes.len() && self.bytes[self.pos] == b'#' {
            n_hash += 1;
            self.pos += 1;
        }
        if self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b'"' | b'\'') {
            let q = self.bytes[self.pos];
            self.pos += 1;
            return self.scan_string_open(CueLexerScanStringOpenArgs {
                start,
                quote_char: q,
                num_hashes: n_hash,
                diags,
            });
        }
        if n_hash == 1 {
            if self.pos < self.bytes.len() {
                let b = self.bytes[self.pos];
                if !(b.is_ascii_digit()
                    || (b >= 0x80
                        && is_unicode_digit(self.src[self.pos..].chars().next().unwrap())))
                {
                    self.scan_ascii_or_unicode_ident(start);
                }
            }
            return self.emit_token(CueLexerEmitTokenArgs {
                kind: TokenKind::Ident,
                start,
                end: self.pos,
                flags: TokenFlags::NONE,
            });
        }

        // Multiple '#' not followed by quotes (e.g. `##`)
        self.scan_ascii_or_unicode_ident(start);
        diags.error(
            self.span(start, self.pos),
            format!("illegal token {:?}", &self.src[start..self.pos]),
        );
        Token::new(TokenNewArgs {
            kind: TokenKind::Illegal,
            slice: &self.src[start..self.pos],
            span: self.span(start, self.pos),
            flags: TokenFlags::NONE,
        })
    }

    fn scan_mantissa<D: DiagnosticSink>(&mut self, radix: u8, diags: &mut D) -> bool {
        let mut has_digits = false;
        let mut last_was_underscore = false;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'_' {
                if !has_digits || last_was_underscore {
                    diags.error(self.span(self.pos, self.pos + 1), "illegal '_' in number");
                }
                last_was_underscore = true;
                self.pos += 1;
            } else if digit_val(b) < radix {
                has_digits = true;
                last_was_underscore = false;
                self.pos += 1;
            } else {
                break;
            }
        }
        if last_was_underscore {
            diags.error(self.span(self.pos - 1, self.pos), "illegal '_' in number");
        }
        has_digits
    }

    #[inline]
    fn try_scan_si_multiplier(&mut self) -> bool {
        if self.pos >= self.bytes.len() {
            return false;
        }
        if matches!(self.bytes[self.pos], b'K' | b'M' | b'G' | b'T' | b'P') {
            self.pos += 1;
            if self.pos < self.bytes.len() && self.bytes[self.pos] == b'i' {
                self.pos += 1;
            }
            true
        } else {
            false
        }
    }

    fn scan_number<D: DiagnosticSink>(
        &mut self,
        start: usize,
        seen_dot: SeenDot,
        diags: &mut D,
    ) -> Token<'src> {
        let seen_dot = matches!(seen_dot, SeenDot::Yes);
        let allow_float_or_si = self.allow_float_or_si;

        if seen_dot {
            // `start` was at `.`, `self.pos` is at first digit after `.`
            self.scan_mantissa(10, diags);
            if self.try_scan_si_multiplier() {
                return self.emit_token(CueLexerEmitTokenArgs {
                    kind: TokenKind::Int,
                    start,
                    end: self.pos,
                    flags: TokenFlags::NONE,
                });
            }
            self.scan_exponent(diags);
            return self.emit_token(CueLexerEmitTokenArgs {
                kind: TokenKind::Float,
                start,
                end: self.pos,
                flags: TokenFlags::NONE,
            });
        }

        if self.bytes[start] == b'0' {
            self.pos = start + 1;
            if self.pos < self.bytes.len() {
                match self.bytes[self.pos] {
                    b'x' | b'X' => {
                        self.pos += 1;
                        if !self.scan_mantissa(16, diags) {
                            diags.error(self.span(start, self.pos), "illegal hexadecimal number");
                        }
                        return self.emit_token(CueLexerEmitTokenArgs {
                            kind: TokenKind::Int,
                            start,
                            end: self.pos,
                            flags: TokenFlags::NONE,
                        });
                    }
                    b'b' => {
                        self.pos += 1;
                        if !self.scan_mantissa(2, diags) {
                            diags.error(self.span(start, self.pos), "illegal binary number");
                        }
                        return self.emit_token(CueLexerEmitTokenArgs {
                            kind: TokenKind::Int,
                            start,
                            end: self.pos,
                            flags: TokenFlags::NONE,
                        });
                    }
                    b'o' => {
                        self.pos += 1;
                        if !self.scan_mantissa(8, diags) {
                            diags.error(self.span(start, self.pos), "illegal octal number");
                        }
                        return self.emit_token(CueLexerEmitTokenArgs {
                            kind: TokenKind::Int,
                            start,
                            end: self.pos,
                            flags: TokenFlags::NONE,
                        });
                    }
                    _ => {}
                }
            }

            let mut seen_extra_digits = false;
            if self.pos < self.bytes.len()
                && (self.bytes[self.pos].is_ascii_digit() || self.bytes[self.pos] == b'_')
            {
                seen_extra_digits = true;
                self.scan_mantissa(10, diags);
            }

            let is_range_dot = self.pos + 1 < self.bytes.len()
                && self.bytes[self.pos] == b'.'
                && self.bytes[self.pos + 1] == b'.';
            if is_range_dot {
                if seen_extra_digits {
                    diags.error(self.span(start, self.pos), "illegal integer number");
                }
                return self.emit_token(CueLexerEmitTokenArgs {
                    kind: TokenKind::Int,
                    start,
                    end: self.pos,
                    flags: TokenFlags::NONE,
                });
            }

            let next_is_frac_or_exp =
                self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b'.' | b'e' | b'E');
            if allow_float_or_si && next_is_frac_or_exp {
                return self.scan_number_fraction_and_suffix(start, diags);
            }
            if seen_extra_digits {
                diags.error(self.span(start, self.pos), "illegal integer number");
            } else if allow_float_or_si && self.try_scan_si_multiplier() {
                return self.emit_token(CueLexerEmitTokenArgs {
                    kind: TokenKind::Int,
                    start,
                    end: self.pos,
                    flags: TokenFlags::NONE,
                });
            }
            return self.emit_token(CueLexerEmitTokenArgs {
                kind: TokenKind::Int,
                start,
                end: self.pos,
                flags: TokenFlags::NONE,
            });
        }

        // Non-zero decimal integer / float / si_lit
        self.pos = start;
        self.scan_mantissa(10, diags);

        if !allow_float_or_si {
            return self.emit_token(CueLexerEmitTokenArgs {
                kind: TokenKind::Int,
                start,
                end: self.pos,
                flags: TokenFlags::NONE,
            });
        }

        self.scan_number_fraction_and_suffix(start, diags)
    }

    fn scan_number_fraction_and_suffix<D: DiagnosticSink>(
        &mut self,
        start: usize,
        diags: &mut D,
    ) -> Token<'src> {
        let mut kind = TokenKind::Int;
        let mut saw_dot = false;
        let saw_frac_digits = if self.pos < self.bytes.len() && self.bytes[self.pos] == b'.' {
            if self.pos + 1 < self.bytes.len() && self.bytes[self.pos + 1] == b'.' {
                // Part of `..` / `...` (e.g. `1...`).
                return self.emit_token(CueLexerEmitTokenArgs {
                    kind: TokenKind::Int,
                    start,
                    end: self.pos,
                    flags: TokenFlags::NONE,
                });
            }
            saw_dot = true;
            kind = TokenKind::Float;
            self.pos += 1;
            self.scan_mantissa(10, diags)
        } else {
            false
        };

        if (!saw_dot || saw_frac_digits) && self.try_scan_si_multiplier() {
            return self.emit_token(CueLexerEmitTokenArgs {
                kind: TokenKind::Int,
                start,
                end: self.pos,
                flags: TokenFlags::NONE,
            });
        }

        if self.scan_exponent(diags) {
            kind = TokenKind::Float;
        }

        self.emit_token(CueLexerEmitTokenArgs {
            kind,
            start,
            end: self.pos,
            flags: TokenFlags::NONE,
        })
    }

    fn scan_exponent<D: DiagnosticSink>(&mut self, diags: &mut D) -> bool {
        if self.pos >= self.bytes.len() || !matches!(self.bytes[self.pos], b'e' | b'E') {
            return false;
        }
        self.pos += 1;
        if self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b'+' | b'-') {
            self.pos += 1;
        }
        if self.pos >= self.bytes.len() || !self.bytes[self.pos].is_ascii_digit() {
            diags.error(
                self.span(self.pos.saturating_sub(1), self.pos),
                "illegal exponent in number",
            );
            return true;
        }
        self.scan_mantissa(10, diags);
        true
    }

    fn scan_string_open<D: DiagnosticSink>(
        &mut self,
        CueLexerScanStringOpenArgs {
            start,
            quote_char,
            num_hashes,
            diags,
        }: CueLexerScanStringOpenArgs<'_, D>,
    ) -> Token<'src> {
        let mut flags = if quote_char == b'\'' {
            TokenFlags::BYTES
        } else {
            TokenFlags::NONE
        };
        if num_hashes > 0 {
            flags = flags.with(TokenFlags::HASH_DELIM);
        }

        let mut quote_count = 1usize;
        while quote_count < 3 && self.pos < self.bytes.len() && self.bytes[self.pos] == quote_char {
            quote_count += 1;
            self.pos += 1;
        }

        let num_quotes = match quote_count {
            1 => 1u8,
            2 => {
                // `""` or `#""#` (empty string) or `#""hello""#` (single quote inside hashes)
                if self.has_hashes_at(self.pos, num_hashes) {
                    self.pos += num_hashes;
                    return self.emit_string_or_bytes(start, self.pos, flags);
                }
                // Rewind second quote so body scan starts right after first quote.
                self.pos -= 1;
                1u8
            }
            3 => {
                // `#"""#` / `##"""##`: single-line string containing one quote character
                if num_hashes > 0 && self.has_hashes_at(self.pos, num_hashes) {
                    self.pos += num_hashes;
                    return self.emit_string_or_bytes(start, self.pos, flags);
                }
                flags = flags.with(TokenFlags::MULTILINE);
                if self.pos < self.bytes.len() && self.bytes[self.pos] == b'\n' {
                    self.pos += 1;
                } else if self.pos + 1 < self.bytes.len()
                    && self.bytes[self.pos] == b'\r'
                    && self.bytes[self.pos + 1] == b'\n'
                {
                    flags = flags.with(TokenFlags::HAS_CR);
                    self.pos += 2;
                } else {
                    diags.error(
                        self.span(start, self.pos),
                        format!(
                            "expected newline after multiline quote {}",
                            &self.src[start..self.pos]
                        ),
                    );
                    return self.emit_string_or_bytes(start, self.pos, flags);
                }
                3u8
            }
            _ => unreachable!(),
        };

        let state = QuoteState {
            quote_char,
            num_quotes,
            num_hashes,
            start_offset: start,
            min_line_ws: None,
            flags,
        };
        self.scan_string_body(CueLexerScanStringBodyArgs {
            start,
            state,
            continuation: false,
            diags,
        })
    }

    #[inline]
    fn has_hashes_at(&self, pos: usize, num_hashes: usize) -> bool {
        if pos + num_hashes > self.bytes.len() {
            return false;
        }
        self.bytes[pos..pos + num_hashes].iter().all(|&b| b == b'#')
    }

    #[inline]
    fn emit_string_or_bytes(&mut self, start: usize, end: usize, flags: TokenFlags) -> Token<'src> {
        let kind = if flags.contains(TokenFlags::BYTES) {
            TokenKind::Bytes
        } else {
            TokenKind::String
        };
        self.emit_token(CueLexerEmitTokenArgs {
            kind,
            start,
            end,
            flags,
        })
    }

    fn scan_escape<D: DiagnosticSink>(
        &mut self,
        state: &mut QuoteState<'src>,
        diags: &mut D,
    ) -> EscapeOutcome {
        // `\` has been consumed, and `state.num_hashes` `#`s have already been matched & consumed.
        if state.num_quotes == 3 {
            if self.pos < self.bytes.len() && self.bytes[self.pos] == b'\n' {
                self.pos += 1;
                return EscapeOutcome::EscapedNewline;
            }
            if self.pos + 1 < self.bytes.len()
                && self.bytes[self.pos] == b'\r'
                && self.bytes[self.pos + 1] == b'\n'
            {
                state.flags = state.flags.with(TokenFlags::HAS_CR);
                self.pos += 2;
                return EscapeOutcome::EscapedNewline;
            }
        }

        if self.pos >= self.bytes.len() {
            diags.error(
                self.span(self.pos, self.pos),
                "escape sequence not terminated",
            );
            return EscapeOutcome::Invalid;
        }

        let esc_pos = self.pos;
        let esc = self.bytes[self.pos];
        match esc {
            b'(' => {
                self.pos += 1;
                EscapeOutcome::Interpolation
            }
            b'a' | b'b' | b'f' | b'n' | b'r' | b't' | b'v' | b'\\' | b'/' => {
                self.pos += 1;
                EscapeOutcome::Ok
            }
            b'\'' | b'"' => {
                if esc != state.quote_char {
                    diags.error(self.span(esc_pos, esc_pos + 1), "unknown escape sequence");
                    return EscapeOutcome::Invalid;
                }
                self.pos += 1;
                EscapeOutcome::Ok
            }
            b'0'..=b'7' => {
                if state.quote_char == b'"' {
                    diags.error(
                        self.span(esc_pos, esc_pos + 1),
                        "octal escape not allowed in string literal",
                    );
                    return EscapeOutcome::Invalid;
                }
                self.scan_escape_digits(CueLexerScanEscapeDigitsArgs {
                    esc_pos,
                    count: 3,
                    radix: 8,
                    max_val: 255,
                    _is_unicode: false,
                    diags,
                })
            }
            b'x' => {
                if state.quote_char == b'"' {
                    diags.error(
                        self.span(esc_pos, esc_pos + 1),
                        "hexadecimal escape not allowed in string literal",
                    );
                    return EscapeOutcome::Invalid;
                }
                self.pos += 1;
                self.scan_escape_digits(CueLexerScanEscapeDigitsArgs {
                    esc_pos,
                    count: 2,
                    radix: 16,
                    max_val: 255,
                    _is_unicode: false,
                    diags,
                })
            }
            b'u' => {
                self.pos += 1;
                self.scan_escape_digits(CueLexerScanEscapeDigitsArgs {
                    esc_pos,
                    count: 4,
                    radix: 16,
                    max_val: 0x10_ffff,
                    _is_unicode: true,
                    diags,
                })
            }
            b'U' => {
                self.pos += 1;
                self.scan_escape_digits(CueLexerScanEscapeDigitsArgs {
                    esc_pos,
                    count: 8,
                    radix: 16,
                    max_val: 0x10_ffff,
                    _is_unicode: true,
                    diags,
                })
            }
            _ => {
                diags.error(self.span(esc_pos, esc_pos + 1), "unknown escape sequence");
                EscapeOutcome::Invalid
            }
        }
    }

    fn scan_escape_digits<D: DiagnosticSink>(
        &mut self,
        CueLexerScanEscapeDigitsArgs {
            esc_pos,
            count,
            radix,
            max_val,
            _is_unicode,
            diags,
        }: CueLexerScanEscapeDigitsArgs<'_, D>,
    ) -> EscapeOutcome {
        let mut val = 0u32;
        for _ in 0..count {
            if self.pos >= self.bytes.len() {
                diags.error(
                    self.span(self.pos, self.pos),
                    "escape sequence not terminated",
                );
                return EscapeOutcome::Invalid;
            }
            let b = self.bytes[self.pos];
            let d = digit_val(b);
            if b == b'_' || d >= radix {
                let ch_len = if b < 0x80 {
                    1
                } else {
                    self.src[self.pos..]
                        .chars()
                        .next()
                        .map_or(1, |c| c.len_utf8())
                };
                diags.error(
                    self.span(self.pos, self.pos + ch_len),
                    "illegal character in escape sequence",
                );
                return EscapeOutcome::Invalid;
            }
            val = val * u32::from(radix) + u32::from(d);
            self.pos += 1;
        }
        if val > max_val {
            diags.error(
                self.span(esc_pos, self.pos),
                "escape sequence is invalid Unicode code point",
            );
            return EscapeOutcome::Invalid;
        }
        EscapeOutcome::Ok
    }

    #[expect(
        clippy::unwrap_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn scan_string_body<D: DiagnosticSink>(
        &mut self,
        CueLexerScanStringBodyArgs {
            start,
            mut state,
            continuation,
            diags,
        }: CueLexerScanStringBodyArgs<'_, 'src, D>,
    ) -> Token<'src> {
        if state.num_quotes == 1 {
            return self.scan_single_line_string(start, state, diags);
        }

        // Multiline string/bytes body
        let mut close_allowed = !continuation;
        let mut line_start = self.pos;

        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            match b {
                b'\r' => {
                    state.flags = state.flags.with(TokenFlags::HAS_CR);
                    self.pos += 1;
                    continue;
                }
                b'\0' => {
                    diags.error(self.span(self.pos, self.pos + 1), "illegal character NUL");
                    self.pos += 1;
                    close_allowed = false;
                    continue;
                }
                b' ' | b'\t' => {
                    self.pos += 1;
                    continue;
                }
                b'\n' => {
                    if close_allowed {
                        let ws = clean_line_ws(&self.src[line_start..self.pos]);
                        if !ws.is_empty() {
                            update_min_ws(&mut state.min_line_ws, ws);
                        }
                    }
                    self.pos += 1;
                    close_allowed = true;
                    line_start = self.pos;
                    continue;
                }
                _ => {}
            }

            if close_allowed {
                // Check closing delimiter `"""<hashes>` or `'''<hashes>`
                if self.pos + 3 + state.num_hashes <= self.bytes.len()
                    && self.bytes[self.pos] == state.quote_char
                    && self.bytes[self.pos + 1] == state.quote_char
                    && self.bytes[self.pos + 2] == state.quote_char
                    && self.has_hashes_at(self.pos + 3, state.num_hashes)
                {
                    let closing_ws = clean_line_ws(&self.src[line_start..self.pos]);
                    if let Some(min_ws) = state.min_line_ws
                        && !min_ws.starts_with(closing_ws)
                    {
                        diags.error(
                            self.span(state.start_offset, state.start_offset + 3),
                            format!(
                                "non-matching whitespace for multiline string (expected {closing_ws:?}, got {min_ws:?})"
                            ),
                        );
                    }
                    self.pos += 3 + state.num_hashes;
                    return self.emit_string_or_bytes(start, self.pos, state.flags);
                }

                // Non-empty line: record indentation prefix before checking escapes/content.
                let ws = clean_line_ws(&self.src[line_start..self.pos]);
                update_min_ws(&mut state.min_line_ws, ws);
                close_allowed = false;
            }

            if b == b'\\' {
                self.pos += 1;
                if self.has_hashes_at(self.pos, state.num_hashes) {
                    state.flags = state.flags.with(TokenFlags::HAS_ESCAPE);
                    self.pos += state.num_hashes;
                    match self.scan_escape(&mut state, diags) {
                        EscapeOutcome::Interpolation => {
                            self.quote_stack.push(state);
                            self.insert_eol = false;
                            self.allow_float_or_si = true;
                            return Token::new(TokenNewArgs {
                                kind: TokenKind::Interpolation,
                                slice: &self.src[start..self.pos],
                                span: self.span(start, self.pos),
                                flags: state.flags,
                            });
                        }
                        EscapeOutcome::EscapedNewline => {
                            close_allowed = true;
                            line_start = self.pos;
                        }
                        EscapeOutcome::Ok | EscapeOutcome::Invalid => {}
                    }
                }
            } else if b < 0x80 {
                // Advance quickly over plain ASCII on the current line until \, \n, \r, \0, or non-ASCII.
                self.pos += 1;
                if let Some(rel) = memchr3(b'\\', b'\n', b'\r', &self.bytes[self.pos..]) {
                    self.check_nul_and_bom(self.pos, self.pos + rel, diags);
                    self.pos += rel;
                } else {
                    self.check_nul_and_bom(self.pos, self.bytes.len(), diags);
                    self.pos = self.bytes.len();
                }
            } else {
                let ch = self.src[self.pos..].chars().next().unwrap();
                if ch == '\u{FEFF}' {
                    diags.error(self.span(self.pos, self.pos + 3), "illegal byte order mark");
                }
                self.pos += ch.len_utf8();
            }
        }

        diags.error(
            self.span(state.start_offset, self.pos),
            "string literal not terminated",
        );
        self.emit_string_or_bytes(start, self.pos, state.flags)
    }

    fn scan_single_line_string<D: DiagnosticSink>(
        &mut self,
        start: usize,
        mut state: QuoteState<'src>,
        diags: &mut D,
    ) -> Token<'src> {
        loop {
            let Some(rel) = memchr3(state.quote_char, b'\\', b'\n', &self.bytes[self.pos..]) else {
                self.check_nul_and_bom(self.pos, self.bytes.len(), diags);
                self.pos = self.bytes.len();
                diags.error(
                    self.span(state.start_offset, self.pos),
                    "string literal not terminated",
                );
                return self.emit_string_or_bytes(start, self.pos, state.flags);
            };
            let hit = self.pos + rel;
            self.check_nul_and_bom(self.pos, hit, diags);
            if memchr(b'\r', &self.bytes[self.pos..hit]).is_some() {
                state.flags = state.flags.with(TokenFlags::HAS_CR);
            }
            self.pos = hit;

            let b = self.bytes[hit];
            if b == b'\n' {
                diags.error(
                    self.span(state.start_offset, self.pos),
                    "string literal not terminated",
                );
                return self.emit_string_or_bytes(start, self.pos, state.flags);
            } else if b == state.quote_char {
                self.pos += 1;
                if self.has_hashes_at(self.pos, state.num_hashes) {
                    self.pos += state.num_hashes;
                    return self.emit_string_or_bytes(start, self.pos, state.flags);
                }
            } else {
                // `b == b'\\'`
                self.pos += 1;
                if self.has_hashes_at(self.pos, state.num_hashes) {
                    state.flags = state.flags.with(TokenFlags::HAS_ESCAPE);
                    self.pos += state.num_hashes;
                    if matches!(
                        self.scan_escape(&mut state, diags),
                        EscapeOutcome::Interpolation
                    ) {
                        self.quote_stack.push(state);
                        self.insert_eol = false;
                        self.allow_float_or_si = true;
                        return Token::new(TokenNewArgs {
                            kind: TokenKind::Interpolation,
                            slice: &self.src[start..self.pos],
                            span: self.span(start, self.pos),
                            flags: state.flags,
                        });
                    }
                }
            }
        }
    }

    #[inline]
    fn check_nul_and_bom<D: DiagnosticSink>(&self, from: usize, to: usize, diags: &mut D) {
        let slice = &self.bytes[from..to];
        if let Some(rel) = memchr(b'\0', slice) {
            let p = from + rel;
            diags.error(self.span(p, p + 1), "illegal character NUL");
        }
        // Check for UTF-8 BOM (0xEF 0xBB 0xBF) inside non-zero offset slices
        if memchr(0xef, slice).is_some()
            && let Some(rel) = self.src[from..to].find('\u{FEFF}')
        {
            let p = from + rel;
            diags.error(self.span(p, p + 3), "illegal byte order mark");
        }
    }

    fn scan_attribute<D: DiagnosticSink>(&mut self, start: usize, diags: &mut D) -> Token<'src> {
        self.pos = start + 1; // consume `@`
        self.scan_ascii_or_unicode_ident(start);

        // Allow optional horizontal spaces/tabs (not newlines) between `@name` and `(`
        while self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b' ' | b'\t') {
            self.pos += 1;
        }

        if self.pos >= self.bytes.len() || self.bytes[self.pos] != b'(' {
            diags.error(
                self.span(self.pos, self.pos),
                "invalid attribute: expected '('",
            );
            return self.emit_token(CueLexerEmitTokenArgs {
                kind: TokenKind::Attr,
                start,
                end: self.pos,
                flags: TokenFlags::NONE,
            });
        }

        self.pos += 1; // consume `(`

        // Temporarily disable comma insertion while scanning balanced attribute tokens
        let saved_config = self.config;
        let saved_insert_eol = self.insert_eol;
        let saved_allow_float = self.allow_float_or_si;
        self.config.insert_commas = false;
        self.config.scan_comments = false;
        self.insert_eol = false;

        let mut stack = vec![TokenKind::RParen];
        while let Some(&expected_close) = stack.last() {
            let tok = self.next_token(diags);
            match tok.kind {
                TokenKind::Eof => {
                    diags.error(
                        self.span(self.pos, self.pos),
                        format!("attribute missing '{expected_close}'"),
                    );
                    break;
                }
                TokenKind::Interpolation => {
                    diags.error(tok.span, "interpolation not allowed in attribute");
                    let _ = self.quote_stack.pop();
                    self.recover_paren_in_attr();
                    break;
                }
                TokenKind::LParen => stack.push(TokenKind::RParen),
                TokenKind::LBracket => stack.push(TokenKind::RBracket),
                TokenKind::LBrace => stack.push(TokenKind::RBrace),
                TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => {
                    if tok.kind == expected_close {
                        stack.pop();
                    } else {
                        diags.error(tok.span, format!("unexpected '{}'", tok.kind));
                    }
                }
                _ => {}
            }
        }

        self.config = saved_config;
        let _ = saved_insert_eol;
        let _ = saved_allow_float;

        self.emit_token(CueLexerEmitTokenArgs {
            kind: TokenKind::Attr,
            start,
            end: self.pos,
            flags: TokenFlags::NONE,
        })
    }

    fn recover_paren_in_attr(&mut self) {
        let mut open = 1usize;
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b'\n' => return,
                b'(' => open += 1,
                b')' => {
                    open -= 1;
                    self.pos += 1;
                    if open == 0 {
                        return;
                    }
                    continue;
                }
                _ => {}
            }
            self.pos += 1;
        }
    }
}

enum EscapeOutcome {
    Ok,
    Invalid,
    EscapedNewline,
    Interpolation,
}

#[inline]
fn clean_line_ws(raw: &str) -> &str {
    // Strip any carriage returns around horizontal spaces/tabs.
    raw.trim_matches('\r')
}

#[inline]
fn update_min_ws<'src>(min_ws: &mut Option<&'src str>, ws: &'src str) {
    match min_ws {
        None => *min_ws = Some(ws),
        Some(existing) => {
            let common = existing
                .bytes()
                .zip(ws.bytes())
                .take_while(|(a, b)| a == b)
                .count();
            *existing = &existing[..common];
        }
    }
}

impl<'src> Lexer<'src> for CueLexer<'src> {
    #[expect(
        clippy::unwrap_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn next_token<D: DiagnosticSink>(&mut self, diags: &mut D) -> Token<'src> {
        loop {
            if let Some(comma) = self.skip_whitespace() {
                return comma;
            }

            if self.pos >= self.bytes.len() {
                if self.insert_eol && self.config.insert_commas {
                    return self.emit_elided_comma(self.bytes.len());
                }
                return Token::new(TokenNewArgs {
                    kind: TokenKind::Eof,
                    slice: "",
                    span: self.span(self.bytes.len(), self.bytes.len()),
                    flags: TokenFlags::NONE,
                });
            }

            let start = self.pos;
            let b = self.bytes[start];

            match b {
                b'a'..=b'z' | b'A'..=b'Z' | b'$' => {
                    self.pos = start + 1;
                    self.scan_ascii_or_unicode_ident(start);
                    let slice = &self.src[start..self.pos];
                    let kind = lookup_keyword(slice);
                    return self.emit_token(CueLexerEmitTokenArgs {
                        kind,
                        start,
                        end: self.pos,
                        flags: TokenFlags::NONE,
                    });
                }
                b'0'..=b'9' => {
                    return self.scan_number(start, SeenDot::No, diags);
                }
                b'_' => {
                    return self.scan_underscore(start, diags);
                }
                b'#' => {
                    self.pos = start;
                    return self.scan_hash(start, diags);
                }
                b'"' | b'\'' => {
                    self.pos = start + 1;
                    return self.scan_string_open(CueLexerScanStringOpenArgs {
                        start,
                        quote_char: b,
                        num_hashes: 0,
                        diags,
                    });
                }
                b'@' => {
                    return self.scan_attribute(start, diags);
                }
                b'/' => {
                    if self.bytes.get(start + 1) == Some(&b'/') {
                        if self.insert_eol && self.config.insert_commas {
                            return self.emit_elided_comma(start);
                        }
                        self.pos = start + 2;
                        let end = match memchr(b'\n', &self.bytes[self.pos..]) {
                            Some(rel) => self.pos + rel,
                            None => self.bytes.len(),
                        };
                        self.pos = end;
                        if self.config.scan_comments {
                            let trim_end = if end > start + 2 && self.bytes[end - 1] == b'\r' {
                                end - 1
                            } else {
                                end
                            };
                            return Token::new(TokenNewArgs {
                                kind: TokenKind::Comment,
                                slice: &self.src[start..trim_end],
                                span: self.span(start, trim_end),
                                flags: TokenFlags::NONE,
                            });
                        }
                        self.insert_eol = false;
                        continue;
                    }
                    self.pos = start + 1;
                    return self.emit_token(CueLexerEmitTokenArgs {
                        kind: TokenKind::Slash,
                        start,
                        end: self.pos,
                        flags: TokenFlags::NONE,
                    });
                }
                b'.' => {
                    let next = self.bytes.get(start + 1).copied();
                    if let Some(d) = next
                        && d.is_ascii_digit()
                        && self.allow_float_or_si
                    {
                        self.pos = start + 1;
                        return self.scan_number(start, SeenDot::Yes, diags);
                    }
                    if next == Some(b'.') {
                        if self.bytes.get(start + 2) == Some(&b'.') {
                            self.pos = start + 3;
                            return self.emit_token(CueLexerEmitTokenArgs {
                                kind: TokenKind::Ellipsis,
                                start,
                                end: self.pos,
                                flags: TokenFlags::NONE,
                            });
                        }
                        self.pos = start + 2;
                        diags.error(
                            self.span(start, self.pos),
                            "illegal token '..'; expected '.'",
                        );
                        return Token::new(TokenNewArgs {
                            kind: TokenKind::Illegal,
                            slice: &self.src[start..self.pos],
                            span: self.span(start, self.pos),
                            flags: TokenFlags::NONE,
                        });
                    }
                    self.pos = start + 1;
                    return self.emit_token(CueLexerEmitTokenArgs {
                        kind: TokenKind::Dot,
                        start,
                        end: self.pos,
                        flags: TokenFlags::NONE,
                    });
                }
                b',' => {
                    self.pos = start + 1;
                    return self.emit_token(CueLexerEmitTokenArgs {
                        kind: TokenKind::Comma,
                        start,
                        end: self.pos,
                        flags: TokenFlags::NONE,
                    });
                }
                b';' => {
                    self.pos = start + 1;
                    return self.emit_token(CueLexerEmitTokenArgs {
                        kind: TokenKind::Semicolon,
                        start,
                        end: self.pos,
                        flags: TokenFlags::NONE,
                    });
                }
                b':' => {
                    self.pos = start + 1;
                    return self.emit_token(CueLexerEmitTokenArgs {
                        kind: TokenKind::Colon,
                        start,
                        end: self.pos,
                        flags: TokenFlags::NONE,
                    });
                }
                b'?' => {
                    self.pos = start + 1;
                    return self.emit_token(CueLexerEmitTokenArgs {
                        kind: TokenKind::Question,
                        start,
                        end: self.pos,
                        flags: TokenFlags::NONE,
                    });
                }
                b'~' => {
                    self.pos = start + 1;
                    return self.emit_token(CueLexerEmitTokenArgs {
                        kind: TokenKind::Tilde,
                        start,
                        end: self.pos,
                        flags: TokenFlags::NONE,
                    });
                }
                b'(' => {
                    self.pos = start + 1;
                    return self.emit_token(CueLexerEmitTokenArgs {
                        kind: TokenKind::LParen,
                        start,
                        end: self.pos,
                        flags: TokenFlags::NONE,
                    });
                }
                b')' => {
                    self.pos = start + 1;
                    return self.emit_token(CueLexerEmitTokenArgs {
                        kind: TokenKind::RParen,
                        start,
                        end: self.pos,
                        flags: TokenFlags::NONE,
                    });
                }
                b'[' => {
                    self.pos = start + 1;
                    return self.emit_token(CueLexerEmitTokenArgs {
                        kind: TokenKind::LBracket,
                        start,
                        end: self.pos,
                        flags: TokenFlags::NONE,
                    });
                }
                b']' => {
                    self.pos = start + 1;
                    return self.emit_token(CueLexerEmitTokenArgs {
                        kind: TokenKind::RBracket,
                        start,
                        end: self.pos,
                        flags: TokenFlags::NONE,
                    });
                }
                b'{' => {
                    self.pos = start + 1;
                    return self.emit_token(CueLexerEmitTokenArgs {
                        kind: TokenKind::LBrace,
                        start,
                        end: self.pos,
                        flags: TokenFlags::NONE,
                    });
                }
                b'}' => {
                    self.pos = start + 1;
                    return self.emit_token(CueLexerEmitTokenArgs {
                        kind: TokenKind::RBrace,
                        start,
                        end: self.pos,
                        flags: TokenFlags::NONE,
                    });
                }
                b'+' => {
                    self.pos = start + 1;
                    return self.emit_token(CueLexerEmitTokenArgs {
                        kind: TokenKind::Plus,
                        start,
                        end: self.pos,
                        flags: TokenFlags::NONE,
                    });
                }
                b'-' => {
                    self.pos = start + 1;
                    return self.emit_token(CueLexerEmitTokenArgs {
                        kind: TokenKind::Minus,
                        start,
                        end: self.pos,
                        flags: TokenFlags::NONE,
                    });
                }
                b'*' => {
                    self.pos = start + 1;
                    return self.emit_token(CueLexerEmitTokenArgs {
                        kind: TokenKind::Star,
                        start,
                        end: self.pos,
                        flags: TokenFlags::NONE,
                    });
                }
                b'&' => {
                    if self.bytes.get(start + 1) == Some(&b'&') {
                        self.pos = start + 2;
                        return self.emit_token(CueLexerEmitTokenArgs {
                            kind: TokenKind::AmpAmp,
                            start,
                            end: self.pos,
                            flags: TokenFlags::NONE,
                        });
                    }
                    self.pos = start + 1;
                    return self.emit_token(CueLexerEmitTokenArgs {
                        kind: TokenKind::Amp,
                        start,
                        end: self.pos,
                        flags: TokenFlags::NONE,
                    });
                }
                b'|' => {
                    if self.bytes.get(start + 1) == Some(&b'|') {
                        self.pos = start + 2;
                        return self.emit_token(CueLexerEmitTokenArgs {
                            kind: TokenKind::PipePipe,
                            start,
                            end: self.pos,
                            flags: TokenFlags::NONE,
                        });
                    }
                    self.pos = start + 1;
                    return self.emit_token(CueLexerEmitTokenArgs {
                        kind: TokenKind::Pipe,
                        start,
                        end: self.pos,
                        flags: TokenFlags::NONE,
                    });
                }
                b'=' => {
                    if self.bytes.get(start + 1) == Some(&b'=') {
                        self.pos = start + 2;
                        return self.emit_token(CueLexerEmitTokenArgs {
                            kind: TokenKind::EqEq,
                            start,
                            end: self.pos,
                            flags: TokenFlags::NONE,
                        });
                    }
                    if self.bytes.get(start + 1) == Some(&b'~') {
                        self.pos = start + 2;
                        return self.emit_token(CueLexerEmitTokenArgs {
                            kind: TokenKind::Match,
                            start,
                            end: self.pos,
                            flags: TokenFlags::NONE,
                        });
                    }
                    self.pos = start + 1;
                    return self.emit_token(CueLexerEmitTokenArgs {
                        kind: TokenKind::Eq,
                        start,
                        end: self.pos,
                        flags: TokenFlags::NONE,
                    });
                }
                b'!' => {
                    if self.bytes.get(start + 1) == Some(&b'=') {
                        self.pos = start + 2;
                        return self.emit_token(CueLexerEmitTokenArgs {
                            kind: TokenKind::Ne,
                            start,
                            end: self.pos,
                            flags: TokenFlags::NONE,
                        });
                    }
                    if self.bytes.get(start + 1) == Some(&b'~') {
                        self.pos = start + 2;
                        return self.emit_token(CueLexerEmitTokenArgs {
                            kind: TokenKind::NotMatch,
                            start,
                            end: self.pos,
                            flags: TokenFlags::NONE,
                        });
                    }
                    self.pos = start + 1;
                    return self.emit_token(CueLexerEmitTokenArgs {
                        kind: TokenKind::Bang,
                        start,
                        end: self.pos,
                        flags: TokenFlags::NONE,
                    });
                }
                b'<' => {
                    if self.bytes.get(start + 1) == Some(&b'=') {
                        self.pos = start + 2;
                        return self.emit_token(CueLexerEmitTokenArgs {
                            kind: TokenKind::Le,
                            start,
                            end: self.pos,
                            flags: TokenFlags::NONE,
                        });
                    }
                    self.pos = start + 1;
                    return self.emit_token(CueLexerEmitTokenArgs {
                        kind: TokenKind::Lt,
                        start,
                        end: self.pos,
                        flags: TokenFlags::NONE,
                    });
                }
                b'>' => {
                    if self.bytes.get(start + 1) == Some(&b'=') {
                        self.pos = start + 2;
                        return self.emit_token(CueLexerEmitTokenArgs {
                            kind: TokenKind::Ge,
                            start,
                            end: self.pos,
                            flags: TokenFlags::NONE,
                        });
                    }
                    self.pos = start + 1;
                    return self.emit_token(CueLexerEmitTokenArgs {
                        kind: TokenKind::Gt,
                        start,
                        end: self.pos,
                        flags: TokenFlags::NONE,
                    });
                }
                0 => {
                    self.pos = start + 1;
                    diags.error(self.span(start, self.pos), "illegal character NUL");
                    return Token::new(TokenNewArgs {
                        kind: TokenKind::Illegal,
                        slice: &self.src[start..self.pos],
                        span: self.span(start, self.pos),
                        flags: TokenFlags::NONE,
                    });
                }
                b if b < 0x80 => {
                    self.pos = start + 1;
                    diags.error(
                        self.span(start, self.pos),
                        format!("illegal character {:?}", b as char),
                    );
                    return Token::new(TokenNewArgs {
                        kind: TokenKind::Illegal,
                        slice: &self.src[start..self.pos],
                        span: self.span(start, self.pos),
                        flags: TokenFlags::NONE,
                    });
                }
                _ => {
                    let ch = self.src[start..].chars().next().unwrap();
                    if is_unicode_letter(ch) {
                        self.pos = start + ch.len_utf8();
                        self.scan_ascii_or_unicode_ident(start);
                        return self.emit_token(CueLexerEmitTokenArgs {
                            kind: TokenKind::Ident,
                            start,
                            end: self.pos,
                            flags: TokenFlags::NONE,
                        });
                    }
                    self.pos = start + ch.len_utf8();
                    let msg = match ch {
                        '\u{FEFF}' => "illegal byte order mark".to_string(),
                        '\u{FFFD}' => format!("illegal character U+FFFD {ch:?}"),
                        '\u{201C}' | '\u{201D}' => {
                            format!("curly quotation mark {ch:?} (use neutral '\"')")
                        }
                        '\u{2018}' | '\u{2019}' => {
                            format!("curly quotation mark {ch:?} (use neutral '\\'')")
                        }
                        _ => format!("illegal character {ch:?}"),
                    };
                    diags.error(self.span(start, self.pos), msg);
                    return Token::new(TokenNewArgs {
                        kind: TokenKind::Illegal,
                        slice: &self.src[start..self.pos],
                        span: self.span(start, self.pos),
                        flags: TokenFlags::NONE,
                    });
                }
            }
        }
    }

    fn resume_interpolation<D: DiagnosticSink>(&mut self, diags: &mut D) -> Token<'src> {
        let Some(state) = self.quote_stack.pop() else {
            diags.error(
                self.span(self.pos, self.pos),
                "unexpected interpolation resume with empty quote stack",
            );
            return self.next_token(diags);
        };
        let start = self.pos;
        self.scan_string_body(CueLexerScanStringBodyArgs {
            start,
            state,
            continuation: true,
            diags,
        })
    }

    #[inline]
    fn source(&self) -> &'src str {
        self.src
    }

    #[inline]
    fn file_id(&self) -> FileId {
        self.file_id
    }

    #[inline]
    fn offset(&self) -> usize {
        self.pos
    }

    #[inline]
    fn allows_float_or_si(&self) -> bool {
        self.allow_float_or_si
    }
}

/// Default [`TokenStream`] wrapping any [`Lexer`] with 1-token lookahead and comment buffering.
pub struct CueTokenStream<'src, L: Lexer<'src>> {
    lexer: L,
    current: Token<'src>,
    peeked: Option<Token<'src>>,
    comments: Vec<Token<'src>>,
}

impl<'src, L: Lexer<'src>> CueTokenStream<'src, L> {
    /// Initializes a [`CueTokenStream`] by scanning the first non-comment token.
    pub fn new<D: DiagnosticSink>(mut lexer: L, diags: &mut D) -> Self {
        let mut comments = Vec::new();
        let current = Self::next_non_comment(&mut lexer, &mut comments, diags);
        Self {
            lexer,
            current,
            peeked: None,
            comments,
        }
    }

    fn next_non_comment<D: DiagnosticSink>(
        lexer: &mut L,
        comments: &mut Vec<Token<'src>>,
        diags: &mut D,
    ) -> Token<'src> {
        loop {
            let tok = lexer.next_token(diags);
            if tok.kind == TokenKind::Comment {
                comments.push(tok);
            } else {
                return tok;
            }
        }
    }
}

impl<'src, L: Lexer<'src>> TokenStream<'src> for CueTokenStream<'src, L> {
    #[inline]
    fn current(&self) -> Token<'src> {
        self.current
    }

    #[inline]
    fn peek<D: DiagnosticSink>(&mut self, diags: &mut D) -> Token<'src> {
        if let Some(tok) = self.peeked {
            tok
        } else {
            let tok = Self::next_non_comment(&mut self.lexer, &mut self.comments, diags);
            self.peeked = Some(tok);
            tok
        }
    }

    #[inline]
    fn bump<D: DiagnosticSink>(&mut self, diags: &mut D) -> Token<'src> {
        let prev = self.current;
        self.current = match self.peeked.take() {
            Some(tok) => tok,
            None => Self::next_non_comment(&mut self.lexer, &mut self.comments, diags),
        };
        prev
    }

    #[inline]
    fn resume_interpolation<D: DiagnosticSink>(&mut self, diags: &mut D) -> Token<'src> {
        self.peeked = None;
        let tok = self.lexer.resume_interpolation(diags);
        self.current = tok;
        tok
    }

    #[inline]
    fn source(&self) -> &'src str {
        self.lexer.source()
    }

    #[inline]
    fn file_id(&self) -> FileId {
        self.lexer.file_id()
    }

    #[inline]
    fn take_comments(&mut self) -> Vec<Token<'src>> {
        std::mem::take(&mut self.comments)
    }
}

/// Arguments for [`tokenize_all`].
pub struct TokenizeAllArgs<'a0, 'src, D: DiagnosticSink> {
    /// The `file_id` argument.
    pub file_id: FileId,
    /// The `src` argument.
    pub src: &'src str,
    /// The `config` argument.
    pub config: LexerConfig,
    /// The `diags` argument.
    pub diags: &'a0 mut D,
}

/// Convenience helper that tokenizes an entire CUE source string into a `Vec<Token<'src>>`.
///
/// Automatically drives interpolation resumption by tracking parenthesis depth so standalone
/// tokenization succeeds on interpolated strings as well.
#[expect(
    clippy::must_use_candidate,
    reason = "the result is also reported through the `&mut` arguments, so callers may ignore it"
)]
pub fn tokenize_all<'src, D: DiagnosticSink>(
    TokenizeAllArgs {
        file_id,
        src,
        config,
        diags,
    }: TokenizeAllArgs<'_, 'src, D>,
) -> Vec<Token<'src>> {
    let mut lexer = CueLexer::with_config(file_id, src, config);
    let mut tokens = Vec::with_capacity(src.len() / 6 + 4);
    let mut paren_depth: usize = 0;
    let mut interp_depths: Vec<usize> = Vec::new();

    loop {
        let tok = lexer.next_token(diags);
        match tok.kind {
            TokenKind::Eof => {
                tokens.push(tok);
                break;
            }
            TokenKind::Interpolation => {
                interp_depths.push(paren_depth + 1);
                paren_depth += 1;
                tokens.push(tok);
            }
            TokenKind::LParen => {
                paren_depth += 1;
                tokens.push(tok);
            }
            TokenKind::RParen => {
                tokens.push(tok);
                if let Some(&target) = interp_depths.last()
                    && paren_depth == target
                {
                    paren_depth -= 1;
                    interp_depths.pop();
                    let cont = lexer.resume_interpolation(diags);
                    if cont.kind == TokenKind::Interpolation {
                        interp_depths.push(paren_depth + 1);
                        paren_depth += 1;
                    }
                    tokens.push(cont);
                    continue;
                }
                paren_depth = paren_depth.saturating_sub(1);
            }
            _ => {
                tokens.push(tok);
            }
        }
    }
    tokens
}
