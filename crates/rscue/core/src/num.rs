//! Arbitrary-precision CUE integers, base-10 floats, and numeric operations.
//!
//! Per the CUE specification, `int` and `float` are distinct types (subtypes of
//! `number`): `1` is an `int`, `1.0` is a `float`, and `1 & 1.0` conflicts (`_|_`),
//! whereas value comparisons (`==`, `<`, etc.) compare mathematical values.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::num::NonZeroU64;
use std::ops::{Add, Mul, Neg, Sub};
use std::str::FromStr;

use bigdecimal::{BigDecimal, RoundingMode};
use num_bigint::{BigInt, Sign};
use num_traits::{Signed, Zero};
use thiserror::Error;

/// Default decimal precision for inexact float operations (~332 bits, exceeding
/// the CUE specification's minimum 256-bit mantissa requirement).
pub const DEFAULT_FLOAT_PRECISION: u64 = 100;

/// Maximum exponent magnitude accepted before reporting numeric overflow.
const MAX_FLOAT_EXPONENT: i64 = i32::MAX as i64;

/// Maximum scale difference for exact decimal float addition/subtraction before
/// applying precision-bounded rounding to avoid unbounded zero padding.
const MAX_EXACT_SCALE_DIFF: u64 = 1024;

/// Errors produced by CUE numeric parsing and arithmetic.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum NumericError {
    #[error("invalid numeric literal: {0}")]
    /// The invalid literal variant.
    InvalidLiteral(String),
    #[error("error converting number to decimal: exponent out of range in number {0:?}")]
    /// The decimal exponent out of range variant.
    DecimalExponentOutOfRange(String),
    #[error("division by zero")]
    /// The division by zero variant.
    DivisionByZero,
    #[error("numeric overflow: {0}")]
    /// The overflow variant.
    Overflow(String),
    #[error("expected integer value, got float")]
    /// The expected integer variant.
    ExpectedInteger,
    #[error("cannot convert value without precision loss")]
    /// The precision loss variant.
    PrecisionLoss,
}

/// Arbitrary-precision CUE integer with fast inline `i128` fast path.
#[derive(Clone, Debug)]
pub enum CueInt {
    /// The small variant.
    Small(i128),
    /// The big variant.
    Big(Box<BigInt>),
}

impl CueInt {
    /// Returns `CueInt(0)`.
    #[inline]
    #[must_use]
    pub const fn zero() -> Self {
        Self::Small(0)
    }

    /// Returns `CueInt(1)`.
    #[inline]
    #[must_use]
    pub const fn one() -> Self {
        Self::Small(1)
    }

    /// Constructs a [`CueInt`] from a [`BigInt`], demoting to `Small` when it fits in `i128`.
    #[inline]
    #[must_use]
    pub fn from_bigint(val: BigInt) -> Self {
        match i128::try_from(&val) {
            Ok(small) => Self::Small(small),
            Err(_) => Self::Big(Box::new(val)),
        }
    }

    /// Returns the `i128` value if it fits in `i128`.
    #[inline]
    #[must_use]
    pub fn to_i128(&self) -> Option<i128> {
        match self {
            Self::Small(v) => Some(*v),
            Self::Big(b) => i128::try_from(b.as_ref()).ok(),
        }
    }

    /// Returns the `i64` value if it fits in `i64`.
    #[inline]
    #[must_use]
    pub fn to_i64(&self) -> Option<i64> {
        self.to_i128().and_then(|v| i64::try_from(v).ok())
    }

    /// Returns a borrowed or owned [`BigInt`] representation.
    #[inline]
    #[must_use]
    pub fn as_bigint(&self) -> Cow<'_, BigInt> {
        match self {
            Self::Small(v) => Cow::Owned(BigInt::from(*v)),
            Self::Big(b) => Cow::Borrowed(b.as_ref()),
        }
    }

    /// Returns `true` if the integer equals zero.
    #[inline]
    #[must_use]
    pub fn is_zero(&self) -> bool {
        match self {
            Self::Small(v) => *v == 0,
            Self::Big(b) => b.is_zero(),
        }
    }

    /// Returns `true` if the integer is strictly negative.
    #[inline]
    #[must_use]
    pub fn is_negative(&self) -> bool {
        match self {
            Self::Small(v) => *v < 0,
            Self::Big(b) => b.is_negative(),
        }
    }

    /// Returns `true` if the integer is strictly positive.
    #[inline]
    #[must_use]
    pub fn is_positive(&self) -> bool {
        match self {
            Self::Small(v) => *v > 0,
            Self::Big(b) => b.is_positive(),
        }
    }

    /// Returns `-1`, `0`, or `1` indicating the sign.
    #[inline]
    #[must_use]
    pub fn signum(&self) -> i8 {
        match self {
            Self::Small(v) => v.signum() as i8,
            Self::Big(b) => match b.sign() {
                Sign::Minus => -1,
                Sign::NoSign => 0,
                Sign::Plus => 1,
            },
        }
    }

    /// Returns the absolute value.
    #[inline]
    #[must_use]
    pub fn abs(&self) -> Self {
        match self {
            Self::Small(v) => match v.checked_abs() {
                Some(a) => Self::Small(a),
                None => Self::from_bigint(-BigInt::from(*v)),
            },
            Self::Big(b) => Self::from_bigint(b.as_ref().abs()),
        }
    }

    /// Negates the integer, automatically promoting `i128::MIN` to `Big`.
    #[inline]
    #[must_use]
    pub fn checked_neg(&self) -> Self {
        match self {
            Self::Small(v) => match v.checked_neg() {
                Some(n) => Self::Small(n),
                None => Self::from_bigint(-BigInt::from(*v)),
            },
            Self::Big(b) => Self::from_bigint(-b.as_ref()),
        }
    }

    /// Adds two [`CueInt`]s with automatic promotion on `i128` overflow.
    #[inline]
    #[must_use]
    pub fn add_int(&self, rhs: &Self) -> Self {
        match (self, rhs) {
            (Self::Small(a), Self::Small(b)) => match a.checked_add(*b) {
                Some(sum) => Self::Small(sum),
                None => Self::from_bigint(BigInt::from(*a) + BigInt::from(*b)),
            },
            _ => Self::from_bigint(self.as_bigint().as_ref() + rhs.as_bigint().as_ref()),
        }
    }

    /// Subtracts `rhs` from `self` with automatic promotion on `i128` overflow.
    #[inline]
    #[must_use]
    pub fn sub_int(&self, rhs: &Self) -> Self {
        match (self, rhs) {
            (Self::Small(a), Self::Small(b)) => match a.checked_sub(*b) {
                Some(diff) => Self::Small(diff),
                None => Self::from_bigint(BigInt::from(*a) - BigInt::from(*b)),
            },
            _ => Self::from_bigint(self.as_bigint().as_ref() - rhs.as_bigint().as_ref()),
        }
    }

    /// Multiplies two [`CueInt`]s with automatic promotion on `i128` overflow.
    #[inline]
    #[must_use]
    pub fn mul_int(&self, rhs: &Self) -> Self {
        match (self, rhs) {
            (Self::Small(a), Self::Small(b)) => match a.checked_mul(*b) {
                Some(prod) => Self::Small(prod),
                None => Self::from_bigint(BigInt::from(*a) * BigInt::from(*b)),
            },
            _ => Self::from_bigint(self.as_bigint().as_ref() * rhs.as_bigint().as_ref()),
        }
    }

    /// CUE `div(self, rhs)`: Euclidean integer quotient (`0 <= r < |rhs|`).
    ///
    /// # Errors
    ///
    /// Returns an error if div euclid fails.
    pub fn div_euclid(&self, rhs: &Self) -> Result<Self, NumericError> {
        if rhs.is_zero() {
            return Err(NumericError::DivisionByZero);
        }
        if let (Self::Small(a), Self::Small(b)) = (self, rhs)
            && let Some(q) = a.checked_div_euclid(*b)
        {
            return Ok(Self::Small(q));
        }
        let (q, _) = bigint_div_mod(self.as_bigint().as_ref(), rhs.as_bigint().as_ref());
        Ok(Self::from_bigint(q))
    }

    /// CUE `mod(self, rhs)`: Euclidean integer remainder (`0 <= r < |rhs|`).
    ///
    /// # Errors
    ///
    /// Returns an error if rem euclid fails.
    pub fn rem_euclid(&self, rhs: &Self) -> Result<Self, NumericError> {
        if rhs.is_zero() {
            return Err(NumericError::DivisionByZero);
        }
        if let (Self::Small(a), Self::Small(b)) = (self, rhs)
            && let Some(r) = a.checked_rem_euclid(*b)
        {
            return Ok(Self::Small(r));
        }
        let (_, r) = bigint_div_mod(self.as_bigint().as_ref(), rhs.as_bigint().as_ref());
        Ok(Self::from_bigint(r))
    }

    /// CUE `quo(self, rhs)`: truncated integer quotient (toward zero).
    ///
    /// # Errors
    ///
    /// Returns an error if quo fails.
    pub fn quo(&self, rhs: &Self) -> Result<Self, NumericError> {
        if rhs.is_zero() {
            return Err(NumericError::DivisionByZero);
        }
        if let (Self::Small(a), Self::Small(b)) = (self, rhs)
            && let Some(q) = a.checked_div(*b)
        {
            return Ok(Self::Small(q));
        }
        Ok(Self::from_bigint(
            self.as_bigint().as_ref() / rhs.as_bigint().as_ref(),
        ))
    }

    /// CUE `rem(self, rhs)`: truncated integer remainder (sign of dividend).
    ///
    /// # Errors
    ///
    /// Returns an error if rem fails.
    pub fn rem(&self, rhs: &Self) -> Result<Self, NumericError> {
        if rhs.is_zero() {
            return Err(NumericError::DivisionByZero);
        }
        if let (Self::Small(a), Self::Small(b)) = (self, rhs)
            && let Some(r) = a.checked_rem(*b)
        {
            return Ok(Self::Small(r));
        }
        Ok(Self::from_bigint(
            self.as_bigint().as_ref() % rhs.as_bigint().as_ref(),
        ))
    }
}

fn bigint_div_mod(a: &BigInt, b: &BigInt) -> (BigInt, BigInt) {
    let mut q = a / b;
    let mut r = a % b;
    if r.sign() == Sign::Minus {
        if b.sign() == Sign::Plus {
            q -= 1;
            r += b;
        } else {
            q += 1;
            r -= b;
        }
    }
    (q, r)
}

impl Default for CueInt {
    fn default() -> Self {
        Self::zero()
    }
}

impl PartialEq for CueInt {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Small(a), Self::Small(b)) => a == b,
            _ => self.as_bigint() == other.as_bigint(),
        }
    }
}

impl Eq for CueInt {}

impl PartialOrd for CueInt {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for CueInt {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Small(a), Self::Small(b)) => a.cmp(b),
            _ => self.as_bigint().cmp(&other.as_bigint()),
        }
    }
}

impl Hash for CueInt {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        if let Some(small) = self.to_i128() {
            0u8.hash(state);
            small.hash(state);
        } else if let Self::Big(b) = self {
            1u8.hash(state);
            b.hash(state);
        }
    }
}

impl fmt::Display for CueInt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Small(v) => write!(f, "{v}"),
            Self::Big(b) => write!(f, "{b}"),
        }
    }
}

impl From<i64> for CueInt {
    #[inline]
    fn from(v: i64) -> Self {
        Self::Small(i128::from(v))
    }
}

impl From<i128> for CueInt {
    #[inline]
    fn from(v: i128) -> Self {
        Self::Small(v)
    }
}

impl From<u64> for CueInt {
    #[inline]
    fn from(v: u64) -> Self {
        Self::Small(i128::from(v))
    }
}

impl From<BigInt> for CueInt {
    #[inline]
    fn from(v: BigInt) -> Self {
        Self::from_bigint(v)
    }
}

impl Add for CueInt {
    type Output = Self;

    #[inline]
    fn add(self, rhs: Self) -> Self::Output {
        self.add_int(&rhs)
    }
}

impl Add for &CueInt {
    type Output = CueInt;

    #[inline]
    fn add(self, rhs: Self) -> Self::Output {
        self.add_int(rhs)
    }
}

impl Sub for CueInt {
    type Output = Self;

    #[inline]
    fn sub(self, rhs: Self) -> Self::Output {
        self.sub_int(&rhs)
    }
}

impl Sub for &CueInt {
    type Output = CueInt;

    #[inline]
    fn sub(self, rhs: Self) -> Self::Output {
        self.sub_int(rhs)
    }
}

impl Mul for CueInt {
    type Output = Self;

    #[inline]
    fn mul(self, rhs: Self) -> Self::Output {
        self.mul_int(&rhs)
    }
}

impl Mul for &CueInt {
    type Output = CueInt;

    #[inline]
    fn mul(self, rhs: Self) -> Self::Output {
        self.mul_int(rhs)
    }
}

impl Neg for CueInt {
    type Output = Self;

    #[inline]
    fn neg(self) -> Self::Output {
        self.checked_neg()
    }
}

impl Neg for &CueInt {
    type Output = CueInt;

    #[inline]
    fn neg(self) -> Self::Output {
        self.checked_neg()
    }
}

/// Arbitrary-precision base-10 floating-point value for CUE `float`.
///
/// Backed by [`BigDecimal`] with >=256-bit mantissa precision on inexact
/// operations (default 100 decimal digits) and exact base-10 comparison.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CueFloat(BigDecimal);

impl CueFloat {
    /// Returns `CueFloat(0)`.
    #[inline]
    #[must_use]
    pub fn zero() -> Self {
        Self(BigDecimal::zero())
    }

    /// Constructs a [`CueFloat`] from a [`BigDecimal`], validating exponent limits.
    ///
    /// # Errors
    ///
    /// Returns an error if from bigdecimal fails.
    pub fn from_bigdecimal(bd: BigDecimal) -> Result<Self, NumericError> {
        let (_, exp) = bd.as_bigint_and_exponent();
        if exp.unsigned_abs() > MAX_FLOAT_EXPONENT as u64 {
            return Err(NumericError::Overflow(format!(
                "float exponent {} out of range",
                -exp
            )));
        }
        Ok(Self(bd))
    }

    /// Exact conversion from [`CueInt`] to [`CueFloat`].
    #[inline]
    #[must_use]
    pub fn from_cue_int(val: &CueInt) -> Self {
        match val {
            CueInt::Small(v) => Self(BigDecimal::from(*v)),
            CueInt::Big(b) => Self(BigDecimal::from(b.as_ref().clone())),
        }
    }

    /// Returns a reference to the underlying [`BigDecimal`].
    #[inline]
    #[must_use]
    pub fn as_bigdecimal(&self) -> &BigDecimal {
        &self.0
    }

    /// Consumes self and returns the underlying [`BigDecimal`].
    #[inline]
    #[must_use]
    pub fn into_bigdecimal(self) -> BigDecimal {
        self.0
    }

    /// Returns a normalized copy with trailing fractional zeros stripped.
    #[inline]
    #[must_use]
    pub fn normalized(&self) -> Self {
        Self(self.0.normalized())
    }

    /// Returns `true` if the value equals zero.
    #[inline]
    #[must_use]
    pub fn is_zero(&self) -> bool {
        self.0.is_zero()
    }

    /// Returns `true` if the value is strictly negative.
    #[inline]
    #[must_use]
    pub fn is_negative(&self) -> bool {
        self.0.is_negative()
    }

    /// Returns the absolute value.
    #[inline]
    #[must_use]
    pub fn abs(&self) -> Self {
        Self(self.0.abs())
    }

    /// Negates the float.
    #[inline]
    #[must_use]
    pub fn neg_float(&self) -> Self {
        Self(-&self.0)
    }

    /// Compares this float mathematically against a [`CueInt`].
    #[inline]
    #[must_use]
    pub fn cmp_int(&self, rhs: &CueInt) -> Ordering {
        let rhs_float = Self::from_cue_int(rhs);
        self.cmp(&rhs_float)
    }

    /// Adds two floats, bounding extreme scale differences to `precision` decimal digits.
    ///
    /// # Errors
    ///
    /// Returns an error if add with precision fails.
    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    pub fn add_with_precision(&self, rhs: &Self, precision: u64) -> Result<Self, NumericError> {
        let precision = precision.max(1);
        if self.is_zero() {
            return Ok(rhs.clone());
        }
        if rhs.is_zero() {
            return Ok(self.clone());
        }
        let (_, scale_a) = self.0.as_bigint_and_exponent();
        let (_, scale_b) = rhs.0.as_bigint_and_exponent();
        let scale_diff = scale_a.abs_diff(scale_b);
        let max_exact = precision.max(MAX_EXACT_SCALE_DIFF);
        if scale_diff <= max_exact {
            Self::from_bigdecimal(&self.0 + &rhs.0)
        } else {
            // One operand dominates by > `max_exact` digits; round the dominant one.
            let pos_a = approx_msb_pos(&self.0);
            let pos_b = approx_msb_pos(&rhs.0);
            let dominant = if pos_a >= pos_b { &self.0 } else { &rhs.0 };
            let prec = NonZeroU64::new(precision).expect("precision >= 1");
            Self::from_bigdecimal(dominant.with_precision_round(prec, RoundingMode::HalfEven))
        }
    }

    /// Subtracts `rhs` from `self`.
    ///
    /// # Errors
    ///
    /// Returns an error if sub with precision fails.
    pub fn sub_with_precision(&self, rhs: &Self, precision: u64) -> Result<Self, NumericError> {
        self.add_with_precision(&rhs.neg_float(), precision)
    }

    /// Exact base-10 multiplication, checking exponent limits.
    ///
    /// # Errors
    ///
    /// Returns an error if mul exact fails.
    pub fn mul_exact(&self, rhs: &Self) -> Result<Self, NumericError> {
        let (_, sa) = self.0.as_bigint_and_exponent();
        let (_, sb) = rhs.0.as_bigint_and_exponent();
        let sum_scale = sa
            .checked_add(sb)
            .ok_or_else(|| NumericError::Overflow("multiplication exponent overflow".into()))?;
        if sum_scale.unsigned_abs() > MAX_FLOAT_EXPONENT as u64 {
            return Err(NumericError::Overflow(
                "multiplication exponent out of range".into(),
            ));
        }
        Self::from_bigdecimal(&self.0 * &rhs.0)
    }

    /// Base-10 division rounded to at least `precision` decimal digits (half-even).
    ///
    /// # Errors
    ///
    /// Returns an error if div with precision fails.
    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    pub fn div_with_precision(&self, rhs: &Self, precision: u64) -> Result<Self, NumericError> {
        if rhs.is_zero() {
            return Err(NumericError::DivisionByZero);
        }
        let precision = precision.max(1);
        let (_, sa) = self.0.as_bigint_and_exponent();
        let (_, sb) = rhs.0.as_bigint_and_exponent();
        let _ = sa
            .checked_sub(sb)
            .ok_or_else(|| NumericError::Overflow("division exponent overflow".into()))?;

        // `BigDecimal`'s built-in `Div` uses DEFAULT_PRECISION (100 digits).
        // If callers request higher precision, pad numerator scale so division retains >= `precision` digits.
        let quotient = if precision <= DEFAULT_FLOAT_PRECISION {
            let raw = &self.0 / &rhs.0;
            if precision == DEFAULT_FLOAT_PRECISION {
                raw
            } else {
                let prec = NonZeroU64::new(precision).expect("precision >= 1");
                raw.with_precision_round(prec, RoundingMode::HalfEven)
            }
        } else {
            let extra = i64::try_from(precision - DEFAULT_FLOAT_PRECISION + 8).unwrap_or(i64::MAX);
            let (mant, exp) = self.0.as_bigint_and_exponent();
            let pow10 = BigInt::from(10u8).pow(u32::try_from(extra).unwrap_or(0));
            let scaled_num = BigDecimal::new(mant * pow10, exp + extra);
            let raw = scaled_num / &rhs.0;
            let prec = NonZeroU64::new(precision).expect("precision >= 1");
            raw.with_precision_round(prec, RoundingMode::HalfEven)
        };
        Self::from_bigdecimal(quotient)
    }

    /// Formats the float as a plain decimal string (no scientific notation unless huge).
    #[must_use]
    pub fn to_plain_string(&self) -> String {
        self.0.to_plain_string()
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "float and counter conversions here are intentional and bounded"
)]
fn approx_msb_pos(bd: &BigDecimal) -> i128 {
    let (mant, scale) = bd.as_bigint_and_exponent();
    if mant.is_zero() {
        return i128::MIN;
    }
    let approx_digits = ((mant.bits() as f64) * std::f64::consts::LOG10_2).ceil() as i128;
    approx_digits - i128::from(scale)
}

impl Default for CueFloat {
    fn default() -> Self {
        Self::zero()
    }
}

impl Hash for CueFloat {
    fn hash<H: Hasher>(&self, state: &mut H) {
        let norm = self.0.normalized();
        let (mant, scale) = norm.as_bigint_and_exponent();
        if mant.is_zero() {
            0u8.hash(state);
        } else {
            1u8.hash(state);
            mant.hash(state);
            scale.hash(state);
        }
    }
}

impl fmt::Display for CueFloat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl FromStr for CueFloat {
    type Err = NumericError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        parse_cue_float(s)
    }
}

/// Discriminated numeric value preserving CUE's distinction between `int` and `float`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CueNumber {
    /// The int variant.
    Int(CueInt),
    /// The float variant.
    Float(CueFloat),
}

impl CueNumber {
    /// Returns `true` if this number is an integer (`int`).
    #[inline]
    #[must_use]
    pub const fn is_int(&self) -> bool {
        matches!(self, Self::Int(_))
    }

    /// Returns `true` if this number is a decimal float (`float`).
    #[inline]
    #[must_use]
    pub const fn is_float(&self) -> bool {
        matches!(self, Self::Float(_))
    }

    /// Converts to [`CueFloat`] (losslessly promoting `Int` when needed).
    #[inline]
    #[must_use]
    pub fn to_float(&self) -> CueFloat {
        match self {
            Self::Int(i) => CueFloat::from_cue_int(i),
            Self::Float(f) => f.clone(),
        }
    }

    /// Returns `&CueInt` if `self` is `Int`.
    #[inline]
    #[must_use]
    pub const fn as_int(&self) -> Option<&CueInt> {
        match self {
            Self::Int(i) => Some(i),
            Self::Float(_) => None,
        }
    }

    /// Returns `&CueFloat` if `self` is `Float`.
    #[inline]
    #[must_use]
    pub const fn as_float(&self) -> Option<&CueFloat> {
        match self {
            Self::Float(f) => Some(f),
            Self::Int(_) => None,
        }
    }
}

impl fmt::Display for CueNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Int(i) => write!(f, "{i}"),
            Self::Float(fl) => write!(f, "{fl}"),
        }
    }
}

impl From<CueInt> for CueNumber {
    fn from(v: CueInt) -> Self {
        Self::Int(v)
    }
}

impl From<CueFloat> for CueNumber {
    fn from(v: CueFloat) -> Self {
        Self::Float(v)
    }
}

/// Trait abstracting CUE arithmetic, comparisons, and literal parsing.
pub trait NumericOps {
    /// Adds.
    ///
    /// # Errors
    ///
    /// Returns an error if add fails.
    fn add(&self, lhs: &CueNumber, rhs: &CueNumber) -> Result<CueNumber, NumericError>;
    /// Returns the sub.
    ///
    /// # Errors
    ///
    /// Returns an error if sub fails.
    fn sub(&self, lhs: &CueNumber, rhs: &CueNumber) -> Result<CueNumber, NumericError>;
    /// Returns the mul.
    ///
    /// # Errors
    ///
    /// Returns an error if mul fails.
    fn mul(&self, lhs: &CueNumber, rhs: &CueNumber) -> Result<CueNumber, NumericError>;
    /// Returns the div float.
    ///
    /// # Errors
    ///
    /// Returns an error if div float fails.
    fn div_float(&self, lhs: &CueNumber, rhs: &CueNumber) -> Result<CueFloat, NumericError>;
    /// Returns the int div.
    ///
    /// # Errors
    ///
    /// Returns an error if int div fails.
    fn int_div(&self, lhs: &CueInt, rhs: &CueInt) -> Result<CueInt, NumericError>;
    /// Returns the int mod.
    ///
    /// # Errors
    ///
    /// Returns an error if int mod fails.
    fn int_mod(&self, lhs: &CueInt, rhs: &CueInt) -> Result<CueInt, NumericError>;
    /// Returns the int quo.
    ///
    /// # Errors
    ///
    /// Returns an error if int quo fails.
    fn int_quo(&self, lhs: &CueInt, rhs: &CueInt) -> Result<CueInt, NumericError>;
    /// Returns the int rem.
    ///
    /// # Errors
    ///
    /// Returns an error if int rem fails.
    fn int_rem(&self, lhs: &CueInt, rhs: &CueInt) -> Result<CueInt, NumericError>;
    /// Compares num.
    fn cmp_num(&self, lhs: &CueNumber, rhs: &CueNumber) -> Ordering;
    /// Returns the eq num.
    fn eq_num(&self, lhs: &CueNumber, rhs: &CueNumber) -> bool;
    /// Parses cue int.
    ///
    /// # Errors
    ///
    /// Returns an error if parse cue int fails.
    fn parse_cue_int(&self, s: &str) -> Result<CueInt, NumericError>;
    /// Parses cue float.
    ///
    /// # Errors
    ///
    /// Returns an error if parse cue float fails.
    fn parse_cue_float(&self, s: &str) -> Result<CueFloat, NumericError>;
}

/// Default [`NumericOps`] implementation conforming to CUE specification precision rules.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct CueNumericOps {
    precision: u64,
}

impl CueNumericOps {
    /// Creates a [`CueNumericOps`] with the specified decimal mantissa precision.
    ///
    /// Precision is clamped to at least 78 decimal digits (~259 bits) to uphold
    /// CUE's >=256-bit mantissa guarantee.
    #[must_use]
    pub const fn with_precision(precision: u64) -> Self {
        let clamped = if precision < 78 { 78 } else { precision };
        Self { precision: clamped }
    }

    /// Returns the configured decimal precision for inexact float operations.
    #[inline]
    #[must_use]
    pub const fn precision(&self) -> u64 {
        self.precision
    }
}

impl Default for CueNumericOps {
    fn default() -> Self {
        Self {
            precision: DEFAULT_FLOAT_PRECISION,
        }
    }
}

impl NumericOps for CueNumericOps {
    #[inline]
    fn add(&self, lhs: &CueNumber, rhs: &CueNumber) -> Result<CueNumber, NumericError> {
        match (lhs, rhs) {
            (CueNumber::Int(a), CueNumber::Int(b)) => Ok(CueNumber::Int(a.add_int(b))),
            _ => Ok(CueNumber::Float(
                lhs.to_float()
                    .add_with_precision(&rhs.to_float(), self.precision)?,
            )),
        }
    }

    #[inline]
    fn sub(&self, lhs: &CueNumber, rhs: &CueNumber) -> Result<CueNumber, NumericError> {
        match (lhs, rhs) {
            (CueNumber::Int(a), CueNumber::Int(b)) => Ok(CueNumber::Int(a.sub_int(b))),
            _ => Ok(CueNumber::Float(
                lhs.to_float()
                    .sub_with_precision(&rhs.to_float(), self.precision)?,
            )),
        }
    }

    #[inline]
    fn mul(&self, lhs: &CueNumber, rhs: &CueNumber) -> Result<CueNumber, NumericError> {
        match (lhs, rhs) {
            (CueNumber::Int(a), CueNumber::Int(b)) => Ok(CueNumber::Int(a.mul_int(b))),
            _ => Ok(CueNumber::Float(lhs.to_float().mul_exact(&rhs.to_float())?)),
        }
    }

    #[inline]
    fn div_float(&self, lhs: &CueNumber, rhs: &CueNumber) -> Result<CueFloat, NumericError> {
        lhs.to_float()
            .div_with_precision(&rhs.to_float(), self.precision)
    }

    #[inline]
    fn int_div(&self, lhs: &CueInt, rhs: &CueInt) -> Result<CueInt, NumericError> {
        lhs.div_euclid(rhs)
    }

    #[inline]
    fn int_mod(&self, lhs: &CueInt, rhs: &CueInt) -> Result<CueInt, NumericError> {
        lhs.rem_euclid(rhs)
    }

    #[inline]
    fn int_quo(&self, lhs: &CueInt, rhs: &CueInt) -> Result<CueInt, NumericError> {
        lhs.quo(rhs)
    }

    #[inline]
    fn int_rem(&self, lhs: &CueInt, rhs: &CueInt) -> Result<CueInt, NumericError> {
        lhs.rem(rhs)
    }

    #[inline]
    fn cmp_num(&self, lhs: &CueNumber, rhs: &CueNumber) -> Ordering {
        match (lhs, rhs) {
            (CueNumber::Int(a), CueNumber::Int(b)) => a.cmp(b),
            (CueNumber::Float(a), CueNumber::Float(b)) => a.cmp(b),
            (CueNumber::Int(a), CueNumber::Float(b)) => b.cmp_int(a).reverse(),
            (CueNumber::Float(a), CueNumber::Int(b)) => a.cmp_int(b),
        }
    }

    #[inline]
    fn eq_num(&self, lhs: &CueNumber, rhs: &CueNumber) -> bool {
        self.cmp_num(lhs, rhs) == Ordering::Equal
    }

    #[inline]
    fn parse_cue_int(&self, s: &str) -> Result<CueInt, NumericError> {
        parse_cue_int(s)
    }

    #[inline]
    fn parse_cue_float(&self, s: &str) -> Result<CueFloat, NumericError> {
        parse_cue_float(s)
    }
}

/// Parses any CUE integer or float literal, preserving `int` vs `float` distinction.
///
/// Supports decimal, `0x`/`0X`, `0o`, `0b`, interstitial `_`, SI (`K`,`M`,`G`,`T`,`P`),
/// and IEC (`Ki`,`Mi`,`Gi`,`Ti`,`Pi`) multipliers (including fractional SI/IEC
/// literals truncated toward zero).
/// Use [`check_cue_decimal_range`] to enforce the exponent limits on source literals.
///
/// # Errors
///
/// Returns an error if parse cue number fails.
pub fn parse_cue_number(s: &str) -> Result<CueNumber, NumericError> {
    if s.is_empty() {
        return Err(NumericError::InvalidLiteral(s.to_string()));
    }

    let (neg, rest) = if let Some(r) = s.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = s.strip_prefix('+') {
        (false, r)
    } else {
        (false, s)
    };

    if rest.is_empty() {
        return Err(NumericError::InvalidLiteral(s.to_string()));
    }

    // Check radix prefixes: 0x/0X, 0o, 0b
    if let Some(hex) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
        let val = parse_radix_int(ParseRadixIntArgs {
            digits: hex,
            radix: 16,
            is_digit: |c| c.is_ascii_hexdigit(),
            orig: s,
        })?;
        return Ok(CueNumber::Int(if neg { val.checked_neg() } else { val }));
    }
    if let Some(oct) = rest.strip_prefix("0o") {
        let val = parse_radix_int(ParseRadixIntArgs {
            digits: oct,
            radix: 8,
            is_digit: |c| matches!(c, '0'..='7'),
            orig: s,
        })?;
        return Ok(CueNumber::Int(if neg { val.checked_neg() } else { val }));
    }
    if let Some(bin) = rest.strip_prefix("0b") {
        let val = parse_radix_int(ParseRadixIntArgs {
            digits: bin,
            radix: 2,
            is_digit: |c| matches!(c, '0' | '1'),
            orig: s,
        })?;
        return Ok(CueNumber::Int(if neg { val.checked_neg() } else { val }));
    }

    // Check SI / IEC multiplier suffixes (`si_lit` produces an integer in CUE!).
    if let Some((num_part, mult)) = split_multiplier(rest) {
        let val = parse_si_literal(ParseSiLiteralArgs {
            num_part,
            mult,
            neg,
            orig: s,
        })?;
        return Ok(CueNumber::Int(val));
    }

    // Check float vs decimal integer
    if rest.contains(['.', 'e', 'E']) {
        let fl = parse_float_body(rest, if neg { Negative::Yes } else { Negative::No }, s)?;
        Ok(CueNumber::Float(fl))
    } else {
        let val = parse_decimal_int(rest, if neg { Negative::Yes } else { Negative::No }, s)?;
        Ok(CueNumber::Int(val))
    }
}

/// Checks a lexed decimal literal against Go CUE's decimal exponent limits.
///
/// This follows apd's `SetString`: the written exponent must fit an `i32`; unless the coefficient is zero, the
/// written exponent, the last digit's exponent and the adjusted exponent must lie within
/// ±100000.
///
/// # Errors
///
/// Returns an error if check cue decimal range fails.
pub fn check_cue_decimal_range(literal: &str) -> Result<(), NumericError> {
    fn digits(s: &str) -> impl Iterator<Item = u8> + '_ {
        s.bytes().filter(u8::is_ascii_digit)
    }

    const MAX_EXPONENT: i64 = 100_000;

    let literal = literal.strip_prefix(['-', '+']).unwrap_or(literal);
    // The shortest out-of-range spelling is eight bytes, for example `1e100001`.
    if literal.len() < 8 || matches!(literal.as_bytes(), [b'0', b'x' | b'X' | b'o' | b'b', ..]) {
        return Ok(());
    }
    let (mantissa, written) = literal.split_once(['e', 'E']).unwrap_or((literal, "0"));
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let magnitude = digits(written).try_fold(0_i64, |magnitude, digit| {
        let magnitude = magnitude * 10 + i64::from(digit - b'0');
        (magnitude <= 1 << 31).then_some(magnitude)
    });
    let exponent = magnitude
        .map(|magnitude| {
            if written.starts_with('-') {
                -magnitude
            } else {
                magnitude
            }
        })
        .filter(|&exponent| i32::try_from(exponent).is_ok());
    let fraction_digits = i64::try_from(digits(fraction).count()).unwrap_or(i64::MAX);
    let significant_digits = i64::try_from(
        digits(whole)
            .chain(digits(fraction))
            .skip_while(|&digit| digit == b'0')
            .count(),
    )
    .unwrap_or(i64::MAX);

    let in_range = match exponent {
        None => false,
        Some(_) if significant_digits == 0 => true,
        Some(exponent) => {
            let last_digit = exponent - fraction_digits;
            exponent.abs() <= MAX_EXPONENT
                && last_digit >= -MAX_EXPONENT
                && last_digit + significant_digits - 1 <= MAX_EXPONENT
        }
    };
    if in_range {
        Ok(())
    } else {
        Err(NumericError::DecimalExponentOutOfRange(literal.to_owned()))
    }
}

/// Parses a CUE integer literal (`decimal`, `0x`, `0o`, `0b`, or SI/IEC multiplier).
/// Rejects float literals such as `"1.0"`.
///
/// # Errors
///
/// Returns an error if parse cue int fails.
pub fn parse_cue_int(s: &str) -> Result<CueInt, NumericError> {
    match parse_cue_number(s)? {
        CueNumber::Int(i) => Ok(i),
        CueNumber::Float(_) => Err(NumericError::ExpectedInteger),
    }
}

/// Parses a CUE float literal (or integer digit string promoted to [`CueFloat`]).
///
/// # Errors
///
/// Returns an error if parse cue float fails.
pub fn parse_cue_float(s: &str) -> Result<CueFloat, NumericError> {
    if s.is_empty() {
        return Err(NumericError::InvalidLiteral(s.to_string()));
    }
    let (neg, rest) = if let Some(r) = s.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = s.strip_prefix('+') {
        (false, r)
    } else {
        (false, s)
    };
    if rest.is_empty() {
        return Err(NumericError::InvalidLiteral(s.to_string()));
    }
    if rest.contains(['.', 'e', 'E']) {
        parse_float_body(rest, if neg { Negative::Yes } else { Negative::No }, s)
    } else {
        // Allow plain decimal strings like "42" or "0" when explicitly calling `parse_cue_float`
        let int_val = parse_decimal_int(rest, if neg { Negative::Yes } else { Negative::No }, s)?;
        Ok(CueFloat::from_cue_int(&int_val))
    }
}

#[derive(Copy, Clone)]
enum Multiplier {
    Si(u32),  // exponent of 10: 3, 6, 9, 12, 15
    Iec(u32), // exponent of 1024: 1..=5
}

fn split_multiplier(rest: &str) -> Option<(&str, Multiplier)> {
    let suffixes = [
        ("Ki", Multiplier::Iec(1)),
        ("Mi", Multiplier::Iec(2)),
        ("Gi", Multiplier::Iec(3)),
        ("Ti", Multiplier::Iec(4)),
        ("Pi", Multiplier::Iec(5)),
        ("K", Multiplier::Si(3)),
        ("M", Multiplier::Si(6)),
        ("G", Multiplier::Si(9)),
        ("T", Multiplier::Si(12)),
        ("P", Multiplier::Si(15)),
    ];
    for (suffix, mult) in suffixes {
        if let Some(prefix) = rest.strip_suffix(suffix) {
            return Some((prefix, mult));
        }
    }
    None
}

fn validate_and_strip_underscores<F>(
    s: &str,
    is_digit: F,
    orig: &str,
) -> Result<String, NumericError>
where
    F: Fn(char) -> bool,
{
    if s.is_empty() {
        return Err(NumericError::InvalidLiteral(orig.to_string()));
    }
    let mut out = String::with_capacity(s.len());
    let mut prev_underscore = true; // disallow leading '_'
    for ch in s.chars() {
        if ch == '_' {
            if prev_underscore {
                return Err(NumericError::InvalidLiteral(orig.to_string()));
            }
            prev_underscore = true;
        } else if is_digit(ch) {
            out.push(ch);
            prev_underscore = false;
        } else {
            return Err(NumericError::InvalidLiteral(orig.to_string()));
        }
    }
    if prev_underscore || out.is_empty() {
        return Err(NumericError::InvalidLiteral(orig.to_string()));
    }
    Ok(out)
}

struct ParseRadixIntArgs<'a0, 'a1, F>
where
    F: Fn(char) -> bool,
{
    digits: &'a0 str,
    radix: u32,
    is_digit: F,
    orig: &'a1 str,
}

fn parse_radix_int<F>(
    ParseRadixIntArgs {
        digits,
        radix,
        is_digit,
        orig,
    }: ParseRadixIntArgs<'_, '_, F>,
) -> Result<CueInt, NumericError>
where
    F: Fn(char) -> bool,
{
    let clean = validate_and_strip_underscores(digits, is_digit, orig)?;
    if clean.len() <= 30
        && let Ok(val) = i128::from_str_radix(&clean, radix)
    {
        return Ok(CueInt::Small(val));
    }
    let big = BigInt::parse_bytes(clean.as_bytes(), radix)
        .ok_or_else(|| NumericError::InvalidLiteral(orig.to_string()))?;
    Ok(CueInt::from_bigint(big))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Negative {
    Yes,
    No,
}

fn parse_decimal_int(rest: &str, neg: Negative, orig: &str) -> Result<CueInt, NumericError> {
    let neg = matches!(neg, Negative::Yes);
    if rest == "0" {
        return Ok(CueInt::Small(0));
    }
    let mut chars = rest.chars();
    let first = chars
        .next()
        .ok_or_else(|| NumericError::InvalidLiteral(orig.to_string()))?;
    if !matches!(first, '1'..='9') {
        return Err(NumericError::InvalidLiteral(orig.to_string()));
    }
    let clean = validate_and_strip_underscores(rest, |c| c.is_ascii_digit(), orig)?;
    if clean.len() <= 38
        && let Ok(val) = clean.parse::<i128>()
    {
        return Ok(CueInt::Small(if neg { -val } else { val }));
    }
    let big =
        BigInt::from_str(&clean).map_err(|_| NumericError::InvalidLiteral(orig.to_string()))?;
    Ok(CueInt::from_bigint(if neg { -big } else { big }))
}

struct ParseSiLiteralArgs<'a0, 'a1> {
    num_part: &'a0 str,
    mult: Multiplier,
    neg: bool,
    orig: &'a1 str,
}

fn parse_si_literal(
    ParseSiLiteralArgs {
        num_part,
        mult,
        neg,
        orig,
    }: ParseSiLiteralArgs<'_, '_>,
) -> Result<CueInt, NumericError> {
    let (int_digits, frac_digits) = if let Some((int_s, frac_s)) = num_part.split_once('.') {
        if frac_s.contains('.') {
            return Err(NumericError::InvalidLiteral(orig.to_string()));
        }
        let int_clean = if int_s.is_empty() {
            String::new()
        } else {
            validate_and_strip_underscores(int_s, |c| c.is_ascii_digit(), orig)?
        };
        let frac_clean = validate_and_strip_underscores(frac_s, |c| c.is_ascii_digit(), orig)?;
        (int_clean, frac_clean)
    } else {
        let int_clean = validate_and_strip_underscores(num_part, |c| c.is_ascii_digit(), orig)?;
        (int_clean, String::new())
    };

    let frac_len = u32::try_from(frac_digits.len()).unwrap_or(u32::MAX);
    let mut all_digits = String::with_capacity(int_digits.len() + frac_digits.len());
    all_digits.push_str(&int_digits);
    all_digits.push_str(&frac_digits);
    let mantissa = BigInt::from_str(&all_digits)
        .map_err(|_| NumericError::InvalidLiteral(orig.to_string()))?;

    let scaled = match mult {
        Multiplier::Si(exp10) => {
            if exp10 >= frac_len {
                mantissa * BigInt::from(10u8).pow(exp10 - frac_len)
            } else {
                mantissa / BigInt::from(10u8).pow(frac_len - exp10)
            }
        }
        Multiplier::Iec(power) => {
            let factor = BigInt::from(1024u16).pow(power);
            let denom = BigInt::from(10u8).pow(frac_len);
            // Integer `/` in `BigInt` truncates toward zero as required by CUE spec.
            (mantissa * factor) / denom
        }
    };

    let signed = if neg { -scaled } else { scaled };
    Ok(CueInt::from_bigint(signed))
}

fn parse_float_body(rest: &str, neg: Negative, orig: &str) -> Result<CueFloat, NumericError> {
    let neg = matches!(neg, Negative::Yes);
    let (mant_part, exp_part) = if let Some(idx) = rest.find(['e', 'E']) {
        (&rest[..idx], Some(&rest[idx + 1..]))
    } else {
        (rest, None)
    };

    let mut clean = String::with_capacity(rest.len() + 1);
    if neg {
        clean.push('-');
    }

    if let Some((int_s, frac_s)) = mant_part.split_once('.') {
        if frac_s.contains('.') || (int_s.is_empty() && frac_s.is_empty()) {
            return Err(NumericError::InvalidLiteral(orig.to_string()));
        }
        if int_s.is_empty() {
            clean.push('0');
        } else {
            let ic = validate_and_strip_underscores(int_s, |c| c.is_ascii_digit(), orig)?;
            clean.push_str(&ic);
        }
        clean.push('.');
        if frac_s.is_empty() {
            clean.push('0');
        } else {
            let fc = validate_and_strip_underscores(frac_s, |c| c.is_ascii_digit(), orig)?;
            clean.push_str(&fc);
        }
    } else {
        // Must have exponent if there is no '.'
        if exp_part.is_none() {
            return Err(NumericError::InvalidLiteral(orig.to_string()));
        }
        let ic = validate_and_strip_underscores(mant_part, |c| c.is_ascii_digit(), orig)?;
        clean.push_str(&ic);
    }

    if let Some(exp_s) = exp_part {
        if exp_s.is_empty() {
            return Err(NumericError::InvalidLiteral(orig.to_string()));
        }
        let (exp_sign, exp_digits) = if let Some(d) = exp_s.strip_prefix('+') {
            ('+', d)
        } else if let Some(d) = exp_s.strip_prefix('-') {
            ('-', d)
        } else {
            ('+', exp_s)
        };
        let ec = validate_and_strip_underscores(exp_digits, |c| c.is_ascii_digit(), orig)?;
        match ec.parse::<i64>() {
            Ok(exp_val) if exp_val <= MAX_FLOAT_EXPONENT => {}
            _ if clean.bytes().all(|byte| matches!(byte, b'0' | b'.' | b'-')) => {
                return Ok(CueFloat::zero());
            }
            _ => {
                return Err(NumericError::Overflow(format!(
                    "float exponent overflow in {orig}"
                )));
            }
        }
        clean.push('e');
        clean.push(exp_sign);
        clean.push_str(&ec);
    }

    let bd =
        BigDecimal::from_str(&clean).map_err(|_| NumericError::InvalidLiteral(orig.to_string()))?;
    if bd.fractional_digit_count().unsigned_abs() > MAX_FLOAT_EXPONENT as u64 && bd.is_zero() {
        return Ok(CueFloat::zero());
    }
    CueFloat::from_bigdecimal(bd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_cue_numbers_radices_and_multipliers() {
        assert_eq!(
            parse_cue_number("0").unwrap(),
            CueNumber::Int(CueInt::Small(0))
        );
        assert_eq!(
            parse_cue_number("1_000_000").unwrap(),
            CueNumber::Int(CueInt::Small(1_000_000))
        );
        assert_eq!(
            parse_cue_number("0xBad_Face").unwrap(),
            CueNumber::Int(CueInt::Small(0x00ba_dface))
        );
        assert_eq!(
            parse_cue_number("0Xff_00").unwrap(),
            CueNumber::Int(CueInt::Small(0xff00))
        );
        assert_eq!(
            parse_cue_number("0o7_5_5").unwrap(),
            CueNumber::Int(CueInt::Small(0o755))
        );
        assert_eq!(
            parse_cue_number("0b1010_0101").unwrap(),
            CueNumber::Int(CueInt::Small(0b1010_0101))
        );

        // SI and IEC multipliers (including fractional truncation toward zero)
        assert_eq!(
            parse_cue_number("1.5G").unwrap(),
            CueNumber::Int(CueInt::Small(1_500_000_000))
        );
        assert_eq!(
            parse_cue_number("1.3Ki").unwrap(),
            CueNumber::Int(CueInt::Small(1331))
        );
        assert_eq!(
            parse_cue_number("-1.3Ki").unwrap(),
            CueNumber::Int(CueInt::Small(-1331))
        );
        assert_eq!(
            parse_cue_number(".5K").unwrap(),
            CueNumber::Int(CueInt::Small(500))
        );
        assert_eq!(
            parse_cue_number("2Pi").unwrap(),
            CueNumber::Int(CueInt::Small(2 * 1024_i128.pow(5)))
        );

        // Distinct int vs float
        let n_int = parse_cue_number("1").unwrap();
        let n_float = parse_cue_number("1.0").unwrap();
        assert!(n_int.is_int());
        assert!(n_float.is_float());
        assert_ne!(n_int, n_float);

        let ops = CueNumericOps::default();
        assert!(ops.eq_num(&n_int, &n_float));
        assert_eq!(ops.cmp_num(&n_int, &n_float), Ordering::Equal);

        assert!(matches!(
            parse_cue_int("1.0"),
            Err(NumericError::ExpectedInteger)
        ));
        assert!(parse_cue_number("1.").unwrap().is_float());
        assert!(parse_cue_number(".5").unwrap().is_float());
        assert!(parse_cue_number("1e3").unwrap().is_float());

        // Invalid literals
        for bad in [
            "", "01", "1_", "_1", "1__0", "0x_1", "1.K", "1e", "1e_2", "-",
        ] {
            assert!(
                parse_cue_number(bad).is_err(),
                "expected '{bad}' to be rejected"
            );
        }
    }

    #[test]
    fn decimal_literal_exponents_outside_range() {
        for literal in [
            "1e100001",
            "1e-100001",
            "1e-100020",
            "10e100000",
            "123e99999",
            "0.1e100001",
            "1.5e-100000",
            "1.0e-100000",
            "1.50e-99999",
            "0.5e-100000",
            "0.123e-99998",
            "1e2147483648",
            "1e-2147483649",
            "1_0e100000",
            "1E+100_001",
            "1e-999999999999999999999999999999",
            "0e2147483648",
            "0e-2147483649",
            ".0e2147483648",
            "0e1_0000_0000_000",
        ] {
            assert_eq!(
                check_cue_decimal_range(literal),
                Err(NumericError::DecimalExponentOutOfRange(literal.into()))
            );
        }
        assert_eq!(
            check_cue_decimal_range("-1e100001")
                .unwrap_err()
                .to_string(),
            "error converting number to decimal: exponent out of range in number \"1e100001\""
        );
    }

    #[test]
    fn decimal_literal_exponents_within_range() {
        for literal in [
            "1e100000",
            "1e-100000",
            "0e100001",
            "0.00e100001",
            "0.1e-99999",
            "0.1e100000",
            "1.0e100000",
            "10.0e99999",
            "99.9e99999",
            "9.99e100000",
            "1.5e100000",
            "123e99998",
            "15e-100000",
            "12.5e-99999",
            "0.05e-99998",
            "1e99999",
            "1.e-100000",
            "1E+0_100_000",
            "0x1e100001",
            "0.0_5e-99998",
        ] {
            assert_eq!(check_cue_decimal_range(literal), Ok(()), "{literal}");
        }
    }

    #[test]
    fn zero_literals_accept_any_exponent_that_fits_an_i32() {
        for literal in [
            "0e2147483647",
            "-0e-2147483648",
            "0.00e-2147483648",
            "0e100001",
        ] {
            assert_eq!(check_cue_decimal_range(literal), Ok(()), "{literal}");
            assert_eq!(
                parse_cue_number(literal),
                Ok(CueNumber::Float(CueFloat::zero()))
            );
        }
    }

    #[test]
    fn cue_int_overflow_promotes_to_bigint_and_demotes_back() {
        let max = CueInt::Small(i128::MAX);
        let one = CueInt::Small(1);
        let promoted = max.add_int(&one);
        assert!(matches!(promoted, CueInt::Big(_)));

        let back = promoted.sub_int(&one);
        assert_eq!(back, CueInt::Small(i128::MAX));
        assert!(matches!(back, CueInt::Small(_)));

        // Negation of i128::MIN promotes cleanly
        let min = CueInt::Small(i128::MIN);
        let neg_min = min.checked_neg();
        assert!(matches!(neg_min, CueInt::Big(_)));
        assert_eq!(
            neg_min.to_string(),
            "170141183460469231731687303715884105728"
        );

        // Multiplication overflow promotes
        let big_prod = CueInt::Small(1_i128 << 100).mul_int(&CueInt::Small(1_i128 << 100));
        assert!(matches!(big_prod, CueInt::Big(_)));
        assert_eq!(big_prod, CueInt::from_bigint(BigInt::from(1u8) << 200));
    }

    #[test]
    fn cue_spec_div_mod_vs_quo_rem() {
        let ops = CueNumericOps::default();
        let a = CueInt::Small(15);
        let na = CueInt::Small(-15);
        let b = CueInt::Small(4);
        let nb = CueInt::Small(-4);

        // Euclidean div / mod (matches CUE spec examples)
        assert_eq!(ops.int_div(&a, &b).unwrap(), CueInt::Small(3));
        assert_eq!(ops.int_mod(&a, &b).unwrap(), CueInt::Small(3));
        assert_eq!(ops.int_div(&a, &nb).unwrap(), CueInt::Small(-3));
        assert_eq!(ops.int_mod(&a, &nb).unwrap(), CueInt::Small(3));
        assert_eq!(ops.int_div(&na, &b).unwrap(), CueInt::Small(-4));
        assert_eq!(ops.int_mod(&na, &b).unwrap(), CueInt::Small(1));
        assert_eq!(ops.int_div(&na, &nb).unwrap(), CueInt::Small(4));
        assert_eq!(ops.int_mod(&na, &nb).unwrap(), CueInt::Small(1));

        // Truncated quo / rem
        assert_eq!(ops.int_quo(&a, &b).unwrap(), CueInt::Small(3));
        assert_eq!(ops.int_rem(&a, &b).unwrap(), CueInt::Small(3));
        assert_eq!(ops.int_quo(&a, &nb).unwrap(), CueInt::Small(-3));
        assert_eq!(ops.int_rem(&a, &nb).unwrap(), CueInt::Small(3));
        assert_eq!(ops.int_quo(&na, &b).unwrap(), CueInt::Small(-3));
        assert_eq!(ops.int_rem(&na, &b).unwrap(), CueInt::Small(-3));
        assert_eq!(ops.int_quo(&na, &nb).unwrap(), CueInt::Small(3));
        assert_eq!(ops.int_rem(&na, &nb).unwrap(), CueInt::Small(-3));

        // BigInt Euclidean div / mod & i128::MIN / -1
        let min = CueInt::Small(i128::MIN);
        let neg_one = CueInt::Small(-1);
        assert_eq!(
            ops.int_quo(&min, &neg_one).unwrap().to_string(),
            "170141183460469231731687303715884105728"
        );
        assert_eq!(ops.int_rem(&min, &neg_one).unwrap(), CueInt::Small(0));
        assert!(matches!(
            ops.int_div(&a, &CueInt::Small(0)),
            Err(NumericError::DivisionByZero)
        ));
    }

    #[test]
    fn cue_float_high_precision_and_exact_decimal() {
        let ops = CueNumericOps::default();
        // Exact decimal addition (no IEEE-754 0.1 + 0.2 != 0.3 issue)
        let f01 = parse_cue_number("0.1").unwrap();
        let f02 = parse_cue_number("0.2").unwrap();
        let f03 = parse_cue_number("0.3").unwrap();
        let sum = ops.add(&f01, &f02).unwrap();
        assert!(ops.eq_num(&sum, &f03));

        // >=256-bit mantissa (~100 decimal digits) preserved across arithmetic
        let a = parse_cue_float(
            "1.23456789012345678901234567890123456789012345678901234567890123456789012345678901",
        )
        .unwrap();
        let b = parse_cue_float(
            "0.00000000000000000000000000000000000000000000000000000000000000000000000000000001",
        )
        .unwrap();
        let exact = a.add_with_precision(&b, 100).unwrap();
        assert_eq!(
            exact.to_plain_string(),
            "1.23456789012345678901234567890123456789012345678901234567890123456789012345678902"
        );

        // Division of ints produces float with >= 100 decimal digits
        let four = CueNumber::Int(CueInt::Small(4));
        let two = CueNumber::Int(CueInt::Small(2));
        let q = ops.div_float(&four, &two).unwrap();
        assert_eq!(q, parse_cue_float("2.0").unwrap());

        let one = CueNumber::Int(CueInt::Small(1));
        let three = CueNumber::Int(CueInt::Small(3));
        let third = ops.div_float(&one, &three).unwrap();
        assert!(
            third
                .to_plain_string()
                .starts_with("0.333333333333333333333333333333")
        );
        assert!(third.to_plain_string().len() >= 100);
    }

    #[test]
    fn cue_number_extra_edge_cases() {
        use std::collections::hash_map::DefaultHasher;

        fn hash_of<T: Hash>(v: &T) -> u64 {
            let mut h = DefaultHasher::new();
            v.hash(&mut h);
            h.finish()
        }

        let ops = CueNumericOps::default();

        // Large literals exceeding i128::MAX
        let huge_hex = parse_cue_number("0x1_0000_0000_0000_0000_0000_0000_0000_0000").unwrap();
        assert!(matches!(huge_hex, CueNumber::Int(CueInt::Big(_))));
        assert_eq!(
            huge_hex.as_int().unwrap().to_string(),
            "340282366920938463463374607431768211456"
        );

        let huge_dec =
            parse_cue_number("1_000_000_000_000_000_000_000_000_000_000_000_000_000").unwrap();
        assert!(matches!(huge_dec, CueNumber::Int(CueInt::Big(_))));

        // Additional fractional SI/IEC truncation cases
        assert_eq!(parse_cue_int("0.5Ki").unwrap(), CueInt::Small(512));
        assert_eq!(parse_cue_int("1.25Ki").unwrap(), CueInt::Small(1280));
        assert_eq!(parse_cue_int("-1.9Ki").unwrap(), CueInt::Small(-1945));
        assert_eq!(parse_cue_int("0.001K").unwrap(), CueInt::Small(1));
        assert_eq!(parse_cue_int("0.0009K").unwrap(), CueInt::Small(0));

        // Mixed int + float arithmetic promotes to float, while int + int stays int
        let i2 = CueNumber::Int(CueInt::Small(2));
        let f25 = parse_cue_number("2.5").unwrap();
        let sum = ops.add(&i2, &f25).unwrap();
        assert!(sum.is_float());
        assert_eq!(sum.as_float().unwrap(), &parse_cue_float("4.5").unwrap());

        let prod = ops.mul(&i2, &f25).unwrap();
        assert!(prod.is_float());
        assert_eq!(prod.as_float().unwrap(), &parse_cue_float("5.0").unwrap());

        assert!(ops.add(&i2, &i2).unwrap().is_int());

        // BigInt Euclidean div/mod vs quo/rem
        let big_neg = CueInt::from_bigint(-BigInt::from(1u128 << 127) * 3 - 5);
        let big_div = CueInt::Small(10);
        let q_euclid = ops.int_div(&big_neg, &big_div).unwrap();
        let r_euclid = ops.int_mod(&big_neg, &big_div).unwrap();
        assert_eq!(q_euclid.mul_int(&big_div).add_int(&r_euclid), big_neg);
        assert!(!r_euclid.is_negative() && r_euclid < big_div);

        // Float canonical hashing & huge exponent addition without OOM
        let f1 = parse_cue_float("1.0").unwrap();
        let f2 = parse_cue_float("1.000").unwrap();
        let f3 = parse_cue_float("10e-1").unwrap();
        assert_eq!(f1, f2);
        assert_eq!(f2, f3);
        assert_eq!(hash_of(&f1), hash_of(&f2));
        assert_eq!(hash_of(&f2), hash_of(&f3));

        let huge_exp = parse_cue_float("1e100000000").unwrap();
        let added = huge_exp
            .add_with_precision(&parse_cue_float("1").unwrap(), 100)
            .unwrap();
        assert_eq!(added, huge_exp);
    }
}
