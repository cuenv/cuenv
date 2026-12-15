//! CUE `"math/bits"` standard library package.

use num_bigint::BigInt;
use rscue_core::num::CueInt;
use rscue_core::value::{BottomKind, MaterializedValue, ValidatorError, ValueView};

use crate::helpers::{require_i64, require_int};
use crate::traits::{DefaultStdlibPackage, StdlibPackage};

/// Builds the `"math/bits"` standard library package.
pub fn build_package() -> impl StdlibPackage {
    DefaultStdlibPackage::new("math/bits")
        .with_fn("Lsh", 2..=2, lsh)
        .with_fn("Rsh", 2..=2, rsh)
        .with_fn("At", 2..=2, at)
        .with_fn("Set", 3..=3, set)
        .with_fn("And", 2..=2, bit_and)
        .with_fn("Or", 2..=2, bit_or)
        .with_fn("Xor", 2..=2, bit_xor)
        .with_fn("Clear", 2..=2, clear)
        .with_fn("Not", 1..=1, bit_not)
        .with_fn("OnesCount", 1..=1, ones_count)
        .with_fn("Len", 1..=1, bit_len)
}

fn lsh(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let x = require_int(args[0], "math/bits.Lsh x")?;
    let n = require_i64(args[1], "math/bits.Lsh n")?;
    if n < 0 {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            "math/bits.Lsh: negative shift count",
        ));
    }
    if n > 1_000_000 {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            "math/bits.Lsh: shift count too large",
        ));
    }
    let res = x.as_bigint().as_ref() << usize::try_from(n).unwrap_or(0);
    Ok(MaterializedValue::Int(Some(CueInt::from_bigint(res))))
}

fn rsh(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let x = require_int(args[0], "math/bits.Rsh x")?;
    let n = require_i64(args[1], "math/bits.Rsh n")?;
    if n < 0 {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            "math/bits.Rsh: negative shift count",
        ));
    }
    let res = x.as_bigint().as_ref() >> usize::try_from(n).unwrap_or(0);
    Ok(MaterializedValue::Int(Some(CueInt::from_bigint(res))))
}

fn at(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let x = require_int(args[0], "math/bits.At x")?;
    let i = require_i64(args[1], "math/bits.At i")?;
    if i < 0 || i > i64::from(i32::MAX) {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            "bit index out of range",
        ));
    }
    let bi = x.as_bigint();
    let mag = bi.magnitude();
    let bit = i64::from(mag.bit(u64::try_from(i).unwrap_or(0)));
    Ok(MaterializedValue::int(bit))
}

fn set(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let x = require_int(args[0], "math/bits.Set x")?;
    let i = require_i64(args[1], "math/bits.Set i")?;
    let bit = require_i64(args[2], "math/bits.Set bit")?;
    if i < 0 || i > i64::from(i32::MAX) {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            "bit index out of range",
        ));
    }
    if bit != 0 && bit != 1 {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            "math/bits.Set: bit must be 0 or 1",
        ));
    }
    let mut bi = x.as_bigint().into_owned();
    bi.set_bit(u64::try_from(i).unwrap_or(0), bit == 1);
    Ok(MaterializedValue::Int(Some(CueInt::from_bigint(bi))))
}

fn bit_and(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let a = require_int(args[0], "math/bits.And a")?;
    let b = require_int(args[1], "math/bits.And b")?;
    let res = a.as_bigint().as_ref() & b.as_bigint().as_ref();
    Ok(MaterializedValue::Int(Some(CueInt::from_bigint(res))))
}

fn bit_or(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let a = require_int(args[0], "math/bits.Or a")?;
    let b = require_int(args[1], "math/bits.Or b")?;
    let res = a.as_bigint().as_ref() | b.as_bigint().as_ref();
    Ok(MaterializedValue::Int(Some(CueInt::from_bigint(res))))
}

fn bit_xor(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let a = require_int(args[0], "math/bits.Xor a")?;
    let b = require_int(args[1], "math/bits.Xor b")?;
    let res = a.as_bigint().as_ref() ^ b.as_bigint().as_ref();
    Ok(MaterializedValue::Int(Some(CueInt::from_bigint(res))))
}

fn clear(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let a = require_int(args[0], "math/bits.Clear a")?;
    let b = require_int(args[1], "math/bits.Clear b")?;
    // Two's complement `a & !b` where `!b == -(b + 1)`
    let not_b: BigInt = -(b.as_bigint().as_ref() + 1u8);
    let res = a.as_bigint().as_ref() & not_b;
    Ok(MaterializedValue::Int(Some(CueInt::from_bigint(res))))
}

fn bit_not(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let a = require_int(args[0], "math/bits.Not a")?;
    let res: BigInt = -(a.as_bigint().as_ref() + 1u8);
    Ok(MaterializedValue::Int(Some(CueInt::from_bigint(res))))
}

fn ones_count(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let x = require_int(args[0], "math/bits.OnesCount x")?;
    let bi = x.as_bigint();
    let count: u64 = bi
        .magnitude()
        .to_u64_digits()
        .into_iter()
        .map(|w| u64::from(w.count_ones()))
        .sum();
    Ok(MaterializedValue::Int(Some(CueInt::Small(i128::from(
        count,
    )))))
}

fn bit_len(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let x = require_int(args[0], "math/bits.Len x")?;
    let bits = x.as_bigint().bits();
    Ok(MaterializedValue::Int(Some(CueInt::Small(i128::from(
        bits,
    )))))
}
