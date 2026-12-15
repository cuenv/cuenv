//! Shared numeric, base64, and CUE concrete-value resolution helpers.

use std::fmt;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rscue_core::{BottomKind, CueFloat, CueInt, Span, ValueKind, ValueView};

use crate::error::{ExportError, PathNode, format_path};
use crate::writer::FormatWriter;

/// Writes a [`CueInt`] directly into `w` with zero heap allocation for `i128` values.
#[inline]
pub(crate) fn write_cue_int<W: FormatWriter + ?Sized>(
    w: &mut W,
    val: &CueInt,
) -> Result<(), ExportError> {
    match val {
        CueInt::Small(v) => write_i128(w, *v),
        CueInt::Big(b) => w.write_fmt(format_args!("{b}")),
    }
}

#[inline]
fn write_i128<W: FormatWriter + ?Sized>(w: &mut W, v: i128) -> Result<(), ExportError> {
    if v == 0 {
        return w.write_byte(b'0');
    }
    let mut buf = [0u8; 40];
    let mut pos = buf.len();
    let neg = v < 0;
    let mut n = v.unsigned_abs();
    while n > 0 {
        pos -= 1;
        buf[pos] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    if neg {
        pos -= 1;
        buf[pos] = b'-';
    }
    w.write_bytes_raw(&buf[pos..])
}

/// Stack buffer capturing formatted [`CueFloat`] digits without heap allocation for typical floats.
struct FloatBuf {
    stack: [u8; 128],
    len: usize,
    overflow: Option<String>,
}

impl FloatBuf {
    #[inline]
    fn new() -> Self {
        Self {
            stack: [0u8; 128],
            len: 0,
            overflow: None,
        }
    }

    #[inline]
    fn as_bytes(&self) -> &[u8] {
        match &self.overflow {
            Some(s) => s.as_bytes(),
            None => &self.stack[..self.len],
        }
    }
}

impl fmt::Write for FloatBuf {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if let Some(ref mut ov) = self.overflow {
            ov.push_str(s);
            return Ok(());
        }
        let bytes = s.as_bytes();
        if self.len + bytes.len() <= self.stack.len() {
            self.stack[self.len..self.len + bytes.len()].copy_from_slice(bytes);
            self.len += bytes.len();
        } else {
            let mut ov = String::with_capacity(self.len + bytes.len() + 32);
            // Safety/validity: `stack[..self.len]` only ever receives valid UTF-8 from `write_str`.
            if let Ok(prefix) = std::str::from_utf8(&self.stack[..self.len]) {
                ov.push_str(prefix);
            }
            ov.push_str(s);
            self.overflow = Some(ov);
        }
        Ok(())
    }
}

/// Writes an exact base-10 [`CueFloat`] verbatim without `f64` precision loss.
///
/// When `ensure_decimal` is `true`, appends `.0` if the formatted float has no
/// `.` or exponent (`e`/`E`) so CUE/YAML preserve its `float` type instead of `int`.
pub(crate) fn write_cue_float<W: FormatWriter + ?Sized>(
    w: &mut W,
    val: &CueFloat,
    ensure_decimal: bool,
) -> Result<(), ExportError> {
    let mut buf = FloatBuf::new();
    fmt::Write::write_fmt(&mut buf, format_args!("{}", val.as_bigdecimal()))
        .map_err(|e| ExportError::Io(e.to_string()))?;
    let bytes = buf.as_bytes();
    w.write_bytes_raw(bytes)?;
    if ensure_decimal && !bytes.iter().any(|&b| b == b'.' || b == b'e' || b == b'E') {
        w.write_str(".0")?;
    }
    Ok(())
}

/// Writes RFC 4648 standard Base64 encoding of `data` directly into `w` using a stack buffer.
#[expect(
    clippy::expect_used,
    reason = "invariant checked by the surrounding code; the message names it"
)]
pub(crate) fn write_base64<W: FormatWriter + ?Sized>(
    w: &mut W,
    data: &[u8],
) -> Result<(), ExportError> {
    let mut buf = [0u8; 64];
    for chunk in data.chunks(48) {
        let written = STANDARD
            .encode_slice(chunk, &mut buf)
            .expect("48 input bytes fit in 64 Base64 bytes");
        w.write_bytes_raw(&buf[..written])?;
    }
    Ok(())
}

/// Builds an [`ExportError::Bottom`] from a `ValueView` whose kind is `Bottom`.
#[cold]
pub(crate) fn bottom_error<V: ValueView + ?Sized>(
    value: &V,
    path: Option<&PathNode<'_>>,
) -> ExportError {
    if let Some(info) = value.bottom_info() {
        ExportError::Bottom {
            path: format_path(path),
            kind: info.kind,
            message: info.message.into_owned(),
            span: info.span,
        }
    } else {
        ExportError::Bottom {
            path: format_path(path),
            kind: BottomKind::EvalError,
            message: "_|_".to_string(),
            span: Span::dummy(),
        }
    }
}

/// Builds an [`ExportError::Incomplete`] describing a non-concrete symbolic value.
#[cold]
pub(crate) fn incomplete_error<V: ValueView + ?Sized>(
    value: &V,
    path: Option<&PathNode<'_>>,
) -> ExportError {
    let kind = value.kind();
    let detail = match kind {
        ValueKind::Top => "_".to_string(),
        ValueKind::Bool => "bool".to_string(),
        ValueKind::Int => "int".to_string(),
        ValueKind::Float => "float".to_string(),
        ValueKind::Number => "number".to_string(),
        ValueKind::String => "string".to_string(),
        ValueKind::Bytes => "bytes".to_string(),
        ValueKind::Validator => value
            .validator()
            .map_or_else(|| "validator".to_string(), |v| v.describe()),
        ValueKind::Bound => format_bounds_summary(value),
        ValueKind::Disjunction => "disjunction without default".to_string(),
        ValueKind::Bottom => "_|_".to_string(),
        ValueKind::Null => "null".to_string(),
        ValueKind::Struct if value.struct_has_pending_fields() => {
            "unresolved comprehension or dynamic field".to_string()
        }
        ValueKind::Struct => "struct".to_string(),
        ValueKind::List => "list".to_string(),
    };
    ExportError::Incomplete {
        path: format_path(path),
        kind,
        detail,
    }
}

#[expect(
    clippy::unwrap_used,
    reason = "invariant checked by the surrounding code; the message names it"
)]
fn format_bounds_summary<V: ValueView + ?Sized>(value: &V) -> String {
    let n = value.bound_len();
    if n == 0 {
        return "bound".to_string();
    }
    let mut s = String::new();
    for i in 0..n {
        if let Some((op, rhs)) = value.bound_at(i) {
            if i > 0 {
                s.push_str(" & ");
            }
            let _ = fmt::Write::write_fmt(&mut s, format_args!("{op}"));
            match rhs.kind() {
                ValueKind::Int if rhs.as_int().is_some() => {
                    let _ =
                        fmt::Write::write_fmt(&mut s, format_args!("{}", rhs.as_int().unwrap()));
                }
                ValueKind::Float if rhs.as_float().is_some() => {
                    let _ =
                        fmt::Write::write_fmt(&mut s, format_args!("{}", rhs.as_float().unwrap()));
                }
                ValueKind::String if rhs.as_str().is_some() => {
                    let _ =
                        fmt::Write::write_fmt(&mut s, format_args!("{:?}", rhs.as_str().unwrap()));
                }
                ValueKind::Null => s.push_str("null"),
                _ => s.push_str("..."),
            }
        }
    }
    s
}

/// Unwraps disjunction defaults when exporting concrete data (`JsonExporter`, `YamlExporter`,
/// `TextExporter`, or `CueExporter` in `concrete_only` mode).
///
/// Fails if a `Bottom` or a `Disjunction` without a unique default is encountered.
#[inline]
pub(crate) fn resolve_concrete_view<'a>(
    mut value: &'a dyn ValueView,
    path: Option<&PathNode<'_>>,
) -> Result<&'a dyn ValueView, ExportError> {
    loop {
        match value.kind() {
            ValueKind::Bottom => return Err(bottom_error(value, path)),
            ValueKind::Disjunction => match value.default_view() {
                Some(def) => value = def,
                None => {
                    return Err(ExportError::AmbiguousDisjunction {
                        path: format_path(path),
                    });
                }
            },
            _ => return Ok(value),
        }
    }
}

/// Verifies that skipped non-optional definitions or hidden fields do not contain hard
/// `Bottom` errors (`Conflict`, `Cycle`, `UserError`, etc.), matching Go `cue export` semantics.
///
/// Incomplete schemas (`int`, `string`, `foo!`, `BottomKind::Incomplete`) inside definitions
/// or hidden fields are allowed and skipped.
pub(crate) fn check_non_optional_bottoms<V: ValueView + ?Sized>(
    value: &V,
    path: Option<&PathNode<'_>>,
) -> Result<(), ExportError> {
    match value.kind() {
        ValueKind::Bottom => {
            if let Some(info) = value.bottom_info()
                && info.kind.is_incomplete()
            {
                return Ok(());
            }
            Err(bottom_error(value, path))
        }
        ValueKind::Struct => {
            for i in 0..value.struct_len() {
                if let Some((info, child)) = value.struct_field(i) {
                    if info.is_optional {
                        continue;
                    }
                    let child_path = PathNode::field(path, &info.label);
                    check_non_optional_bottoms(child, Some(&child_path))?;
                }
            }
            Ok(())
        }
        ValueKind::List => {
            for i in 0..value.list_len() {
                if let Some(elem) = value.list_elem(i) {
                    let elem_path = PathNode::index(path, i);
                    check_non_optional_bottoms(elem, Some(&elem_path))?;
                }
            }
            Ok(())
        }
        ValueKind::Disjunction => {
            if let Some(def) = value.default_view() {
                check_non_optional_bottoms(def, path)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rscue_core::{CueNumericOps, NumericOps, parse_cue_float, parse_cue_number};

    #[test]
    fn cue_int_small_and_big_formatting() {
        for v in [0i128, 1, -1, 42, -42, i128::MAX, i128::MIN] {
            let mut out = String::new();
            write_cue_int(&mut out, &CueInt::Small(v)).unwrap();
            assert_eq!(out, v.to_string());
        }
        let big = CueInt::Small(i128::MAX).add_int(&CueInt::Small(1));
        let mut out = String::new();
        write_cue_int(&mut out, &big).unwrap();
        assert_eq!(out, "170141183460469231731687303715884105728");
    }

    #[test]
    fn cue_float_verbatim_and_huge_exponents() {
        let cases = [
            ("1.0", "1.0"),
            ("0.0", "0.0"),
            ("1.500", "1.500"),
            ("1e-5", "0.00001"),
            (
                "1.234567890123456789012345678901234567890",
                "1.234567890123456789012345678901234567890",
            ),
        ];
        for (input, expected) in cases {
            let fl = parse_cue_float(input).unwrap();
            let mut out = String::new();
            write_cue_float(&mut out, &fl, true).unwrap();
            assert_eq!(out, expected, "input={input}");
        }

        // Whole float from int promotes to `<n>.0` when ensure_decimal = true
        let whole = CueFloat::from_cue_int(&CueInt::Small(42));
        let mut out = String::new();
        write_cue_float(&mut out, &whole, true).unwrap();
        assert_eq!(out, "42.0");

        // Scientific / huge exponent does NOT OOM and formats concisely
        for sci in ["1e20", "1e100", "1e-50", "1e100000000"] {
            let fl = parse_cue_float(sci).unwrap();
            let mut s = String::new();
            write_cue_float(&mut s, &fl, true).unwrap();
            assert!(
                s.len() < 128 && (s.contains('E') || s.contains('e') || s.contains('.')),
                "unexpected formatting for {sci}: {s}"
            );
        }

        // High-precision division retains >= 100 digits
        let ops = CueNumericOps::default();
        let third = ops
            .div_float(
                &parse_cue_number("1").unwrap(),
                &parse_cue_number("3").unwrap(),
            )
            .unwrap();
        let mut out = String::new();
        write_cue_float(&mut out, &third, true).unwrap();
        assert!(out.starts_with("0.333333333333333333333333333333"));
        assert!(out.len() >= 100);
    }

    #[test]
    fn base64_encoding_vectors() {
        let vectors: &[(&[u8], &str)] = &[
            (b"", ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg=="),
            (b"fooba", "Zm9vYmE="),
            (b"foobar", "Zm9vYmFy"),
            (b"hello", "aGVsbG8="),
            (&[0x00, 0xff], "AP8="),
            (
                b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789",
                "MDEyMzQ1Njc4OWFiY2RlZmdoaWprbG1ub3BxcnN0dXZ3eHl6QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVowMTIzNDU2Nzg5",
            ),
        ];
        for (input, expected) in vectors {
            let mut out = String::new();
            write_base64(&mut out, input).unwrap();
            assert_eq!(out, *expected);
        }
    }
}

#[cfg(test)]
mod base64_tests {
    use super::*;

    #[test]
    fn streams_standard_padded_base64() {
        let input: Vec<_> = (0..=255).cycle().take(4097).collect();
        for len in [0, 1, 2, 47, 48, 49, 4097] {
            let mut output = Vec::new();
            write_base64(&mut output, &input[..len]).unwrap();
            assert_eq!(output, STANDARD.encode(&input[..len]).as_bytes());
        }
    }
}
