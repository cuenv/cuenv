//! CUE `"html"` standard library package.

use rscue_core::value::{MaterializedValue, ValidatorError, ValueView};

use crate::helpers::require_str;
use crate::traits::{DefaultStdlibPackage, StdlibPackage};

/// Builds the `"html"` standard library package.
pub fn build_package() -> impl StdlibPackage {
    DefaultStdlibPackage::new("html")
        .with_fn("Escape", 1..=1, escape)
        .with_fn("Unescape", 1..=1, unescape)
}

fn escape(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "html.Escape")?;
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '\'' => out.push_str("&#39;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&#34;"),
            _ => out.push(ch),
        }
    }
    Ok(MaterializedValue::string(out))
}

fn unescape(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "html.Unescape")?;
    Ok(MaterializedValue::string(unescape_html(s)))
}

fn unescape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        if rest.starts_with("&#") {
            if let Some((len, ch)) = decode_numeric_entity(rest) {
                out.push(ch);
                rest = &rest[len..];
                continue;
            }
        } else if let Some((len, decoded)) = decode_named_entity(rest) {
            out.push_str(decoded);
            rest = &rest[len..];
            continue;
        }
        out.push('&');
        rest = &rest[1..];
    }
    out.push_str(rest);
    out
}

#[expect(
    clippy::expect_used,
    reason = "invariant checked by the surrounding code; the message names it"
)]
fn decode_named_entity(s: &str) -> Option<(usize, &'static str)> {
    use htmlize::{BARE_ENTITY_MAX_LENGTH, ENTITIES, ENTITY_MAX_LENGTH, ENTITY_MIN_LENGTH};

    let bytes = s.as_bytes();
    let name_end = 1 + bytes[1..]
        .iter()
        .take(ENTITY_MAX_LENGTH - 1)
        .take_while(|byte| byte.is_ascii_alphanumeric())
        .count();
    let exact_end = name_end + usize::from(bytes.get(name_end) == Some(&b';'));
    let exact = &bytes[..exact_end];
    // Go leaves these two references intact because their expansions are longer
    // than their spelling.
    if matches!(exact, b"&nLt;" | b"&nGt;") {
        return None;
    }
    let mut candidates = std::iter::once(exact_end)
        .chain((ENTITY_MIN_LENGTH..=(exact_end - 1).min(BARE_ENTITY_MAX_LENGTH)).rev());
    candidates.find_map(|len| {
        let decoded = ENTITIES.get(&bytes[..len])?;
        Some((
            len,
            std::str::from_utf8(decoded).expect("HTML entities are UTF-8"),
        ))
    })
}

fn decode_numeric_entity(s: &str) -> Option<(usize, char)> {
    // HTML numeric references retain the legacy Windows-1252 mappings.
    const WINDOWS_1252: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž',
        '\u{8f}', '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}',
        'ž', 'Ÿ',
    ];

    // Go requires at least four bytes from the ampersand, even for a
    // one-digit decimal reference at the end of the string.
    if s.len() < 4 {
        return None;
    }
    let (start, radix) = if matches!(s.as_bytes()[2], b'x' | b'X') {
        (3, 16)
    } else {
        (2, 10)
    };
    let mut end = start;
    let mut code = 0u32;
    for byte in s[start..].bytes() {
        let Some(digit) = char::from(byte).to_digit(radix) else {
            break;
        };
        // Go accumulates digits in a 32-bit rune.
        code = code.wrapping_mul(radix).wrapping_add(digit);
        end += 1;
    }
    end += usize::from(s.as_bytes().get(end) == Some(&b';'));
    if end <= 3 {
        return None;
    }

    let ch = match code {
        0 => char::REPLACEMENT_CHARACTER,
        0x80..=0x9f => WINDOWS_1252[(code - 0x80) as usize],
        _ => char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER),
    };
    Some((end, ch))
}

#[cfg(test)]
mod tests {
    use super::unescape_html;

    #[test]
    fn unescape_matches_go_cue() {
        for (escaped, expected) in [
            ("&NotEqualTilde;", "≂\u{338}"),
            ("&copy", "©"),
            ("&notin;&notin", "∉¬in"),
            ("&amp;lt;", "&lt;"),
            ("&nLt;&nGt;", "&nLt;&nGt;"),
            ("&#128;&#x9F;&#x81;", "€Ÿ\u{81}"),
            ("&#0;&#xD800;&#x110000;", "���"),
            ("&#65z", "Az"),
            ("&#9", "&#9"),
            ("&#9 ", "&#9 "),
            ("&#9;", "\t"),
            ("&#x;", "�"),
            ("&#;", "&#;"),
            ("&#x100000041;&#4294967424;", "A€"),
            ("&#x+12; &unknown; &copyé &", "&#x+12; &unknown; ©é &"),
        ] {
            assert_eq!(unescape_html(escaped), expected, "{escaped:?}");
        }
    }
}
