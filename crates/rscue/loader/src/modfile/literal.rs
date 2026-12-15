//! Literal spellings used by the CUE AST exporter.

use std::borrow::Cow;
use std::fmt::Write as _;
use std::sync::LazyLock;

use rscue_core::{CueFloat, CueInt, CueNumber, parse_cue_float, parse_cue_number};

use crate::import_path::is_valid_cue_package_ident;
use crate::module::go_is_print;

/// CUE's `ast.NewStringLabel` keeps regular identifiers bare.
pub fn label(name: &str) -> String {
    if !name.starts_with('_') && is_valid_cue_package_ident(name) {
        name.to_owned()
    } else {
        quote(name.as_bytes(), '"', Multiline::No)
    }
}

/// CUE's `exporter.string` uses multiline form for values containing a newline.
pub fn string(value: &str) -> String {
    quote(
        value.as_bytes(),
        '"',
        if value.contains('\n') {
            Multiline::Yes
        } else {
            Multiline::No
        },
    )
}

/// CUE's `exporter.bytes` uses single quotes and the same multiline rule.
pub fn bytes(value: &[u8]) -> String {
    quote(
        value,
        '\'',
        if value.contains(&b'\n') {
            Multiline::Yes
        } else {
            Multiline::No
        },
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Multiline {
    Yes,
    No,
}

/// CUE's `literal.Form.Append` and `appendEscapedRune`, before reindentation.
fn quote(value: &[u8], delimiter: char, multiline: Multiline) -> String {
    let multiline = matches!(multiline, Multiline::Yes);
    let delim = delimiter.to_string().repeat(if multiline { 3 } else { 1 });
    let hashes = if multiline {
        "#".repeat(required_hash_count(value, delimiter as u8))
    } else {
        String::new()
    };
    let mut out = String::with_capacity(value.len() + 2 * (delim.len() + hashes.len() + 1));
    out.push_str(&hashes);
    out.push_str(&delim);
    if multiline {
        out.push('\n');
    }
    for chunk in value.utf8_chunks() {
        for ch in chunk.valid().chars() {
            match ch {
                '\n' if multiline => out.push(ch),
                '\\' => push_escape(&mut out, &hashes, ch),
                ch if ch == delimiter && !multiline => push_escape(&mut out, &hashes, ch),
                '\x07' => push_escape(&mut out, &hashes, 'a'),
                '\x08' => push_escape(&mut out, &hashes, 'b'),
                '\x0c' => push_escape(&mut out, &hashes, 'f'),
                '\n' => push_escape(&mut out, &hashes, 'n'),
                '\r' => push_escape(&mut out, &hashes, 'r'),
                '\t' => push_escape(&mut out, &hashes, 't'),
                '\x0b' => push_escape(&mut out, &hashes, 'v'),
                ch if go_is_print(ch) => out.push(ch),
                ch => {
                    out.push('\\');
                    out.push_str(&hashes);
                    let code = u32::from(ch);
                    if delimiter == '\'' && (code < 0x20 || code == 0x7f) {
                        let _ = write!(out, "x{code:02x}");
                    } else if code < 0x10000 {
                        let _ = write!(out, "u{code:04x}");
                    } else {
                        let _ = write!(out, "U{code:08x}");
                    }
                }
            }
        }
        for byte in chunk.invalid() {
            let _ = write!(out, "\\{hashes}x{byte:02x}");
        }
    }
    if multiline {
        out.push('\n');
    }
    out.push_str(&delim);
    out.push_str(&hashes);
    out
}

fn push_escape(out: &mut String, hashes: &str, escaped: char) {
    out.push('\\');
    out.push_str(hashes);
    out.push(escaped);
}

/// CUE's `literal.Form.requiredHashCount` escapes runs that look like closing quotes.
fn required_hash_count(value: &[u8], delimiter: u8) -> usize {
    let mut count = 0;
    let mut remaining = value;
    while let Some(start) = remaining.windows(3).position(|run| run == [delimiter; 3]) {
        remaining = &remaining[start + 3..];
        let quotes = remaining
            .iter()
            .take_while(|&&byte| byte == delimiter)
            .count();
        remaining = &remaining[quotes..];
        let hashes = remaining.iter().take_while(|&&byte| byte == b'#').count();
        remaining = &remaining[hashes..];
        count = count.max(hashes + 1);
    }
    count
}

/// CUE's `decoder.interfaceValue` and `exporter.num` round-trip integers
/// exactly and re-encode ordinary floats through binary64.
pub fn number(source: &str) -> String {
    let decimal = if source.contains('_') {
        Cow::Owned(source.replace('_', ""))
    } else {
        Cow::Borrowed(source)
    };
    match parse_cue_number(&decimal) {
        Ok(CueNumber::Int(value)) => value.to_string(),
        Ok(CueNumber::Float(value)) if value.is_zero() => "0.0".to_owned(),
        Ok(CueNumber::Float(value)) => match decimal.parse::<f64>() {
            Ok(binary) if fits_binary64(&value, binary) => render_float(&format!("{binary:e}")),
            _ => render_float(&value.normalized().as_bigdecimal().to_scientific_notation()),
        },
        Err(_) => source.to_owned(),
    }
}

/// Numeric types used when Go decodes a CUE value into an interface.
pub fn go_number_type(source: &str) -> &'static str {
    match parse_cue_number(source) {
        Ok(CueNumber::Int(value)) if value.to_i64().is_some() => "int64",
        Ok(CueNumber::Int(_)) => "*big.Int",
        Ok(CueNumber::Float(value)) => {
            let binary = value
                .as_bigdecimal()
                .to_scientific_notation()
                .parse::<f64>()
                .unwrap_or(f64::INFINITY);
            if value.is_zero() || fits_binary64(&value, binary) {
                "float64"
            } else {
                "*big.Float"
            }
        }
        Err(_) => "<nil>",
    }
}

/// A scaled integer literal must remain integral after the multiplier is applied.
pub(super) fn has_fractional_scaled_value(source: &str) -> bool {
    let (decimal, multiplier) = source
        .strip_suffix('i')
        .map_or((source, 1000u64), |source| (source, 1024));
    let [mantissa @ .., suffix] = decimal.as_bytes() else {
        return false;
    };
    let Some(power) = b"KMGTP".iter().position(|letter| letter == suffix) else {
        return false;
    };
    if !mantissa.contains(&b'.') {
        return false;
    }
    let factor = CueFloat::from_cue_int(&CueInt::from(
        multiplier.pow(u32::try_from(power).unwrap_or(u32::MAX) + 1),
    ));
    parse_cue_float(&decimal[..mantissa.len()])
        .and_then(|value| value.mul_exact(&factor))
        .is_ok_and(|scaled| scaled.normalized().as_bigdecimal().fractional_digit_count() > 0)
}

/// CUE's `Value.Float64` checks the decimal endpoints before rounding.
#[expect(
    clippy::float_cmp,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn fits_binary64(decimal: &CueFloat, binary: f64) -> bool {
    let binary = binary.abs();
    if binary == 0.0 || !binary.is_finite() {
        return false;
    }
    // Rounding can hide a range violation only at an endpoint.
    if binary == f64::from_bits(1) {
        static MIN: LazyLock<Option<CueFloat>> = LazyLock::new(|| {
            parse_cue_float("4.940656458412465441765687928682213723651e-324").ok()
        });
        return MIN.as_ref().is_some_and(|min| decimal.abs() >= *min);
    }
    if binary == f64::MAX {
        static MAX: LazyLock<Option<CueFloat>> = LazyLock::new(|| {
            parse_cue_float("1.797693134862315708145274237317043567981e+308").ok()
        });
        return MAX.as_ref().is_some_and(|max| decimal.abs() <= *max);
    }
    true
}

/// `apd.Decimal.String` uses fixed notation when it preserves the coefficient's precision.
fn render_float(scientific: &str) -> String {
    let Some((mantissa, exponent)) = scientific.split_once('e') else {
        return scientific.to_owned();
    };
    let Ok(exponent) = exponent.parse::<i32>() else {
        return scientific.to_owned();
    };
    let (integer, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let decimal_exponent = exponent - i32::try_from(fraction.len()).unwrap_or(i32::MAX);
    if decimal_exponent > 0 || exponent < -6 {
        return format!("{mantissa}e{exponent:+}");
    }
    if exponent < 0 {
        let (sign, digit) = integer
            .strip_prefix('-')
            .map_or(("", integer), |digit| ("-", digit));
        let zeros = "0".repeat(usize::try_from(-exponent - 1).unwrap_or(0));
        return format!("{sign}0.{zeros}{digit}{fraction}");
    }
    let split = usize::try_from(exponent).unwrap_or(0);
    let (whole, fractional) = fraction.split_at(split);
    let fractional = if fractional.is_empty() {
        "0"
    } else {
        fractional
    };
    format!("{integer}{whole}.{fractional}")
}
