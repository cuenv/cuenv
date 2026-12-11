//! CUE `"math"` standard library package.

use std::cmp::Ordering;
use std::sync::Arc;

use bigdecimal::BigDecimal;
use num_bigint::BigInt;
use num_traits::{Signed, Zero};
use rescue_core::num::{CueFloat, CueInt, CueNumber, CueNumericOps, NumericOps, parse_cue_float};
use rescue_core::value::{
    BottomKind, MaterializedValue, ValidatorConstraint, ValidatorError, ValueKind, ValueView,
};

use crate::helpers::{f64_to_cue_value, require_f64, require_i64, require_int, require_number};
use crate::traits::{
    DefaultStdlibPackage, ParameterizedValidatorBuiltin, StdlibPackage, ZeroArgValidatorBuiltin,
};

fn float_const(s: &str) -> MaterializedValue {
    MaterializedValue::Float(Some(parse_cue_float(s).expect("valid constant")))
}

/// Builds the `"math"` standard library package.
pub fn build_package() -> impl StdlibPackage {
    DefaultStdlibPackage::new("math")
        // Mathematical constants (60+ decimal digits matching Go CUE)
        .with_const("E", float_const("2.71828182845904523536028747135266249775724709369995957496696763"))
        .with_const("Pi", float_const("3.14159265358979323846264338327950288419716939937510582097494459"))
        .with_const("Phi", float_const("1.61803398874989484820458683436563811772030917980576286213544861"))
        .with_const("Sqrt2", float_const("1.41421356237309504880168872420969807856967187537694807317667974"))
        .with_const("SqrtE", float_const("1.64872127070012814684865078781416357165377610071014801157507931"))
        .with_const("SqrtPi", float_const("1.77245385090551602729816748334114518279754945612238712821380779"))
        .with_const("SqrtPhi", float_const("1.27201964951406896425242246173749149171560804184009624861664038"))
        .with_const("Ln2", float_const("0.693147180559945309417232121458176568075500134360255254120680009"))
        .with_const("Log2E", float_const("1.442695040888963407359924681001892137426645954152985934135449408"))
        .with_const("Ln10", float_const("2.3025850929940456840179914546843642076011014886287729760333278"))
        .with_const("Log10E", float_const("0.43429448190325182765112891891660508229439700580366656611445378"))
        // Rounding / big constants from Go CUE `math`
        .with_const("MaxExp", MaterializedValue::int(2_147_483_647))
        .with_const("MinExp", MaterializedValue::int(-2_147_483_648))
        .with_const("MaxPrec", MaterializedValue::int(4_294_967_295))
        .with_const("ToNearestEven", MaterializedValue::int(0))
        .with_const("ToNearestAway", MaterializedValue::int(1))
        .with_const("ToZero", MaterializedValue::int(2))
        .with_const("AwayFromZero", MaterializedValue::int(3))
        .with_const("ToNegativeInf", MaterializedValue::int(4))
        .with_const("ToPositiveInf", MaterializedValue::int(5))
        .with_const("Below", MaterializedValue::int(-1))
        .with_const("Exact", MaterializedValue::int(0))
        .with_const("Above", MaterializedValue::int(1))
        .with_const("MaxBase", MaterializedValue::int(62))
        // Integer limit constants
        .with_const("MaxInt8", MaterializedValue::int(i8::MAX as i64))
        .with_const("MinInt8", MaterializedValue::int(i8::MIN as i64))
        .with_const("MaxInt16", MaterializedValue::int(i16::MAX as i64))
        .with_const("MinInt16", MaterializedValue::int(i16::MIN as i64))
        .with_const("MaxInt32", MaterializedValue::int(i32::MAX as i64))
        .with_const("MinInt32", MaterializedValue::int(i32::MIN as i64))
        .with_const("MaxInt64", MaterializedValue::int(i64::MAX))
        .with_const("MinInt64", MaterializedValue::int(i64::MIN))
        .with_const("MaxUint8", MaterializedValue::int(u8::MAX as i64))
        .with_const("MaxUint16", MaterializedValue::int(u16::MAX as i64))
        .with_const("MaxUint32", MaterializedValue::int(u32::MAX as i64))
        .with_const("MaxUint64", MaterializedValue::Int(Some(CueInt::Small(u64::MAX as i128))))
        // Arbitrary-precision exact decimal / integer operations
        .with_fn("Abs", 1, 1, abs_val)
        .with_fn("Copysign", 2, 2, copysign)
        .with_fn("Dim", 2, 2, dim)
        .with_fn("Floor", 1, 1, floor_val)
        .with_fn("Ceil", 1, 1, ceil_val)
        .with_fn("Trunc", 1, 1, trunc_val)
        .with_fn("Round", 1, 1, round_val)
        .with_fn("RoundToEven", 1, 1, round_to_even)
        .with_fn("Jacobi", 2, 2, jacobi)
        .with_fn("Max", 2, 2, max_val)
        .with_fn("Min", 2, 2, min_val)
        .with_fn("Pow10", 1, 1, pow10)
        .with_builtin(ParameterizedValidatorBuiltin::new(
            "math",
            "MultipleOf",
            1,
            false,
            |args| {
                let divisor = require_number(args[0], "math.MultipleOf divisor")?;
                if is_number_zero(&divisor) {
                    return Err(ValidatorError::new(
                        BottomKind::EvalError,
                        "division by zero in math.MultipleOf",
                    ));
                }
                Ok(Arc::new(MultipleOfValidator { divisor }))
            },
        ))
        .with_builtin(ZeroArgValidatorBuiltin::new(
            "math",
            "Signbit",
            SignbitValidator,
            false,
        ))
        // Transcendental & IEEE float64 operations
        .with_fn("Acos", 1, 1, |a| unary_f64(a, "math.Acos", f64::acos))
        .with_fn("Acosh", 1, 1, |a| unary_f64(a, "math.Acosh", f64::acosh))
        .with_fn("Asin", 1, 1, |a| unary_f64(a, "math.Asin", f64::asin))
        .with_fn("Asinh", 1, 1, |a| unary_f64(a, "math.Asinh", f64::asinh))
        .with_fn("Atan", 1, 1, |a| unary_f64(a, "math.Atan", f64::atan))
        .with_fn("Atan2", 2, 2, |a| {
            let y = require_f64(a[0], "math.Atan2 y")?;
            let x = require_f64(a[1], "math.Atan2 x")?;
            f64_to_cue_value(y.atan2(x), "math.Atan2")
        })
        .with_fn("Atanh", 1, 1, |a| unary_f64(a, "math.Atanh", f64::atanh))
        .with_fn("Cbrt", 1, 1, |a| unary_f64(a, "math.Cbrt", f64::cbrt))
        .with_fn("Cos", 1, 1, |a| unary_f64(a, "math.Cos", f64::cos))
        .with_fn("Cosh", 1, 1, |a| unary_f64(a, "math.Cosh", f64::cosh))
        .with_fn("Exp", 1, 1, |a| unary_f64(a, "math.Exp", f64::exp))
        .with_fn("Exp2", 1, 1, |a| unary_f64(a, "math.Exp2", f64::exp2))
        .with_fn("Expm1", 1, 1, |a| unary_f64(a, "math.Expm1", f64::exp_m1))
        .with_fn("Hypot", 2, 2, |a| {
            let p = require_f64(a[0], "math.Hypot p")?;
            let q = require_f64(a[1], "math.Hypot q")?;
            f64_to_cue_value(p.hypot(q), "math.Hypot")
        })
        .with_fn("Ilogb", 1, 1, ilogb)
        .with_fn("Ldexp", 2, 2, ldexp)
        .with_fn("Log", 1, 1, |a| unary_f64(a, "math.Log", f64::ln))
        .with_fn("Log10", 1, 1, |a| unary_f64(a, "math.Log10", f64::log10))
        .with_fn("Log1p", 1, 1, |a| unary_f64(a, "math.Log1p", f64::ln_1p))
        .with_fn("Log2", 1, 1, |a| unary_f64(a, "math.Log2", f64::log2))
        .with_fn("Logb", 1, 1, logb)
        .with_fn("Mod", 2, 2, |a| {
            let x = require_f64(a[0], "math.Mod x")?;
            let y = require_f64(a[1], "math.Mod y")?;
            f64_to_cue_value(x % y, "math.Mod")
        })
        .with_fn("Pow", 2, 2, pow_val)
        .with_fn("Remainder", 2, 2, ieee_remainder)
        .with_fn("Sin", 1, 1, |a| unary_f64(a, "math.Sin", f64::sin))
        .with_fn("Sinh", 1, 1, |a| unary_f64(a, "math.Sinh", f64::sinh))
        .with_fn("Sqrt", 1, 1, |a| unary_f64(a, "math.Sqrt", f64::sqrt))
        .with_fn("Tan", 1, 1, |a| unary_f64(a, "math.Tan", f64::tan))
        .with_fn("Tanh", 1, 1, |a| unary_f64(a, "math.Tanh", f64::tanh))
}

#[derive(Debug)]
struct MultipleOfValidator {
    divisor: CueNumber,
}

impl ValidatorConstraint for MultipleOfValidator {
    fn name(&self) -> &str {
        "math.MultipleOf"
    }

    fn expected_kind(&self) -> ValueKind {
        ValueKind::Number
    }

    fn validate(&self, value: &dyn ValueView) -> Result<(), ValidatorError> {
        let x = require_number(value, "math.MultipleOf")?;
        if is_exact_multiple(&x, &self.divisor)? {
            Ok(())
        } else {
            Err(ValidatorError::conflict(format!(
                "{x} is not a multiple of {}",
                self.divisor
            )))
        }
    }

    fn describe(&self) -> String {
        format!("math.MultipleOf({})", self.divisor)
    }
}

#[derive(Debug)]
struct SignbitValidator;

impl ValidatorConstraint for SignbitValidator {
    fn name(&self) -> &str {
        "math.Signbit"
    }

    fn expected_kind(&self) -> ValueKind {
        ValueKind::Number
    }

    fn validate(&self, value: &dyn ValueView) -> Result<(), ValidatorError> {
        let x = require_number(value, "math.Signbit")?;
        let neg = match x {
            CueNumber::Int(i) => i.is_negative(),
            CueNumber::Float(f) => f.is_negative(),
        };
        if neg {
            Ok(())
        } else {
            Err(ValidatorError::conflict(
                "number is not negative (Signbit is false)",
            ))
        }
    }

    fn describe(&self) -> String {
        "math.Signbit()".to_string()
    }
}

#[inline]
fn is_number_zero(n: &CueNumber) -> bool {
    match n {
        CueNumber::Int(i) => i.is_zero(),
        CueNumber::Float(f) => f.is_zero(),
    }
}

fn number_to_bd_parts(n: &CueNumber) -> (BigInt, i64) {
    match n {
        CueNumber::Int(i) => (i.as_bigint().into_owned(), 0),
        CueNumber::Float(f) => {
            let (m, s) = f.as_bigdecimal().as_bigint_and_exponent();
            (m, s)
        }
    }
}

fn is_exact_multiple(x: &CueNumber, y: &CueNumber) -> Result<bool, ValidatorError> {
    if is_number_zero(y) {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            "division by zero in math.MultipleOf",
        ));
    }
    if is_number_zero(x) {
        return Ok(true);
    }
    let (mx, sx) = number_to_bd_parts(x);
    let (my, sy) = number_to_bd_parts(y);
    let max_scale = sx.max(sy);
    let diff_x = (max_scale - sx) as u64;
    let diff_y = (max_scale - sy) as u64;
    if diff_x > 10_000 || diff_y > 10_000 {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            "exponent difference too large in math.MultipleOf",
        ));
    }
    let scaled_x = mx * BigInt::from(10u8).pow(diff_x as u32);
    let scaled_y = my * BigInt::from(10u8).pow(diff_y as u32);
    Ok((scaled_x % scaled_y).is_zero())
}

#[derive(Copy, Clone)]
enum RoundKind {
    Floor,
    Ceil,
    Trunc,
    HalfAway,
    HalfEven,
}

fn round_decimal_to_int(n: CueNumber, kind: RoundKind) -> Result<CueInt, ValidatorError> {
    match n {
        CueNumber::Int(i) => Ok(i),
        CueNumber::Float(f) => {
            let (mant, scale) = f.as_bigdecimal().as_bigint_and_exponent();
            if scale <= 0 {
                let shift = (-scale) as u64;
                if shift > 100_000 {
                    return Err(ValidatorError::new(
                        BottomKind::EvalError,
                        "integer overflow converting float exponent",
                    ));
                }
                let scaled = mant * BigInt::from(10u8).pow(shift as u32);
                return Ok(CueInt::from_bigint(scaled));
            }
            if scale > 100_000 {
                // Fractional magnitude < 10^-100000
                return Ok(match kind {
                    RoundKind::Floor if mant.is_negative() => CueInt::Small(-1),
                    RoundKind::Ceil if mant.is_positive() => CueInt::Small(1),
                    _ => CueInt::zero(),
                });
            }
            let denom = BigInt::from(10u8).pow(scale as u32);
            let q = &mant / &denom;
            let r = &mant % &denom;
            if r.is_zero() {
                return Ok(CueInt::from_bigint(q));
            }
            let res = match kind {
                RoundKind::Trunc => q,
                RoundKind::Floor => {
                    if r.is_negative() {
                        q - 1
                    } else {
                        q
                    }
                }
                RoundKind::Ceil => {
                    if r.is_positive() {
                        q + 1
                    } else {
                        q
                    }
                }
                RoundKind::HalfAway => {
                    let two_abs_r = r.abs() * 2u8;
                    if two_abs_r >= denom {
                        if r.is_negative() { q - 1 } else { q + 1 }
                    } else {
                        q
                    }
                }
                RoundKind::HalfEven => {
                    let two_abs_r = r.abs() * 2u8;
                    match two_abs_r.cmp(&denom) {
                        Ordering::Greater => {
                            if r.is_negative() {
                                q - 1
                            } else {
                                q + 1
                            }
                        }
                        Ordering::Equal => {
                            let is_odd = !(&q % 2u8).is_zero();
                            if is_odd {
                                if r.is_negative() {
                                    q - 1
                                } else {
                                    q + 1
                                }
                            } else {
                                q
                            }
                        }
                        Ordering::Less => q,
                    }
                }
            };
            Ok(CueInt::from_bigint(res))
        }
    }
}

fn floor_val(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let n = require_number(args[0], "math.Floor")?;
    round_decimal_to_int(n, RoundKind::Floor).map(|i| MaterializedValue::Int(Some(i)))
}

fn ceil_val(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let n = require_number(args[0], "math.Ceil")?;
    round_decimal_to_int(n, RoundKind::Ceil).map(|i| MaterializedValue::Int(Some(i)))
}

fn trunc_val(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let n = require_number(args[0], "math.Trunc")?;
    round_decimal_to_int(n, RoundKind::Trunc).map(|i| MaterializedValue::Int(Some(i)))
}

fn round_val(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let n = require_number(args[0], "math.Round")?;
    round_decimal_to_int(n, RoundKind::HalfAway).map(|i| MaterializedValue::Int(Some(i)))
}

fn round_to_even(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let n = require_number(args[0], "math.RoundToEven")?;
    round_decimal_to_int(n, RoundKind::HalfEven).map(|i| MaterializedValue::Int(Some(i)))
}

fn abs_val(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let n = require_number(args[0], "math.Abs")?;
    Ok(match n {
        CueNumber::Int(i) => MaterializedValue::Int(Some(i.abs())),
        CueNumber::Float(f) => MaterializedValue::Float(Some(f.abs())),
    })
}

fn copysign(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let x = require_number(args[0], "math.Copysign x")?;
    let y = require_number(args[1], "math.Copysign y")?;
    let y_neg = match &y {
        CueNumber::Int(i) => i.is_negative(),
        CueNumber::Float(f) => f.is_negative(),
    };
    Ok(match x {
        CueNumber::Int(i) => {
            let a = i.abs();
            MaterializedValue::Int(Some(if y_neg { a.checked_neg() } else { a }))
        }
        CueNumber::Float(f) => {
            let a = f.abs();
            MaterializedValue::Float(Some(if y_neg { a.neg_float() } else { a }))
        }
    })
}

fn dim(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let x = require_number(args[0], "math.Dim x")?;
    let y = require_number(args[1], "math.Dim y")?;
    let ops = CueNumericOps::default();
    let diff = ops
        .sub(&x, &y)
        .map_err(|e| ValidatorError::new(BottomKind::EvalError, e.to_string()))?;
    let zero = CueNumber::Int(CueInt::zero());
    if ops.cmp_num(&diff, &zero) != Ordering::Greater {
        Ok(match diff {
            CueNumber::Int(_) => MaterializedValue::Int(Some(CueInt::zero())),
            CueNumber::Float(_) => MaterializedValue::Float(Some(CueFloat::zero())),
        })
    } else {
        Ok(match diff {
            CueNumber::Int(i) => MaterializedValue::Int(Some(i)),
            CueNumber::Float(f) => MaterializedValue::Float(Some(f)),
        })
    }
}

fn max_val(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let x = require_number(args[0], "math.Max x")?;
    let y = require_number(args[1], "math.Max y")?;
    let best = if CueNumericOps::default().cmp_num(&x, &y) == Ordering::Less {
        y
    } else {
        x
    };
    Ok(match best {
        CueNumber::Int(i) => MaterializedValue::Int(Some(i)),
        CueNumber::Float(f) => MaterializedValue::Float(Some(f)),
    })
}

fn min_val(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let x = require_number(args[0], "math.Min x")?;
    let y = require_number(args[1], "math.Min y")?;
    let best = if CueNumericOps::default().cmp_num(&x, &y) == Ordering::Greater {
        y
    } else {
        x
    };
    Ok(match best {
        CueNumber::Int(i) => MaterializedValue::Int(Some(i)),
        CueNumber::Float(f) => MaterializedValue::Float(Some(f)),
    })
}

fn pow10(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let n = require_i64(args[0], "math.Pow10 n")?;
    if n.unsigned_abs() > 100_000 {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            format!("math.Pow10 exponent {n} out of range"),
        ));
    }
    let bd = BigDecimal::new(BigInt::from(1u8), -n);
    let fl = CueFloat::from_bigdecimal(bd).map_err(|e| {
        ValidatorError::new(BottomKind::EvalError, e.to_string())
    })?;
    Ok(MaterializedValue::Float(Some(fl)))
}

fn pow_val(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let x = require_number(args[0], "math.Pow x")?;
    let y = require_number(args[1], "math.Pow y")?;
    if is_number_zero(&y) {
        return Ok(float_const("1.0"));
    }
    if let (CueNumber::Int(xi), CueNumber::Int(yi)) = (&x, &y)
        && !yi.is_negative()
        && let Some(exp_u32) = yi.to_i64().and_then(|v| u32::try_from(v).ok())
        && exp_u32 <= 10_000
    {
        let res = xi.as_bigint().pow(exp_u32);
        return Ok(MaterializedValue::Int(Some(CueInt::from_bigint(res))));
    }
    let fx = require_f64(args[0], "math.Pow x")?;
    let fy = require_f64(args[1], "math.Pow y")?;
    f64_to_cue_value(fx.powf(fy), "math.Pow")
}

fn jacobi(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let x = require_int(args[0], "math.Jacobi x")?.as_bigint().into_owned();
    let mut y = require_int(args[1], "math.Jacobi y")?.as_bigint().into_owned();
    if (&y % 2u8).is_zero() {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            "math.Jacobi: y must be odd",
        ));
    }
    if y.is_negative() {
        y = -y;
    }
    let mut a = ((&x % &y) + &y) % &y;
    let mut b = y;
    let mut result: i64 = 1;
    let two = BigInt::from(2u8);
    let three = BigInt::from(3u8);
    let four = BigInt::from(4u8);
    let five = BigInt::from(5u8);
    let eight = BigInt::from(8u8);

    while !a.is_zero() {
        while (&a % &two).is_zero() {
            a /= &two;
            let b_mod_8 = &b % &eight;
            if b_mod_8 == three || b_mod_8 == five {
                result = -result;
            }
        }
        std::mem::swap(&mut a, &mut b);
        if (&a % &four) == three && (&b % &four) == three {
            result = -result;
        }
        a %= &b;
    }
    if b == BigInt::from(1u8) {
        Ok(MaterializedValue::int(result))
    } else {
        Ok(MaterializedValue::int(0))
    }
}

fn unary_f64<F>(
    args: &[&dyn ValueView],
    name: &str,
    op: F,
) -> Result<MaterializedValue, ValidatorError>
where
    F: FnOnce(f64) -> f64,
{
    let x = require_f64(args[0], name)?;
    f64_to_cue_value(op(x), name)
}

fn ilogb(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let x = require_f64(args[0], "math.Ilogb")?;
    if x == 0.0 {
        return Ok(MaterializedValue::int(i32::MIN as i64));
    }
    if x.is_infinite() || x.is_nan() {
        return Ok(MaterializedValue::int(i32::MAX as i64));
    }
    let bits = x.abs().to_bits();
    let exp = ((bits >> 52) & 0x7ff) as i32;
    let ilogb = if exp == 0 {
        let mant = bits & ((1u64 << 52) - 1);
        -1022 - (52 - (64 - mant.leading_zeros() as i32 - 1))
    } else {
        exp - 1023
    };
    Ok(MaterializedValue::int(ilogb as i64))
}

fn logb(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let x = require_f64(args[0], "math.Logb")?;
    if x == 0.0 || !x.is_finite() {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            "math.Logb: non-finite result",
        ));
    }
    let bits = x.abs().to_bits();
    let exp = ((bits >> 52) & 0x7ff) as i32;
    let res = if exp == 0 {
        let mant = bits & ((1u64 << 52) - 1);
        (-1022 - (52 - (64 - mant.leading_zeros() as i32 - 1))) as f64
    } else {
        (exp - 1023) as f64
    };
    f64_to_cue_value(res, "math.Logb")
}

fn ldexp(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let frac = require_f64(args[0], "math.Ldexp frac")?;
    let exp = require_i64(args[1], "math.Ldexp exp")?;
    let clamped = exp.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
    let val = frac * (2.0f64).powi(clamped);
    f64_to_cue_value(val, "math.Ldexp")
}

fn ieee_remainder(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let x = require_f64(args[0], "math.Remainder x")?;
    let y = require_f64(args[1], "math.Remainder y")?;
    if y == 0.0 || !x.is_finite() {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            "math.Remainder: non-finite result",
        ));
    }
    let q = (x / y).round_ties_even();
    f64_to_cue_value(x - q * y, "math.Remainder")
}
