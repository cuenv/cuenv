//! CUE `"strconv"` standard library package.

use std::fmt::Write as _;

use num_bigint::BigInt;
use num_traits::{Signed, Zero};
use rscue_core::num::{CueFloat, CueInt, parse_cue_float, parse_cue_number};
use rscue_core::value::{
    BottomKind, MaterializedValue, ValidatorConstraint, ValidatorError, ValueKind, ValueView,
};

use crate::helpers::{
    check_not_bottom, is_incomplete_kind, require_bool, require_f64, require_i64, require_int,
    require_str, unwrap_default,
};
use crate::traits::{
    DefaultStdlibPackage, StdlibPackage, ZeroArgValidatorBuiltin, ZeroArgValidatorBuiltinNewArgs,
};

/// Builds the `"strconv"` standard library package.
pub fn build_package() -> impl StdlibPackage {
    DefaultStdlibPackage::new("strconv")
        .with_const("IntSize", MaterializedValue::int(64))
        .with_fn("Atoi", 1..=1, atoi)
        .with_fn("FormatBool", 1..=1, format_bool)
        .with_fn("FormatFloat", 4..=4, format_float)
        .with_fn("FormatInt", 2..=2, format_int)
        .with_fn("FormatUint", 2..=2, format_uint)
        .with_builtin(ZeroArgValidatorBuiltin::new(
            ZeroArgValidatorBuiltinNewArgs {
                package_path: "strconv",
                symbol: "IsGraphic",
                constraint: RunePredValidator { graphic: true },
                error_on_direct_false: false,
            },
        ))
        .with_builtin(ZeroArgValidatorBuiltin::new(
            ZeroArgValidatorBuiltinNewArgs {
                package_path: "strconv",
                symbol: "IsPrint",
                constraint: RunePredValidator { graphic: false },
                error_on_direct_false: false,
            },
        ))
        .with_builtin(ParseBoolBuiltin)
        .with_fn("ParseFloat", 2..=2, parse_float)
        .with_fn("ParseInt", 3..=3, parse_int)
        .with_fn("ParseNumber", 1..=1, parse_number)
        .with_fn("ParseUint", 3..=3, parse_uint)
        .with_fn("Quote", 1..=1, quote)
        .with_fn("QuoteToASCII", 1..=1, quote_to_ascii)
        .with_fn("QuoteToGraphic", 1..=1, quote_to_graphic)
        .with_fn("QuoteRune", 1..=1, quote_rune)
        .with_fn("QuoteRuneToASCII", 1..=1, quote_rune_to_ascii)
        .with_fn("QuoteRuneToGraphic", 1..=1, quote_rune_to_graphic)
        .with_fn("Unquote", 1..=1, unquote)
}

#[derive(Debug)]
struct ParseBoolBuiltin;

impl rscue_core::value::ValidatorFn for ParseBoolBuiltin {
    fn name(&self) -> &str {
        "strconv.ParseBool"
    }

    fn call(&self, args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
        match args {
            [] => Ok(MaterializedValue::Validator(std::sync::Arc::new(
                ParseBoolValidator,
            ))),
            [arg] => {
                let s = require_str(*arg, "strconv.ParseBool")?;
                Ok(MaterializedValue::Bool(Some(parse_go_bool(s)?)))
            }
            _ => Err(ValidatorError::new(
                BottomKind::EvalError,
                format!(
                    "expected 0 or 1 arguments in call to strconv.ParseBool, got {}",
                    args.len()
                ),
            )),
        }
    }

    fn as_validator(
        &self,
        args: &[&dyn ValueView],
    ) -> Result<std::sync::Arc<dyn ValidatorConstraint>, ValidatorError> {
        if !args.is_empty() {
            return Err(ValidatorError::new(
                BottomKind::EvalError,
                "strconv.ParseBool validator takes 0 arguments",
            ));
        }
        Ok(std::sync::Arc::new(ParseBoolValidator))
    }
}

impl crate::traits::BuiltinFn for ParseBoolBuiltin {
    fn symbol_name(&self) -> &str {
        "ParseBool"
    }

    fn package_path(&self) -> &str {
        "strconv"
    }

    fn mode(&self) -> crate::traits::BuiltinMode {
        crate::traits::BuiltinMode::Validator
    }

    fn arity(&self) -> (usize, usize) {
        (0, 1)
    }

    fn zero_arg_validator(&self) -> Option<std::sync::Arc<dyn ValidatorConstraint>> {
        Some(std::sync::Arc::new(ParseBoolValidator))
    }
}

#[derive(Debug)]
struct ParseBoolValidator;

impl ValidatorConstraint for ParseBoolValidator {
    fn name(&self) -> &str {
        "strconv.ParseBool"
    }

    fn expected_kind(&self) -> ValueKind {
        ValueKind::String
    }

    fn validate(&self, value: &dyn ValueView) -> Result<(), ValidatorError> {
        let s = require_str(value, "strconv.ParseBool")?;
        parse_go_bool(s).map(|_| ())
    }

    fn describe(&self) -> String {
        "strconv.ParseBool()".to_string()
    }
}

#[derive(Debug)]
struct RunePredValidator {
    graphic: bool,
}

impl ValidatorConstraint for RunePredValidator {
    fn name(&self) -> &str {
        if self.graphic {
            "strconv.IsGraphic"
        } else {
            "strconv.IsPrint"
        }
    }

    fn expected_kind(&self) -> ValueKind {
        ValueKind::Int
    }

    fn validate(&self, value: &dyn ValueView) -> Result<(), ValidatorError> {
        let r = require_i64(value, self.name())?;
        let Ok(u) = u32::try_from(r) else {
            return Err(ValidatorError::conflict(format!("invalid rune {r}")));
        };
        let Some(ch) = char::from_u32(u) else {
            return Err(ValidatorError::conflict(format!("invalid rune {r}")));
        };
        let ok = if self.graphic {
            is_go_graphic(ch)
        } else {
            is_go_print(ch)
        };
        if ok {
            Ok(())
        } else {
            Err(ValidatorError::conflict(format!(
                "rune U+{u:04X} does not satisfy {}",
                self.name()
            )))
        }
    }

    fn describe(&self) -> String {
        format!("{}()", self.name())
    }
}

fn parse_go_bool(s: &str) -> Result<bool, ValidatorError> {
    match s {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Ok(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Ok(false),
        _ => Err(ValidatorError::new(
            BottomKind::EvalError,
            format!("strconv.ParseBool: parsing {s:?}: invalid syntax"),
        )),
    }
}

fn atoi(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strconv.Atoi")?;
    let val = parse_go_int(ParseGoIntArgs {
        s,
        base: 10,
        bit_size: 0,
        signed: true,
    })?;
    Ok(MaterializedValue::Int(Some(val)))
}

fn parse_int(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strconv.ParseInt s")?;
    let base = require_i64(args[1], "strconv.ParseInt base")?;
    let bit_size = require_i64(args[2], "strconv.ParseInt bitSize")?;
    let val = parse_go_int(ParseGoIntArgs {
        s,
        base,
        bit_size,
        signed: true,
    })?;
    Ok(MaterializedValue::Int(Some(val)))
}

fn parse_uint(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strconv.ParseUint s")?;
    let base = require_i64(args[1], "strconv.ParseUint base")?;
    let bit_size = require_i64(args[2], "strconv.ParseUint bitSize")?;
    let val = parse_go_int(ParseGoIntArgs {
        s,
        base,
        bit_size,
        signed: false,
    })?;
    Ok(MaterializedValue::Int(Some(val)))
}

struct ParseGoIntArgs<'a0> {
    s: &'a0 str,
    base: i64,
    bit_size: i64,
    signed: bool,
}

fn parse_go_int(
    ParseGoIntArgs {
        s,
        base,
        bit_size,
        signed,
    }: ParseGoIntArgs<'_>,
) -> Result<CueInt, ValidatorError> {
    if bit_size < 0 {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            format!("strconv: invalid bitSize {bit_size}"),
        ));
    }
    if base != 0 && !(2..=36).contains(&base) {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            format!("strconv: invalid base {base}"),
        ));
    }
    if s.is_empty() {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            "strconv: empty string",
        ));
    }

    let (neg, rest) = if let Some(r) = s.strip_prefix('-') {
        if !signed {
            return Err(ValidatorError::new(
                BottomKind::EvalError,
                format!("strconv.ParseUint: negative value {s:?}"),
            ));
        }
        (true, r)
    } else if let Some(r) = s.strip_prefix('+') {
        (false, r)
    } else {
        (false, s)
    };
    if rest.is_empty() {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            format!("strconv: invalid syntax {s:?}"),
        ));
    }

    let (actual_base, digits, allow_underscores) = if base == 0 {
        if let Some(h) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
            (16u32, h, true)
        } else if let Some(o) = rest.strip_prefix("0o").or_else(|| rest.strip_prefix("0O")) {
            (8u32, o, true)
        } else if let Some(b) = rest.strip_prefix("0b").or_else(|| rest.strip_prefix("0B")) {
            (2u32, b, true)
        } else if rest.starts_with('0') && rest != "0" {
            (8u32, &rest[1..], true)
        } else {
            (10u32, rest, true)
        }
    } else {
        (u32::try_from(base).unwrap_or(0), rest, false)
    };

    let clean = if allow_underscores {
        strip_go_underscores(digits, actual_base).ok_or_else(|| {
            ValidatorError::new(
                BottomKind::EvalError,
                format!("strconv: invalid syntax {s:?}"),
            )
        })?
    } else {
        if digits.is_empty() || !digits.bytes().all(|b| (b as char).is_digit(actual_base)) {
            return Err(ValidatorError::new(
                BottomKind::EvalError,
                format!("strconv: invalid syntax {s:?}"),
            ));
        }
        digits.to_string()
    };

    let big = BigInt::parse_bytes(clean.as_bytes(), actual_base).ok_or_else(|| {
        ValidatorError::new(
            BottomKind::EvalError,
            format!("strconv: invalid syntax {s:?}"),
        )
    })?;
    let signed_val = if neg { -big } else { big };

    if bit_size > 0 {
        let bits = u64::try_from(bit_size).unwrap_or(0);
        if signed {
            let bl = signed_val.bits();
            if bl >= bits {
                // Only valid if negative and == -2^(bits-1)
                if !(signed_val.is_negative() && (&signed_val + BigInt::from(1u8)).bits() < bits) {
                    return Err(ValidatorError::new(
                        BottomKind::EvalError,
                        format!("strconv: value {s:?} out of range for int{bit_size}"),
                    ));
                }
            }
        } else if signed_val.bits() > bits {
            return Err(ValidatorError::new(
                BottomKind::EvalError,
                format!("strconv: value {s:?} out of range for uint{bit_size}"),
            ));
        }
    }

    Ok(CueInt::from_bigint(signed_val))
}

fn strip_go_underscores(digits: &str, base: u32) -> Option<String> {
    if digits.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(digits.len());
    let mut prev_underscore = false;
    let bytes = digits.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'_' {
            if prev_underscore || i + 1 == bytes.len() {
                return None;
            }
            if i == 0 && base == 10 {
                return None;
            }
            prev_underscore = true;
        } else if (b as char).is_digit(base) {
            out.push(b as char);
            prev_underscore = false;
        } else {
            return None;
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "float and counter conversions here are intentional and bounded"
)]
fn parse_float(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strconv.ParseFloat s")?;
    let bit_size = require_i64(args[1], "strconv.ParseFloat bitSize")?;
    if bit_size != 32 && bit_size != 64 {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            format!("strconv.ParseFloat: invalid bitSize {bit_size}"),
        ));
    }
    let clean: String = if s.contains('_') {
        s.chars().filter(|&c| c != '_').collect()
    } else {
        s.to_string()
    };
    let val: f64 = if let Some(parsed) = parse_hex_float(&clean) {
        if bit_size == 32 {
            f64::from(parsed as f32)
        } else {
            parsed
        }
    } else if bit_size == 32 {
        clean.parse::<f32>().map(f64::from).map_err(|_| {
            ValidatorError::new(
                BottomKind::EvalError,
                format!("strconv.ParseFloat: invalid syntax {s:?}"),
            )
        })?
    } else {
        clean.parse::<f64>().map_err(|_| {
            ValidatorError::new(
                BottomKind::EvalError,
                format!("strconv.ParseFloat: invalid syntax {s:?}"),
            )
        })?
    };
    if !val.is_finite() {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            format!("strconv.ParseFloat: non-finite float {s:?}"),
        ));
    }
    let formatted = if bit_size == 32 {
        format!("{}", val as f32)
    } else {
        format!("{val}")
    };
    let mut cue_s = formatted;
    if !cue_s.contains(['.', 'e', 'E']) {
        cue_s.push_str(".0");
    }
    let fl = parse_cue_float(&cue_s).unwrap_or_else(|_| CueFloat::from_cue_int(&CueInt::Small(0)));
    Ok(MaterializedValue::Float(Some(fl)))
}

fn parse_hex_float(s: &str) -> Option<f64> {
    let (neg, rest) = if let Some(r) = s.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = s.strip_prefix('+') {
        (false, r)
    } else {
        (false, s)
    };
    let body = rest
        .strip_prefix("0x")
        .or_else(|| rest.strip_prefix("0X"))?;
    let (mant_str, exp_str) = body.split_once(['p', 'P'])?;
    let exp: i32 = exp_str.parse().ok()?;
    let (int_hex, frac_hex) = match mant_str.split_once('.') {
        Some((i, f)) => (i, f),
        None => (mant_str, ""),
    };
    if int_hex.is_empty() && frac_hex.is_empty() {
        return None;
    }
    let mut mant = 0.0f64;
    for b in int_hex.bytes() {
        let d = f64::from((b as char).to_digit(16)?);
        mant = mant.mul_add(16.0, d);
    }
    let mut scale = 1.0f64 / 16.0;
    for b in frac_hex.bytes() {
        let d = f64::from((b as char).to_digit(16)?);
        mant = d.mul_add(scale, mant);
        scale /= 16.0;
    }
    let res = mant * (2.0f64).powi(exp);
    Some(if neg { -res } else { res })
}

fn parse_number(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strconv.ParseNumber s")?;
    let num = parse_cue_number(s).map_err(|e| {
        ValidatorError::new(BottomKind::EvalError, format!("strconv.ParseNumber: {e}"))
    })?;
    Ok(match num {
        rscue_core::num::CueNumber::Int(i) => MaterializedValue::Int(Some(i)),
        rscue_core::num::CueNumber::Float(f) => MaterializedValue::Float(Some(f)),
    })
}

fn format_bool(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let b = require_bool(args[0], "strconv.FormatBool")?;
    Ok(MaterializedValue::string(if b { "true" } else { "false" }))
}

fn format_int(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let i = require_int(args[0], "strconv.FormatInt i")?;
    let base = require_i64(args[1], "strconv.FormatInt base")?;
    format_bigint_base(i.as_bigint().as_ref(), base).map(MaterializedValue::string)
}

fn format_uint(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let i = require_int(args[0], "strconv.FormatUint i")?;
    let base = require_i64(args[1], "strconv.FormatUint base")?;
    let bi = i.as_bigint();
    if bi.is_negative() {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            "strconv.FormatUint: negative integer",
        ));
    }
    format_bigint_base(bi.as_ref(), base).map(MaterializedValue::string)
}

fn format_bigint_base(val: &BigInt, base: i64) -> Result<String, ValidatorError> {
    const DIGITS: &[u8; 62] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";

    if !(2..=62).contains(&base) {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            format!("strconv: illegal base {base}"),
        ));
    }
    if val.is_zero() {
        return Ok("0".to_string());
    }
    let neg = val.is_negative();
    let mut n = val.abs();
    let radix = BigInt::from(base);
    let mut chars = Vec::new();
    while !n.is_zero() {
        let rem = &n % &radix;
        let idx: usize = (&rem).try_into().unwrap_or(0);
        chars.push(DIGITS[idx] as char);
        n /= &radix;
    }
    if neg {
        chars.push('-');
    }
    chars.reverse();
    Ok(chars.into_iter().collect())
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "float and counter conversions here are intentional and bounded"
)]
fn format_float(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let f = require_f64(args[0], "strconv.FormatFloat f")?;
    let fmt_v = unwrap_default(args[1]);
    check_not_bottom(fmt_v)?;
    let fmt_byte: u8 = match fmt_v.kind() {
        ValueKind::String => {
            let s = fmt_v.as_str().ok_or_else(|| {
                ValidatorError::incomplete("incomplete fmt in strconv.FormatFloat")
            })?;
            if s.len() != 1 {
                return Err(ValidatorError::new(
                    BottomKind::EvalError,
                    "strconv.FormatFloat: expected single character string",
                ));
            }
            s.as_bytes()[0]
        }
        ValueKind::Int => {
            let n = require_i64(fmt_v, "strconv.FormatFloat fmt")?;
            if !(0..=255).contains(&n) {
                return Err(ValidatorError::new(
                    BottomKind::EvalError,
                    format!("strconv.FormatFloat: format value {n} out of range"),
                ));
            }
            u8::try_from(n).unwrap_or(0)
        }
        k if is_incomplete_kind(k) => {
            return Err(ValidatorError::incomplete(
                "incomplete fmt in strconv.FormatFloat",
            ));
        }
        k => {
            return Err(ValidatorError::new(
                BottomKind::EvalError,
                format!("strconv.FormatFloat: unexpected fmt kind {k:?}"),
            ));
        }
    };
    let prec = require_i64(args[2], "strconv.FormatFloat prec")?;
    let bit_size = require_i64(args[3], "strconv.FormatFloat bitSize")?;
    if bit_size != 32 && bit_size != 64 {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            format!("strconv.FormatFloat: invalid bitSize {bit_size}"),
        ));
    }
    let val = if bit_size == 32 {
        f64::from(f as f32)
    } else {
        f
    };

    let res = match fmt_byte {
        b'f' => {
            if prec < 0 {
                format!("{val}")
            } else {
                format!("{val:.*}", usize::try_from(prec).unwrap_or(0))
            }
        }
        b'e' => {
            if prec < 0 {
                format_go_exp(val, 'e', 6)
            } else {
                format_go_exp(val, 'e', usize::try_from(prec).unwrap_or(0))
            }
        }
        b'E' => {
            if prec < 0 {
                format_go_exp(val, 'E', 6)
            } else {
                format_go_exp(val, 'E', usize::try_from(prec).unwrap_or(0))
            }
        }
        b'g' | b'G' => format_go_g(
            val,
            if fmt_byte == b'G' {
                Upper::Yes
            } else {
                Upper::No
            },
            prec,
        ),
        b'b' => format_go_binary_float(val),
        b'x' | b'X' => format_go_hex_float(
            val,
            if fmt_byte == b'X' {
                Upper::Yes
            } else {
                Upper::No
            },
        ),
        other => {
            return Err(ValidatorError::new(
                BottomKind::EvalError,
                format!("strconv.FormatFloat: unknown format '{}'", other as char),
            ));
        }
    };
    Ok(MaterializedValue::string(res))
}

fn format_go_exp(val: f64, e_char: char, prec: usize) -> String {
    let raw = if e_char == 'E' {
        format!("{val:.prec$E}")
    } else {
        format!("{val:.prec$e}")
    };
    // Pad exponent to at least 2 digits with explicit sign like Go (`1.23e+04`).
    if let Some((mant, exp)) = raw.split_once(e_char) {
        let (sign, digits) = if let Some(d) = exp.strip_prefix('-') {
            ('-', d)
        } else if let Some(d) = exp.strip_prefix('+') {
            ('+', d)
        } else {
            ('+', exp)
        };
        let exp_num: i32 = digits.parse().unwrap_or(0);
        format!("{mant}{e_char}{sign}{exp_num:02}")
    } else {
        raw
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Upper {
    Yes,
    No,
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "float and counter conversions here are intentional and bounded"
)]
fn format_go_g(val: f64, upper: Upper, prec: i64) -> String {
    let upper = matches!(upper, Upper::Yes);
    if val == 0.0 {
        return if val.is_sign_negative() {
            "-0".to_string()
        } else {
            "0".to_string()
        };
    }
    if prec < 0 {
        let s = format!("{val}");
        return if upper { s.replace('e', "E") } else { s };
    }
    let sig = usize::try_from(prec.max(1)).unwrap_or(0);
    let abs = val.abs();
    let exp = abs.log10().floor() as i32;
    if exp < -4 || exp >= i32::try_from(sig).unwrap_or(i32::MAX) {
        let e_char = if upper { 'E' } else { 'e' };
        let raw = format_go_exp(val, e_char, sig.saturating_sub(1));
        if let Some((mant, rest)) = raw.split_once(e_char) {
            let trimmed = trim_trailing_zeros(mant);
            format!("{trimmed}{e_char}{rest}")
        } else {
            raw
        }
    } else {
        let frac_digits =
            usize::try_from((i32::try_from(sig).unwrap_or(i32::MAX) - 1 - exp).max(0)).unwrap_or(0);
        let raw = format!("{val:.frac_digits$}");
        trim_trailing_zeros(&raw)
    }
}

fn trim_trailing_zeros(s: &str) -> String {
    if !s.contains('.') {
        return s.to_string();
    }
    let mut out = s.trim_end_matches('0').to_string();
    if out.ends_with('.') {
        out.pop();
    }
    out
}

fn format_go_binary_float(val: f64) -> String {
    let bits = val.to_bits();
    let neg = (bits >> 63) != 0;
    let exp_bits = ((bits >> 52) & 0x7ff) as i32;
    let frac = bits & ((1u64 << 52) - 1);
    if val == 0.0 {
        return if neg {
            "-0p+0".to_string()
        } else {
            "0p+0".to_string()
        };
    }
    let (mant, exp) = if exp_bits == 0 {
        (frac, 1 - 1023 - 52)
    } else {
        (frac | (1u64 << 52), exp_bits - 1023 - 52)
    };
    let sign = if neg { "-" } else { "" };
    format!("{sign}{mant}p{exp:+}")
}

fn format_go_hex_float(val: f64, upper: Upper) -> String {
    let upper = matches!(upper, Upper::Yes);
    let bits = val.to_bits();
    let neg = (bits >> 63) != 0;
    let exp_bits = ((bits >> 52) & 0x7ff) as i32;
    let frac = bits & ((1u64 << 52) - 1);
    let prefix = if upper { "0X" } else { "0x" };
    let p_char = if upper { 'P' } else { 'p' };
    let sign = if neg { "-" } else { "" };
    if val == 0.0 {
        return format!("{sign}{prefix}0{p_char}+00");
    }
    let (lead, exp) = if exp_bits == 0 {
        ('0', 1 - 1023)
    } else {
        ('1', exp_bits - 1023)
    };
    let mut hex_frac = if upper {
        format!("{frac:013X}")
    } else {
        format!("{frac:013x}")
    };
    while hex_frac.ends_with('0') {
        hex_frac.pop();
    }
    if hex_frac.is_empty() {
        format!("{sign}{prefix}{lead}{p_char}{exp:+03}")
    } else {
        format!("{sign}{prefix}{lead}.{hex_frac}{p_char}{exp:+03}")
    }
}

fn is_go_print(c: char) -> bool {
    !c.is_control() && (c == ' ' || !c.is_whitespace())
}

fn is_go_graphic(c: char) -> bool {
    !c.is_control() && !c.is_whitespace()
}

struct EscapeGoCharArgs<'a0> {
    c: char,
    out: &'a0 mut String,
    ascii_only: bool,
    graphic: bool,
    quote_char: char,
}

fn escape_go_char(
    EscapeGoCharArgs {
        c,
        out,
        ascii_only,
        graphic,
        quote_char,
    }: EscapeGoCharArgs<'_>,
) {
    if c == quote_char || c == '\\' {
        out.push('\\');
        out.push(c);
        return;
    }
    let printable = if graphic {
        is_go_graphic(c)
    } else {
        is_go_print(c)
    };
    if printable && (!ascii_only || c.is_ascii()) {
        out.push(c);
        return;
    }
    match c {
        '\x07' => out.push_str("\\a"),
        '\x08' => out.push_str("\\b"),
        '\x0c' => out.push_str("\\f"),
        '\n' => out.push_str("\\n"),
        '\r' => out.push_str("\\r"),
        '\t' => out.push_str("\\t"),
        '\x0b' => out.push_str("\\v"),
        _ => {
            let code = c as u32;
            if code < 0x100 {
                let _ = write!(out, "\\x{code:02x}");
            } else if code < 0x10000 {
                let _ = write!(out, "\\u{code:04x}");
            } else {
                let _ = write!(out, "\\U{code:08x}");
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AsciiOnly {
    Yes,
    No,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Graphic {
    Yes,
    No,
}

fn quote_with(s: &str, ascii_only: AsciiOnly, graphic: Graphic) -> String {
    let ascii_only = matches!(ascii_only, AsciiOnly::Yes);
    let graphic = matches!(graphic, Graphic::Yes);
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        escape_go_char(EscapeGoCharArgs {
            c: ch,
            out: &mut out,
            ascii_only,
            graphic,
            quote_char: '"',
        });
    }
    out.push('"');
    out
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn quote_rune_with(
    r: i64,
    ascii_only: AsciiOnly,
    graphic: Graphic,
) -> Result<String, ValidatorError> {
    let ascii_only = matches!(ascii_only, AsciiOnly::Yes);
    let graphic = matches!(graphic, Graphic::Yes);
    let ch = u32::try_from(r)
        .ok()
        .and_then(char::from_u32)
        .unwrap_or('\u{FFFD}');
    let mut out = String::new();
    out.push('\'');
    escape_go_char(EscapeGoCharArgs {
        c: ch,
        out: &mut out,
        ascii_only,
        graphic,
        quote_char: '\'',
    });
    out.push('\'');
    Ok(out)
}

fn quote(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strconv.Quote")?;
    Ok(MaterializedValue::string(quote_with(
        s,
        AsciiOnly::No,
        Graphic::No,
    )))
}

fn quote_to_ascii(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strconv.QuoteToASCII")?;
    Ok(MaterializedValue::string(quote_with(
        s,
        AsciiOnly::Yes,
        Graphic::No,
    )))
}

fn quote_to_graphic(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strconv.QuoteToGraphic")?;
    Ok(MaterializedValue::string(quote_with(
        s,
        AsciiOnly::No,
        Graphic::Yes,
    )))
}

fn quote_rune(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let r = require_i64(args[0], "strconv.QuoteRune")?;
    quote_rune_with(r, AsciiOnly::No, Graphic::No).map(MaterializedValue::string)
}

fn quote_rune_to_ascii(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let r = require_i64(args[0], "strconv.QuoteRuneToASCII")?;
    quote_rune_with(r, AsciiOnly::Yes, Graphic::No).map(MaterializedValue::string)
}

fn quote_rune_to_graphic(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let r = require_i64(args[0], "strconv.QuoteRuneToGraphic")?;
    quote_rune_with(r, AsciiOnly::No, Graphic::Yes).map(MaterializedValue::string)
}

fn unquote(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "strconv.Unquote")?;
    unquote_cue_literal(s).map(MaterializedValue::string)
}

fn unquote_cue_literal(s: &str) -> Result<String, ValidatorError> {
    let err = || {
        ValidatorError::new(
            BottomKind::EvalError,
            format!("strconv.Unquote: invalid syntax {s:?}"),
        )
    };
    if s.len() < 2 {
        return Err(err());
    }
    if s.starts_with('`') && s.ends_with('`') {
        let inner = &s[1..s.len() - 1];
        if inner.contains('`') {
            return Err(err());
        }
        return Ok(inner.replace('\r', ""));
    }
    let quote_ch = if s.starts_with('"') && s.ends_with('"') {
        '"'
    } else if s.starts_with('\'') && s.ends_with('\'') {
        '\''
    } else {
        return Err(err());
    };
    let inner = &s[1..s.len() - 1];
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == quote_ch || ch == '\n' {
            return Err(err());
        }
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        let esc = chars.next().ok_or_else(err)?;
        match esc {
            'a' => out.push('\x07'),
            'b' => out.push('\x08'),
            'f' => out.push('\x0c'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'v' => out.push('\x0b'),
            '\\' => out.push('\\'),
            '/' => out.push('/'),
            '"' => out.push('"'),
            '\'' => out.push('\''),
            'x' => {
                let code = read_hex(&mut chars, 2).ok_or_else(err)?;
                out.push(char::from_u32(code).ok_or_else(err)?);
            }
            'u' => {
                let code = read_hex(&mut chars, 4).ok_or_else(err)?;
                out.push(char::from_u32(code).ok_or_else(err)?);
            }
            'U' => {
                let code = read_hex(&mut chars, 8).ok_or_else(err)?;
                out.push(char::from_u32(code).ok_or_else(err)?);
            }
            '0'..='7' => {
                let mut val = esc as u32 - '0' as u32;
                for _ in 0..2 {
                    let next = chars.next().ok_or_else(err)?;
                    if !('0'..='7').contains(&next) {
                        return Err(err());
                    }
                    val = val * 8 + (next as u32 - '0' as u32);
                }
                if val > 255 {
                    return Err(err());
                }
                out.push(char::from_u32(val).ok_or_else(err)?);
            }
            _ => return Err(err()),
        }
    }
    Ok(out)
}

fn read_hex(chars: &mut std::iter::Peekable<std::str::Chars<'_>>, count: usize) -> Option<u32> {
    let mut val = 0u32;
    for _ in 0..count {
        let ch = chars.next()?;
        let d = ch.to_digit(16)?;
        val = val * 16 + d;
    }
    Some(val)
}
