//! Universe builtins (`""` package): `len`, `close`, `and`, `or`, `div`, `mod`, `quo`, `rem`, `error`.

use rscue_core::num::{CueInt, CueNumericOps, NumericOps};
use rscue_core::value::{
    BottomKind, DisjunctionVariant, MaterializedValue, ValidatorError, ValueKind, ValueView,
    ValueViewExt,
};

use crate::helpers::{
    check_not_bottom, is_incomplete_kind, materialize_view, require_closed_list, require_int,
    require_str, unify_values, unwrap_default,
};
use crate::traits::{DefaultStdlibPackage, StdlibPackage};

/// Builds the universe (`""`) builtin package.
pub fn build_package() -> impl StdlibPackage {
    DefaultStdlibPackage::new("")
        .with_fn("len", 1..=1, builtin_len)
        .with_fn("div", 2..=2, builtin_div)
        .with_fn("mod", 2..=2, builtin_mod)
        .with_fn("quo", 2..=2, builtin_quo)
        .with_fn("rem", 2..=2, builtin_rem)
        .with_special("close", 1..=1, builtin_close)
        .with_special("and", 1..=1, builtin_and)
        .with_special("or", 1..=1, builtin_or)
        .with_special("error", 1..=1, builtin_error)
}

fn builtin_len(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let v = unwrap_default(args[0]);
    check_not_bottom(v)?;
    match v.kind() {
        ValueKind::String => {
            let s = v.as_str().ok_or_else(|| {
                ValidatorError::incomplete("incomplete string argument in call to len")
            })?;
            Ok(MaterializedValue::Int(Some(CueInt::Small(s.len() as i128))))
        }
        ValueKind::Bytes => {
            let b = v.as_bytes().ok_or_else(|| {
                ValidatorError::incomplete("incomplete bytes argument in call to len")
            })?;
            Ok(MaterializedValue::Int(Some(CueInt::Small(b.len() as i128))))
        }
        ValueKind::List => Ok(MaterializedValue::Int(Some(CueInt::Small(
            v.list_len() as i128
        )))),
        ValueKind::Struct => {
            let count = v
                .iter_fields()
                .filter(|(info, _)| info.is_exported_data())
                .count();
            Ok(MaterializedValue::Int(Some(CueInt::Small(count as i128))))
        }
        k if is_incomplete_kind(k) => Err(ValidatorError::incomplete(format!(
            "incomplete argument of kind {k:?} in call to len"
        ))),
        k => Err(ValidatorError::new(
            BottomKind::EvalError,
            format!("invalid argument type {k:?} in call to len"),
        )),
    }
}

fn builtin_div(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let a = require_int(args[0], "div arg 0")?;
    let b = require_int(args[1], "div arg 1")?;
    let res = CueNumericOps::default()
        .int_div(a, b)
        .map_err(|e| ValidatorError::new(BottomKind::EvalError, e.to_string()))?;
    Ok(MaterializedValue::Int(Some(res)))
}

fn builtin_mod(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let a = require_int(args[0], "mod arg 0")?;
    let b = require_int(args[1], "mod arg 1")?;
    let res = CueNumericOps::default()
        .int_mod(a, b)
        .map_err(|e| ValidatorError::new(BottomKind::EvalError, e.to_string()))?;
    Ok(MaterializedValue::Int(Some(res)))
}

fn builtin_quo(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let a = require_int(args[0], "quo arg 0")?;
    let b = require_int(args[1], "quo arg 1")?;
    let res = CueNumericOps::default()
        .int_quo(a, b)
        .map_err(|e| ValidatorError::new(BottomKind::EvalError, e.to_string()))?;
    Ok(MaterializedValue::Int(Some(res)))
}

fn builtin_rem(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let a = require_int(args[0], "rem arg 0")?;
    let b = require_int(args[1], "rem arg 1")?;
    let res = CueNumericOps::default()
        .int_rem(a, b)
        .map_err(|e| ValidatorError::new(BottomKind::EvalError, e.to_string()))?;
    Ok(MaterializedValue::Int(Some(res)))
}

fn builtin_close(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let v = args[0];
    check_not_bottom(v)?;
    if v.kind() == ValueKind::Top {
        return Err(ValidatorError::incomplete(
            "incomplete argument in call to close",
        ));
    }
    let mut mat = materialize_view(v)?;
    if let MaterializedValue::Struct(ref mut s) = mat {
        s.is_closed = true;
    }
    Ok(mat)
}

fn builtin_and(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let elems = require_closed_list(args[0], "and arg 0")?;
    if elems.is_empty() {
        return Ok(MaterializedValue::Top);
    }
    let mut acc = materialize_view(elems[0])?;
    for elem in &elems[1..] {
        acc = unify_values(&acc, *elem)?;
    }
    Ok(acc)
}

fn builtin_or(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let elems = require_closed_list(args[0], "or arg 0")?;
    if elems.is_empty() {
        return Err(ValidatorError::incomplete("empty list in call to or"));
    }
    if elems.len() == 1 {
        return materialize_view(elems[0]);
    }
    let mut variants = Vec::with_capacity(elems.len());
    for elem in elems {
        variants.push(DisjunctionVariant {
            is_default: false,
            value: materialize_view(elem)?,
        });
    }
    Ok(MaterializedValue::disjunction(variants))
}

fn builtin_error(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let msg = require_str(args[0], "error arg 0")?;
    Err(ValidatorError::new(BottomKind::UserError, msg))
}
