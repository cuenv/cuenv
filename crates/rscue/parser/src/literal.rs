//! String/bytes literal unquoting, escape decoding, multiline dedenting,
//! and attribute splitting per the CUE language specification.

use thiserror::Error;

/// Errors produced when decoding a CUE string, bytes, or attribute literal.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum LiteralError {
    #[error("invalid string literal syntax")]
    /// The syntax variant.
    Syntax,
    #[error("opening quote of multiline string must be followed by newline")]
    /// The missing opening newline variant.
    MissingOpeningNewline,
    #[error("closing quote of multiline string must follow a newline")]
    /// The missing closing newline variant.
    MissingClosingNewline,
    #[error("unmatched quote in string literal")]
    /// The unmatched quote variant.
    UnmatchedQuote,
    #[error("non-matching whitespace for multiline string (expected {expected:?}, got {actual:?})")]
    /// The non matching whitespace variant.
    NonMatchingWhitespace {
        /// The expected.
        expected: String,
        /// The actual.
        actual: String,
    },
    #[error("last newline of multiline string cannot be escaped")]
    /// The escaped last newline variant.
    EscapedLastNewline,
    #[error("unmatched UTF-16 surrogate in escape sequence")]
    /// The unmatched surrogate variant.
    UnmatchedSurrogate,
    #[error("invalid UTF-8 encoding in string literal")]
    /// The invalid utf8 variant.
    InvalidUtf8,
    #[error("invalid escape sequence in literal")]
    /// The invalid escape variant.
    InvalidEscape,
}

/// Parsed delimiter and indentation metadata for a CUE string/bytes literal.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct QuoteInfo<'a> {
    /// The quote char.
    pub quote_char: u8,
    /// The num quotes.
    pub num_quotes: u8,
    /// The num hashes.
    pub num_hashes: usize,
    /// The multiline.
    pub multiline: bool,
    /// The indent.
    pub indent: &'a str,
}

impl<'a> QuoteInfo<'a> {
    /// Returns `true` if this literal is double-quoted (`"` -> UTF-8 `string`).
    #[inline]
    #[must_use]
    pub const fn is_double(&self) -> bool {
        self.quote_char == b'"'
    }

    /// Returns `true` if this literal is single-quoted (`'` -> `bytes`).
    #[inline]
    #[must_use]
    pub const fn is_bytes(&self) -> bool {
        self.quote_char == b'\''
    }

    /// Returns `true` if this literal uses triple quotes (`"""` or `'''`).
    #[inline]
    #[must_use]
    pub const fn is_multiline(&self) -> bool {
        self.multiline
    }

    /// Returns the closing delimiter's indentation whitespace prefix for multiline literals.
    #[inline]
    #[must_use]
    pub const fn whitespace(&self) -> &'a str {
        self.indent
    }

    #[inline]
    const fn delim_len(&self) -> usize {
        self.num_quotes as usize + self.num_hashes
    }
}

/// Decodes a complete CUE string literal (`"..."`, `"""..."""`, `#"..."#`, etc.) into UTF-8.
///
/// # Errors
///
/// Returns an error if unquote string fails.
pub fn unquote_string(raw: &str) -> Result<String, LiteralError> {
    let (info, n_start, _) = parse_quotes(raw, raw)?;
    if info.is_bytes() {
        return Err(LiteralError::Syntax);
    }
    let bytes = unquote_segment_bytes(&raw[n_start..], &info, SegmentKind::Complete)?;
    String::from_utf8(bytes).map_err(|_| LiteralError::InvalidUtf8)
}

/// Decodes a complete CUE bytes literal (`'...'`, `'''...'''`, `#'...'#`, etc.) into raw bytes.
///
/// # Errors
///
/// Returns an error if unquote bytes fails.
pub fn unquote_bytes(raw: &str) -> Result<Vec<u8>, LiteralError> {
    let (info, n_start, _) = parse_quotes(raw, raw)?;
    if !info.is_bytes() {
        return Err(LiteralError::Syntax);
    }
    unquote_segment_bytes(&raw[n_start..], &info, SegmentKind::Complete)
}

/// Decodes either a string (`"..."`) or bytes (`'...'`) complete literal into raw bytes.
///
/// # Errors
///
/// Returns an error if unquote any bytes fails.
pub fn unquote_any_bytes(raw: &str) -> Result<(QuoteInfo<'_>, Vec<u8>), LiteralError> {
    let (info, n_start, _) = parse_quotes(raw, raw)?;
    let bytes = unquote_segment_bytes(&raw[n_start..], &info, SegmentKind::Complete)?;
    if !info.is_bytes() && std::str::from_utf8(&bytes).is_err() {
        return Err(LiteralError::InvalidUtf8);
    }
    Ok((info, bytes))
}

/// Distinguishes standalone/final string tokens from interpolation segments.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SegmentKind {
    /// Standalone complete literal (`"..."` or `"""..."""`) including opening strip & closing delim.
    Complete,
    /// First segment of an interpolation (after `n_start` has stripped opening delim, ending in `\<#*>(`).
    InterpFirst,
    /// Middle segment of an interpolation (after `)`, ending in `\<#*>(`).
    InterpMiddle,
    /// Final segment of an interpolation (after `)`, ending in closing delim).
    InterpLast,
}

/// Parses opening and closing quote delimiters and multiline indentation from `start` and `end`.
///
/// For non-interpolated literals, pass `start == end`.
/// For interpolated literals, pass the first literal segment as `start` and the final
/// literal segment as `end`. Returns `(QuoteInfo, n_start, n_end)` where `n_start` is the byte
/// offset into `start` after the opening delimiter (and opening newline + first-line indent for
/// multiline strings), and `n_end` is the closing delimiter byte length.
///
/// # Errors
///
/// Returns an error if parse quotes fails.
pub fn parse_quotes<'a>(
    start: &'a str,
    end: &'a str,
) -> Result<(QuoteInfo<'a>, usize, usize), LiteralError> {
    let start_b = start.as_bytes();
    let mut num_hashes = 0usize;
    while num_hashes < start_b.len() && start_b[num_hashes] == b'#' {
        num_hashes += 1;
    }

    let s = &start_b[num_hashes..];
    if s.is_empty() {
        return Err(LiteralError::Syntax);
    }
    let quote_char = match s[0] {
        b'"' | b'\'' => s[0],
        _ => return Err(LiteralError::Syntax),
    };

    let (multiline, num_quotes, mut n_start) =
        if s.len() > 3 && s[1] == quote_char && s[2] == quote_char && s[3] != b'#' {
            let after_open = if s[3] == b'\n' {
                4
            } else if s[3] == b'\r' && s.len() > 4 && s[4] == b'\n' {
                5
            } else {
                return Err(LiteralError::MissingOpeningNewline);
            };
            (true, 3u8, num_hashes + after_open)
        } else {
            (false, 1u8, num_hashes + 1)
        };

    let n_end = num_quotes as usize + num_hashes;
    let end_b = end.as_bytes();
    if end_b.len() < n_end {
        return Err(LiteralError::UnmatchedQuote);
    }
    let close_start = end_b.len() - n_end;
    for i in 0..(num_quotes as usize) {
        if end_b[close_start + i] != quote_char {
            return Err(LiteralError::UnmatchedQuote);
        }
    }
    for i in 0..num_hashes {
        if end_b[close_start + num_quotes as usize + i] != b'#' {
            return Err(LiteralError::UnmatchedQuote);
        }
    }

    let mut indent = "";
    if multiline {
        // Scan backwards from `close_start` over optional horizontal whitespace (and '\r')
        // to verify a newline immediately precedes the closing line's indentation.
        let mut ws_start = close_start;
        while ws_start > 0 {
            let b = end_b[ws_start - 1];
            if b == b' ' || b == b'\t' || b == b'\r' {
                ws_start -= 1;
            } else {
                break;
            }
        }
        let mut has_newline = ws_start > 0 && end_b[ws_start - 1] == b'\n';
        // Special case: `"""\n  """` where `start == end` and `ws_start == n_start - indent`?
        // Actually if `start == end`, `end_b[ws_start - 1] == b'\n'` is already true because
        // `"""\n` ends with `\n`! What if `start != end` (interpolation) and `end` is `"""`
        // directly after `)` with no `\n`? Then `has_newline` is false -> error!
        if !has_newline && start.as_ptr() == end.as_ptr() {
            // Even for `"""\r\n"""`, end_b[ws_start - 1] == b'\n'.
            has_newline = false;
        }
        if !has_newline {
            return Err(LiteralError::MissingClosingNewline);
        }

        // Reject `\r` inside indent slice by slicing clean whitespace if no `\r`, or trimming `\r`.
        // Note: lexer strips or preserves `\r` before `\n`; in `ws_start..close_start`, `\r` shouldn't
        // normally be after `\n`, only possibly before `\n`. Strip leading `\r` if any.
        while ws_start < close_start && end_b[ws_start] == b'\r' {
            ws_start += 1;
        }
        indent = &end[ws_start..close_start];

        let rest = &start[n_start..];
        if !rest.is_empty() && !rest.starts_with('\n') && !rest.starts_with("\r\n") {
            if !rest.starts_with(indent) {
                let first_line = rest.split('\n').next().unwrap_or(rest);
                let actual_len = first_line
                    .bytes()
                    .take_while(|b| *b == b' ' || *b == b'\t')
                    .count();
                return Err(LiteralError::NonMatchingWhitespace {
                    expected: indent.to_string(),
                    actual: first_line[..actual_len].to_string(),
                });
            }
            n_start += indent.len();
        }
    }

    Ok((
        QuoteInfo {
            quote_char,
            num_quotes,
            num_hashes,
            multiline,
            indent,
        },
        n_start,
        n_end,
    ))
}

/// Decodes a single literal segment (complete literal or part of an interpolation) into raw bytes.
///
/// `segment` must already have the opening delimiter (`n_start` bytes) stripped for
/// [`SegmentKind::Complete`] and [`SegmentKind::InterpFirst`].
/// For [`SegmentKind::InterpFirst`] and [`SegmentKind::InterpMiddle`], `segment` must end
/// with `\<#*>(`.
///
/// # Errors
///
/// Returns an error if unquote segment bytes fails.
pub fn unquote_segment_bytes(
    segment: &str,
    info: &QuoteInfo<'_>,
    kind: SegmentKind,
) -> Result<Vec<u8>, LiteralError> {
    let b = segment.as_bytes();
    let delim_len = info.delim_len();

    // Fast path for simple single-line strings/bytes with no escapes, CRs, or hashes.
    if matches!(kind, SegmentKind::Complete)
        && !info.multiline
        && info.num_hashes == 0
        && !b.is_empty()
        && b[b.len() - 1] == info.quote_char
    {
        let inner = &b[..b.len() - 1];
        if !inner.contains(&b'\\')
            && !inner.contains(&b'\n')
            && !inner.contains(&b'\r')
            && !inner.contains(&0)
            && !inner.contains(&info.quote_char)
        {
            return Ok(inner.to_vec());
        }
    }

    let body = match kind {
        SegmentKind::InterpFirst | SegmentKind::InterpMiddle => {
            // Strip trailing `\<#*>(`
            let interp_suffix = 2 + info.num_hashes;
            if b.len() < interp_suffix
                || b[b.len() - 1] != b'('
                || b[b.len() - interp_suffix] != b'\\'
                || b[b.len() - interp_suffix + 1..b.len() - 1]
                    .iter()
                    .any(|&c| c != b'#')
            {
                return Err(LiteralError::Syntax);
            }
            &segment[..b.len() - interp_suffix]
        }
        SegmentKind::Complete | SegmentKind::InterpLast => {
            if b.len() < delim_len || !has_closing_delim(&b[b.len() - delim_len..], info) {
                return Err(LiteralError::UnmatchedQuote);
            }
            // Note: for multiline, verify indent before closing delimiter if preceded by `\n`
            &segment[..b.len() - delim_len]
        }
    };

    // If `Complete` or `InterpLast` is multiline, check whether `body` ends with `\n` + `indent`
    // (or `"""` directly if `"""\n"""` where `n_start` already consumed the single `\n`!).
    let mut out = Vec::with_capacity(body.len());
    let mut s = body;
    let mut strip_nl = false;
    let mut was_escaped_newline = false;

    while !s.is_empty() {
        let bytes = s.as_bytes();
        match bytes[0] {
            b'\r' => {
                s = &s[1..];
                // Note: if `\r` precedes `\n` in a multiline string, don't clear `strip_nl`,
                // wait: `\r` inside multiline is completely discarded before processing `\n`.
            }
            b'\n' => {
                if !info.multiline {
                    return Err(LiteralError::Syntax);
                }
                s = skip_ws_after_newline(&s[1..], info)?;
                strip_nl = true;
                was_escaped_newline = false;
                out.push(b'\n');
            }
            b'\\' => {
                if bytes.len() <= 1 + info.num_hashes
                    || !bytes[1..=info.num_hashes].iter().all(|&c| c == b'#')
                {
                    out.push(b'\\');
                    s = &s[1..];
                    strip_nl = false;
                    was_escaped_newline = false;
                    continue;
                }
                let esc = bytes[1 + info.num_hashes];
                let after = &s[2 + info.num_hashes..];
                if esc == b'\n' && info.multiline {
                    s = skip_ws_after_newline(after, info)?;
                    was_escaped_newline = true;
                    continue;
                }
                if esc == b'\r' && after.starts_with('\n') && info.multiline {
                    s = skip_ws_after_newline(&after[1..], info)?;
                    was_escaped_newline = true;
                    continue;
                }
                let (decoded_len, consumed) = decode_escape(DecodeEscapeArgs {
                    esc,
                    after,
                    info,
                    out: &mut out,
                })?;
                let _ = decoded_len;
                s = &after[consumed..];
                strip_nl = false;
                was_escaped_newline = false;
            }
            0 => return Err(LiteralError::Syntax),
            b0 if b0 < 0x80 => {
                // Fast copy run of plain ASCII up to special byte
                let mut end = 1;
                while end < bytes.len() {
                    let c = bytes[end];
                    if c == b'\\' || c == b'\n' || c == b'\r' || c == 0 || c >= 0x80 {
                        break;
                    }
                    if !info.multiline && info.num_hashes == 0 && c == info.quote_char {
                        return Err(LiteralError::Syntax);
                    }
                    end += 1;
                }
                // Also reject unescaped closing delimiter inside single-line hash-delimited string
                // or standalone quote inside single-line unhashed string.
                out.extend_from_slice(&bytes[..end]);
                s = &s[end..];
                strip_nl = false;
                was_escaped_newline = false;
            }
            _ => {
                let ch = s.chars().next().ok_or(LiteralError::InvalidUtf8)?;
                let len = ch.len_utf8();
                out.extend_from_slice(&bytes[..len]);
                s = &s[len..];
                strip_nl = false;
                was_escaped_newline = false;
            }
        }
    }

    if matches!(kind, SegmentKind::Complete | SegmentKind::InterpLast) {
        if was_escaped_newline {
            return Err(LiteralError::EscapedLastNewline);
        }
        if strip_nl && out.last() == Some(&b'\n') {
            out.pop();
        }
    }

    Ok(out)
}

#[inline]
fn has_closing_delim(slice: &[u8], info: &QuoteInfo<'_>) -> bool {
    if slice.len() != info.delim_len() {
        return false;
    }
    let nq = info.num_quotes as usize;
    slice[..nq].iter().all(|&b| b == info.quote_char) && slice[nq..].iter().all(|&b| b == b'#')
}

fn skip_ws_after_newline<'a>(s: &'a str, info: &QuoteInfo<'_>) -> Result<&'a str, LiteralError> {
    if !info.multiline {
        return Err(LiteralError::Syntax);
    }
    // Truly empty line (either `\n` or `\r\n`) is allowed without indentation.
    if s.starts_with('\n') || s.starts_with("\r\n") {
        return Ok(s);
    }
    if let Some(rest) = s.strip_prefix(info.indent) {
        return Ok(rest);
    }
    let line = s.split('\n').next().unwrap_or(s);
    let actual_len = line
        .bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .count();
    Err(LiteralError::NonMatchingWhitespace {
        expected: info.indent.to_string(),
        actual: line[..actual_len].to_string(),
    })
}

struct DecodeEscapeArgs<'a0, 'a1, 'a2, 'a3> {
    esc: u8,
    after: &'a0 str,
    info: &'a1 QuoteInfo<'a2>,
    out: &'a3 mut Vec<u8>,
}

fn decode_escape(
    DecodeEscapeArgs {
        esc,
        after,
        info,
        out,
    }: DecodeEscapeArgs<'_, '_, '_, '_>,
) -> Result<(usize, usize), LiteralError> {
    match esc {
        b'a' => {
            out.push(0x07);
            Ok((1, 0))
        }
        b'b' => {
            out.push(0x08);
            Ok((1, 0))
        }
        b'f' => {
            out.push(0x0c);
            Ok((1, 0))
        }
        b'n' => {
            out.push(b'\n');
            Ok((1, 0))
        }
        b'r' => {
            out.push(b'\r');
            Ok((1, 0))
        }
        b't' => {
            out.push(b'\t');
            Ok((1, 0))
        }
        b'v' => {
            out.push(0x0b);
            Ok((1, 0))
        }
        b'/' => {
            out.push(b'/');
            Ok((1, 0))
        }
        b'\\' => {
            out.push(b'\\');
            Ok((1, 0))
        }
        b'\'' | b'"' => {
            if esc != info.quote_char {
                return Err(LiteralError::InvalidEscape);
            }
            out.push(esc);
            Ok((1, 0))
        }
        b'0'..=b'7' => {
            if !info.is_bytes() {
                return Err(LiteralError::InvalidEscape);
            }
            let b = after.as_bytes();
            if b.len() < 2 {
                return Err(LiteralError::InvalidEscape);
            }
            let d1 = b[0].wrapping_sub(b'0');
            let d2 = b[1].wrapping_sub(b'0');
            if d1 > 7 || d2 > 7 {
                return Err(LiteralError::InvalidEscape);
            }
            let val = u16::from(esc - b'0') * 64 + u16::from(d1) * 8 + u16::from(d2);
            if val > 255 {
                return Err(LiteralError::InvalidEscape);
            }
            out.push(u8::try_from(val).unwrap_or(u8::MAX));
            Ok((1, 2))
        }
        b'x' => {
            if !info.is_bytes() {
                return Err(LiteralError::InvalidEscape);
            }
            let (val, used) = parse_hex_digits(after, 2)?;
            out.push(u8::try_from(val).unwrap_or(u8::MAX));
            Ok((1, used))
        }
        b'u' => {
            let (code, used) = parse_hex_digits(after, 4)?;
            let mut total_used = used;
            let ch = if (0xd800..=0xdbff).contains(&code) {
                // High surrogate must be followed immediately by `\...u` low surrogate.
                let rem = &after[used..];
                let prefix_len = 2 + info.num_hashes;
                let rem_b = rem.as_bytes();
                if rem_b.len() < prefix_len + 4
                    || rem_b[0] != b'\\'
                    || !rem_b[1..=info.num_hashes].iter().all(|&c| c == b'#')
                    || rem_b[1 + info.num_hashes] != b'u'
                {
                    return Err(LiteralError::UnmatchedSurrogate);
                }
                let (low, used2) = parse_hex_digits(&rem[prefix_len..], 4)?;
                if !(0xdc00..=0xdfff).contains(&low) {
                    return Err(LiteralError::UnmatchedSurrogate);
                }
                total_used += prefix_len + used2;
                let combined = 0x10000 + ((code - 0xd800) << 10) + (low - 0xdc00);
                char::from_u32(combined).ok_or(LiteralError::UnmatchedSurrogate)?
            } else if (0xdc00..=0xdfff).contains(&code) {
                return Err(LiteralError::UnmatchedSurrogate);
            } else {
                char::from_u32(code).ok_or(LiteralError::InvalidEscape)?
            };
            let mut buf = [0u8; 4];
            let s = ch.encode_utf8(&mut buf);
            out.extend_from_slice(s.as_bytes());
            Ok((s.len(), total_used))
        }
        b'U' => {
            let (code, used) = parse_hex_digits(after, 8)?;
            if code > 0x10_ffff || (0xd800..=0xdfff).contains(&code) {
                return Err(LiteralError::InvalidEscape);
            }
            let ch = char::from_u32(code).ok_or(LiteralError::InvalidEscape)?;
            let mut buf = [0u8; 4];
            let s = ch.encode_utf8(&mut buf);
            out.extend_from_slice(s.as_bytes());
            Ok((s.len(), used))
        }
        _ => Err(LiteralError::InvalidEscape),
    }
}

fn parse_hex_digits(s: &str, count: usize) -> Result<(u32, usize), LiteralError> {
    let b = s.as_bytes();
    if b.len() < count {
        return Err(LiteralError::InvalidEscape);
    }
    let mut val = 0u32;
    for &ch in &b[..count] {
        let d = match ch {
            b'0'..=b'9' => u32::from(ch - b'0'),
            b'a'..=b'f' => u32::from(ch - b'a' + 10),
            b'A'..=b'F' => u32::from(ch - b'A' + 10),
            _ => return Err(LiteralError::InvalidEscape),
        };
        val = (val << 4) | d;
    }
    Ok((val, count))
}

/// Splits a raw attribute token `@name(body)` into `("name", "body")`.
///
/// Returns `None` if `raw` is malformed (e.g., error-recovered attribute without `)`).
#[inline]
#[must_use]
pub fn split_attr(raw: &str) -> Option<(&str, &str)> {
    let rest = raw.strip_prefix('@')?;
    let lparen = rest.find('(')?;
    let name = rest[..lparen].trim_end();
    let after_lparen = &rest[lparen + 1..];
    let body = after_lparen.strip_suffix(')')?;
    Some((name, body))
}
