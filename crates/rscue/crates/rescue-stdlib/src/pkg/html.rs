//! CUE `"html"` standard library package.

use rescue_core::value::{MaterializedValue, ValidatorError, ValueView};

use crate::helpers::require_str;
use crate::traits::{DefaultStdlibPackage, StdlibPackage};

/// Builds the `"html"` standard library package.
pub fn build_package() -> impl StdlibPackage {
    DefaultStdlibPackage::new("html")
        .with_fn("Escape", 1, 1, escape)
        .with_fn("Unescape", 1, 1, unescape)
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
        let after_amp = &rest[amp..];
        if let Some(semi) = after_amp[1..].find(';')
            && semi <= 32
        {
            let entity = &after_amp[1..1 + semi];
            if let Some(decoded) = decode_entity(entity) {
                out.push_str(decoded);
                rest = &after_amp[2 + semi..];
                continue;
            }
            if let Some(ch) = decode_numeric_entity(entity) {
                out.push(ch);
                rest = &after_amp[2 + semi..];
                continue;
            }
        }
        out.push('&');
        rest = &after_amp[1..];
    }
    out.push_str(rest);
    out
}

fn decode_numeric_entity(entity: &str) -> Option<char> {
    let num_str = entity.strip_prefix('#')?;
    let code = if let Some(hex) = num_str.strip_prefix('x').or_else(|| num_str.strip_prefix('X')) {
        if hex.is_empty() {
            return None;
        }
        u32::from_str_radix(hex, 16).ok()?
    } else {
        if num_str.is_empty() {
            return None;
        }
        num_str.parse::<u32>().ok()?
    };
    if code == 0 {
        return Some('\u{FFFD}');
    }
    Some(char::from_u32(code).unwrap_or('\u{FFFD}'))
}

fn decode_entity(name: &str) -> Option<&'static str> {
    Some(match name {
        "amp" | "AMP" => "&",
        "lt" | "LT" => "<",
        "gt" | "GT" => ">",
        "quot" | "QUOT" => "\"",
        "apos" => "'",
        "nbsp" => "\u{00A0}",
        "copy" | "COPY" => "©",
        "reg" | "REG" => "®",
        "trade" => "™",
        "euro" => "€",
        "pound" => "£",
        "yen" => "¥",
        "cent" => "¢",
        "mdash" => "—",
        "ndash" => "–",
        "hellip" => "…",
        "lsquo" => "‘",
        "rsquo" => "’",
        "ldquo" => "“",
        "rdquo" => "”",
        "laquo" => "«",
        "raquo" => "»",
        "bull" => "•",
        "middot" => "·",
        "times" => "×",
        "divide" => "÷",
        "plusmn" => "±",
        "deg" => "°",
        "sect" => "§",
        "para" => "¶",
        "aacute" => "á",
        "Aacute" => "Á",
        "agrave" => "à",
        "Agrave" => "À",
        "acirc" => "â",
        "auml" => "ä",
        "eacute" => "é",
        "Eacute" => "É",
        "egrave" => "è",
        "ecirc" => "ê",
        "euml" => "ë",
        "iacute" => "í",
        "oacute" => "ó",
        "uacute" => "ú",
        "uuml" => "ü",
        "ntilde" => "ñ",
        "ccedil" => "ç",
        "szlig" => "ß",
        _ => return None,
    })
}
