//! Shared `ValueView` extraction, comparison, materialization, and schema validation helpers.

use rscue_core::value::Closed;
use std::cmp::Ordering;
use std::collections::BTreeSet;

use regex::Regex;
use rscue_core::num::{CueInt, CueNumber, CueNumericOps, NumericOps};
use rscue_core::value::{
    BottomData, BottomKind, BoundOp, DisjunctionVariant, MaterializedList, MaterializedStruct,
    MaterializedValue, ValidatorError, ValueKind, ValueView, ValueViewExt,
};

/// Unwraps any unique default branch of a [`ValueKind::Disjunction`] (recursively).
#[inline]
pub fn unwrap_default(mut v: &dyn ValueView) -> &dyn ValueView {
    while v.kind() == ValueKind::Disjunction {
        match v.default_view() {
            Some(def) => v = def,
            None => break,
        }
    }
    v
}

/// Propagates a [`ValueKind::Bottom`] error if `v` is bottom.
///
/// # Errors
///
/// Returns an error if check not bottom fails.
#[inline]
pub fn check_not_bottom(v: &dyn ValueView) -> Result<(), ValidatorError> {
    if v.kind() == ValueKind::Bottom {
        if let Some(info) = v.bottom_info() {
            return Err(ValidatorError::new(info.kind, info.message.into_owned()));
        }
        return Err(ValidatorError::conflict("bottom value"));
    }
    Ok(())
}

/// Returns `true` if `kind` represents an unresolved/incomplete lattice value rather than a type mismatch.
#[inline]
#[must_use]
pub fn is_incomplete_kind(kind: ValueKind) -> bool {
    matches!(
        kind,
        ValueKind::Top
            | ValueKind::Number
            | ValueKind::Bound
            | ValueKind::Disjunction
            | ValueKind::Validator
    )
}

/// Extracts a concrete `bool` argument.
///
/// # Errors
///
/// Returns an error if require bool fails.
pub fn require_bool(v: &dyn ValueView, arg_desc: &str) -> Result<bool, ValidatorError> {
    let v = unwrap_default(v);
    check_not_bottom(v)?;
    if let Some(b) = v.as_bool() {
        return Ok(b);
    }
    if v.kind() == ValueKind::Bool || is_incomplete_kind(v.kind()) {
        return Err(ValidatorError::incomplete(format!(
            "incomplete {arg_desc}: expected concrete bool"
        )));
    }
    Err(ValidatorError::new(
        BottomKind::EvalError,
        format!(
            "cannot use value of kind {:?} as bool for {arg_desc}",
            v.kind()
        ),
    ))
}

/// Extracts a concrete `&CueInt` argument.
///
/// # Errors
///
/// Returns an error if require int fails.
pub fn require_int<'a>(v: &'a dyn ValueView, arg_desc: &str) -> Result<&'a CueInt, ValidatorError> {
    let v = unwrap_default(v);
    check_not_bottom(v)?;
    if let Some(i) = v.as_int() {
        return Ok(i);
    }
    if v.kind() == ValueKind::Int || is_incomplete_kind(v.kind()) {
        return Err(ValidatorError::incomplete(format!(
            "incomplete {arg_desc}: expected concrete int"
        )));
    }
    Err(ValidatorError::new(
        BottomKind::EvalError,
        format!(
            "cannot use value of kind {:?} as int for {arg_desc}",
            v.kind()
        ),
    ))
}

/// Extracts a concrete `i64` argument.
///
/// # Errors
///
/// Returns an error if require i64 fails.
pub fn require_i64(v: &dyn ValueView, arg_desc: &str) -> Result<i64, ValidatorError> {
    let i = require_int(v, arg_desc)?;
    i.to_i64().ok_or_else(|| {
        ValidatorError::new(
            BottomKind::EvalError,
            format!("integer {i} overflows i64 in {arg_desc}"),
        )
    })
}

/// Extracts a concrete `CueNumber` (either `CueInt` or `CueFloat`).
///
/// # Errors
///
/// Returns an error if require number fails.
pub fn require_number(v: &dyn ValueView, arg_desc: &str) -> Result<CueNumber, ValidatorError> {
    let v = unwrap_default(v);
    check_not_bottom(v)?;
    if let Some(n) = v.as_number() {
        return Ok(n);
    }
    if matches!(v.kind(), ValueKind::Int | ValueKind::Float) || is_incomplete_kind(v.kind()) {
        return Err(ValidatorError::incomplete(format!(
            "incomplete {arg_desc}: expected concrete number"
        )));
    }
    Err(ValidatorError::new(
        BottomKind::EvalError,
        format!(
            "cannot use value of kind {:?} as number for {arg_desc}",
            v.kind()
        ),
    ))
}

/// Converts a concrete CUE number to `f64`.
///
/// # Errors
///
/// Returns an error if cue number to f64 fails.
pub fn cue_number_to_f64(num: &CueNumber) -> Result<f64, ValidatorError> {
    let s = match num {
        CueNumber::Int(i) => i.to_string(),
        CueNumber::Float(f) => f.to_string(),
    };
    s.parse::<f64>().map_err(|_| {
        ValidatorError::new(
            BottomKind::EvalError,
            format!("numeric value {s} cannot be represented as float64"),
        )
    })
}

/// Extracts a concrete `f64` argument.
///
/// # Errors
///
/// Returns an error if require f64 fails.
pub fn require_f64(v: &dyn ValueView, arg_desc: &str) -> Result<f64, ValidatorError> {
    let num = require_number(v, arg_desc)?;
    cue_number_to_f64(&num)
}

/// Converts a finite `f64` back into a [`MaterializedValue::Float`].
///
/// # Errors
///
/// Returns an error if f64 to cue value fails.
pub fn f64_to_cue_value(x: f64, fn_name: &str) -> Result<MaterializedValue, ValidatorError> {
    if !x.is_finite() {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            format!("{fn_name}: result is not finite ({x})"),
        ));
    }
    // Canonicalize -0.0 to 0.0 to match CUE decimal semantics.
    let clean = if x == 0.0 { 0.0 } else { x };
    let mut s = format!("{clean}");
    if !s.contains(['.', 'e', 'E']) {
        s.push_str(".0");
    }
    let fl = rscue_core::parse_cue_float(&s)
        .map_err(|e| ValidatorError::new(BottomKind::EvalError, format!("{fn_name}: {e}")))?;
    Ok(MaterializedValue::Float(Some(fl)))
}

/// Extracts a concrete `&str` argument.
///
/// # Errors
///
/// Returns an error if require str fails.
pub fn require_str<'a>(v: &'a dyn ValueView, arg_desc: &str) -> Result<&'a str, ValidatorError> {
    let v = unwrap_default(v);
    check_not_bottom(v)?;
    if let Some(s) = v.as_str() {
        return Ok(s);
    }
    if v.kind() == ValueKind::String || is_incomplete_kind(v.kind()) {
        return Err(ValidatorError::incomplete(format!(
            "incomplete {arg_desc}: expected concrete string"
        )));
    }
    Err(ValidatorError::new(
        BottomKind::EvalError,
        format!(
            "cannot use value of kind {:?} as string for {arg_desc}",
            v.kind()
        ),
    ))
}

/// Extracts a concrete `&[u8]` from either `bytes` or `string`.
///
/// # Errors
///
/// Returns an error if require bytes or str fails.
pub fn require_bytes_or_str<'a>(
    v: &'a dyn ValueView,
    arg_desc: &str,
) -> Result<&'a [u8], ValidatorError> {
    let v = unwrap_default(v);
    check_not_bottom(v)?;
    if let Some(b) = v.as_bytes() {
        return Ok(b);
    }
    if let Some(s) = v.as_str() {
        return Ok(s.as_bytes());
    }
    if matches!(v.kind(), ValueKind::Bytes | ValueKind::String) || is_incomplete_kind(v.kind()) {
        return Err(ValidatorError::incomplete(format!(
            "incomplete {arg_desc}: expected concrete bytes or string"
        )));
    }
    Err(ValidatorError::new(
        BottomKind::EvalError,
        format!(
            "cannot use value of kind {:?} as bytes|string for {arg_desc}",
            v.kind()
        ),
    ))
}

/// Verifies that `v` is `null`.
///
/// # Errors
///
/// Returns an error if require null fails.
pub fn require_null(v: &dyn ValueView, arg_desc: &str) -> Result<(), ValidatorError> {
    let v = unwrap_default(v);
    check_not_bottom(v)?;
    if v.kind() == ValueKind::Null {
        return Ok(());
    }
    if is_incomplete_kind(v.kind()) {
        return Err(ValidatorError::incomplete(format!(
            "incomplete {arg_desc}: expected null"
        )));
    }
    Err(ValidatorError::new(
        BottomKind::EvalError,
        format!(
            "cannot use value of kind {:?} as null for {arg_desc}",
            v.kind()
        ),
    ))
}

/// Extracts list element views, returning `(elements, is_open)`.
///
/// # Errors
///
/// Returns an error if require list raw fails.
pub fn require_list_raw<'a>(
    v: &'a dyn ValueView,
    arg_desc: &str,
) -> Result<(Vec<&'a dyn ValueView>, bool), ValidatorError> {
    let v = unwrap_default(v);
    check_not_bottom(v)?;
    if v.kind() == ValueKind::List {
        let elems: Vec<&dyn ValueView> = v.iter_list().collect();
        return Ok((elems, v.list_is_open()));
    }
    if is_incomplete_kind(v.kind()) {
        return Err(ValidatorError::incomplete(format!(
            "incomplete {arg_desc}: expected list"
        )));
    }
    Err(ValidatorError::new(
        BottomKind::EvalError,
        format!(
            "cannot use value of kind {:?} as list for {arg_desc}",
            v.kind()
        ),
    ))
}

/// Extracts the fixed prefix elements of a list (open lists like `[...string]` evaluate to their prefix).
///
/// # Errors
///
/// Returns an error if require closed list fails.
pub fn require_closed_list<'a>(
    v: &'a dyn ValueView,
    arg_desc: &str,
) -> Result<Vec<&'a dyn ValueView>, ValidatorError> {
    let (elems, _is_open) = require_list_raw(v, arg_desc)?;
    Ok(elems)
}

/// Extracts a concrete list of strings.
///
/// # Errors
///
/// Returns an error if require string list fails.
pub fn require_string_list<'a>(
    v: &'a dyn ValueView,
    arg_desc: &str,
) -> Result<Vec<&'a str>, ValidatorError> {
    let elems = require_closed_list(v, arg_desc)?;
    let mut out = Vec::with_capacity(elems.len());
    for (idx, elem) in elems.into_iter().enumerate() {
        let s = require_str(elem, &format!("{arg_desc}[{idx}]"))?;
        out.push(s);
    }
    Ok(out)
}

/// Extracts a concrete list of [`CueNumber`]s.
///
/// # Errors
///
/// Returns an error if require number list fails.
pub fn require_number_list(
    v: &dyn ValueView,
    arg_desc: &str,
) -> Result<Vec<CueNumber>, ValidatorError> {
    let elems = require_closed_list(v, arg_desc)?;
    let mut out = Vec::with_capacity(elems.len());
    for (idx, elem) in elems.into_iter().enumerate() {
        let n = require_number(elem, &format!("{arg_desc}[{idx}]"))?;
        out.push(n);
    }
    Ok(out)
}

/// Validates that `v` is a struct and returns its unwrapped view.
///
/// # Errors
///
/// Returns an error if require struct fails.
pub fn require_struct<'a>(
    v: &'a dyn ValueView,
    arg_desc: &str,
) -> Result<&'a dyn ValueView, ValidatorError> {
    let v = unwrap_default(v);
    check_not_bottom(v)?;
    if v.kind() == ValueKind::Struct {
        return Ok(v);
    }
    if is_incomplete_kind(v.kind()) {
        return Err(ValidatorError::incomplete(format!(
            "incomplete {arg_desc}: expected struct"
        )));
    }
    Err(ValidatorError::new(
        BottomKind::EvalError,
        format!(
            "cannot use value of kind {:?} as struct for {arg_desc}",
            v.kind()
        ),
    ))
}

/// Ensures `v` is recursively concrete (unwrapping disjunction defaults).
///
/// # Errors
///
/// Returns an error if require concrete fails.
pub fn require_concrete(v: &dyn ValueView, ctx: &str) -> Result<(), ValidatorError> {
    let v = unwrap_default(v);
    check_not_bottom(v)?;
    match v.kind() {
        ValueKind::Null => Ok(()),
        ValueKind::Bool
        | ValueKind::Int
        | ValueKind::Float
        | ValueKind::String
        | ValueKind::Bytes => {
            if v.is_concrete() {
                Ok(())
            } else {
                Err(ValidatorError::incomplete(format!(
                    "non-concrete value in {ctx}"
                )))
            }
        }
        ValueKind::List => {
            for elem in v.iter_list() {
                require_concrete(elem, ctx)?;
            }
            Ok(())
        }
        ValueKind::Struct => {
            for (info, val) in v.iter_fields() {
                if info.is_required {
                    return Err(ValidatorError::incomplete(format!(
                        "missing required field '{}' in {ctx}",
                        info.label
                    )));
                }
                if info.is_exported_data() {
                    require_concrete(val, ctx)?;
                }
            }
            Ok(())
        }
        ValueKind::Top
        | ValueKind::Number
        | ValueKind::Bound
        | ValueKind::Disjunction
        | ValueKind::Validator => Err(ValidatorError::incomplete(format!(
            "non-concrete value of kind {:?} in {ctx}",
            v.kind()
        ))),
        ValueKind::Bottom => unreachable!("checked above"),
    }
}

/// Compares two concrete CUE values for structural equality (`==` semantics).
///
/// Matches Go CUE `Value.Equals`: numbers compare mathematically (`1 == 1.0`),
/// structs compare exported regular non-optional fields ignoring key order,
/// lists compare element-wise. Returns `None` if either value is non-concrete.
///
/// # Errors
///
/// Returns an error if cue values equal fails.
#[expect(
    clippy::expect_used,
    reason = "invariant checked by the surrounding code; the message names it"
)]
pub fn cue_values_equal(a: &dyn ValueView, b: &dyn ValueView) -> Result<bool, ValidatorError> {
    let a = unwrap_default(a);
    let b = unwrap_default(b);
    check_not_bottom(a)?;
    check_not_bottom(b)?;

    if !a.is_concrete() && !matches!(a.kind(), ValueKind::Struct | ValueKind::List) {
        return Err(ValidatorError::incomplete("non-concrete value in equality"));
    }
    if !b.is_concrete() && !matches!(b.kind(), ValueKind::Struct | ValueKind::List) {
        return Err(ValidatorError::incomplete("non-concrete value in equality"));
    }

    let ops = CueNumericOps::default();
    match (a.kind(), b.kind()) {
        (ValueKind::Null, ValueKind::Null) => Ok(true),
        (ValueKind::Bool, ValueKind::Bool) => Ok(a.as_bool() == b.as_bool()),
        (ValueKind::Int | ValueKind::Float, ValueKind::Int | ValueKind::Float) => {
            let Some(na) = a.as_number() else {
                return Err(ValidatorError::incomplete("non-concrete number"));
            };
            let Some(nb) = b.as_number() else {
                return Err(ValidatorError::incomplete("non-concrete number"));
            };
            Ok(ops.eq_num(&na, &nb))
        }
        (ValueKind::String, ValueKind::String) => Ok(a.as_str() == b.as_str()),
        (ValueKind::Bytes, ValueKind::Bytes) => Ok(a.as_bytes() == b.as_bytes()),
        (ValueKind::List, ValueKind::List) => {
            if a.list_len() != b.list_len() {
                return Ok(false);
            }
            for i in 0..a.list_len() {
                let ea = a.list_elem(i).expect("index in range");
                let eb = b.list_elem(i).expect("index in range");
                if !cue_values_equal(ea, eb)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        (ValueKind::Struct, ValueKind::Struct) => {
            let fa: Vec<_> = a
                .iter_fields()
                .filter(|(info, _)| info.is_exported_data())
                .collect();
            let fb: Vec<_> = b
                .iter_fields()
                .filter(|(info, _)| info.is_exported_data())
                .collect();
            if fa.len() != fb.len() {
                return Ok(false);
            }
            for (info_a, val_a) in fa {
                let Some(val_b) = fb
                    .iter()
                    .find(|(info_b, _)| info_b.label == info_a.label)
                    .map(|(_, v)| *v)
                else {
                    return Ok(false);
                };
                if !cue_values_equal(val_a, val_b)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Compares two ordered concrete CUE values (`number`, `string`, or `bytes`).
///
/// # Errors
///
/// Returns an error if cue values cmp fails.
pub fn cue_values_cmp(a: &dyn ValueView, b: &dyn ValueView) -> Result<Ordering, ValidatorError> {
    let a = unwrap_default(a);
    let b = unwrap_default(b);
    check_not_bottom(a)?;
    check_not_bottom(b)?;

    let ops = CueNumericOps::default();
    match (a.kind(), b.kind()) {
        (ValueKind::Int | ValueKind::Float, ValueKind::Int | ValueKind::Float) => {
            let Some(na) = a.as_number() else {
                return Err(ValidatorError::incomplete("non-concrete number"));
            };
            let Some(nb) = b.as_number() else {
                return Err(ValidatorError::incomplete("non-concrete number"));
            };
            Ok(ops.cmp_num(&na, &nb))
        }
        (ValueKind::String, ValueKind::String) => {
            let sa = require_str(a, "comparison")?;
            let sb = require_str(b, "comparison")?;
            Ok(sa.cmp(sb))
        }
        (ValueKind::Bytes, ValueKind::Bytes) => {
            let ba = require_bytes_or_str(a, "comparison")?;
            let bb = require_bytes_or_str(b, "comparison")?;
            Ok(ba.cmp(bb))
        }
        _ if is_incomplete_kind(a.kind()) || is_incomplete_kind(b.kind()) => Err(
            ValidatorError::incomplete("non-concrete value in comparison"),
        ),
        _ => Err(ValidatorError::conflict(format!(
            "cannot compare {:?} and {:?}",
            a.kind(),
            b.kind()
        ))),
    }
}

/// Deeply converts any [`ValueView`] into an owned [`MaterializedValue`].
///
/// # Errors
///
/// Returns an error if materialize view fails.
pub fn materialize_view(v: &dyn ValueView) -> Result<MaterializedValue, ValidatorError> {
    match v.kind() {
        ValueKind::Top => Ok(MaterializedValue::Top),
        ValueKind::Bottom => {
            let data = if let Some(info) = v.bottom_info() {
                BottomData {
                    kind: info.kind,
                    message: info.message.into_owned(),
                    span: info.span,
                    code: info.code.map(|c| c.into_owned()),
                }
            } else {
                BottomData::new(BottomKind::Conflict, "bottom")
            };
            Ok(MaterializedValue::Bottom(data))
        }
        ValueKind::Null => Ok(MaterializedValue::Null),
        ValueKind::Bool => Ok(MaterializedValue::Bool(v.as_bool())),
        ValueKind::Int => Ok(MaterializedValue::Int(v.as_int().cloned())),
        ValueKind::Float => Ok(MaterializedValue::Float(v.as_float().cloned())),
        ValueKind::Number => Ok(MaterializedValue::Number),
        ValueKind::String => Ok(MaterializedValue::String(v.as_str().map(str::to_string))),
        ValueKind::Bytes => Ok(MaterializedValue::Bytes(v.as_bytes().map(|b| b.to_vec()))),
        ValueKind::Struct => {
            let mut s = MaterializedStruct::new().closed(if v.struct_is_closed() {
                Closed::Yes
            } else {
                Closed::No
            });
            s.attrs = v.struct_attrs().to_vec();
            for (info, field_val) in v.iter_fields() {
                s = s.with_field_info(info, materialize_view(field_val)?);
            }
            for (pat, constraint) in v.iter_pattern_constraints() {
                s = s.with_pattern(materialize_view(pat)?, materialize_view(constraint)?);
            }
            Ok(MaterializedValue::Struct(s))
        }
        ValueKind::List => {
            let mut elems = Vec::with_capacity(v.list_len());
            for elem in v.iter_list() {
                elems.push(materialize_view(elem)?);
            }
            if v.list_is_open() {
                let open_elem = match v.list_open_elem() {
                    Some(oe) => Some(materialize_view(oe)?),
                    None => None,
                };
                Ok(MaterializedValue::List(MaterializedList::open(
                    elems, open_elem,
                )))
            } else {
                Ok(MaterializedValue::List(MaterializedList::closed(elems)))
            }
        }
        ValueKind::Bound => {
            let mut bounds = Vec::with_capacity(v.bound_len());
            for (op, rhs) in v.iter_bounds() {
                bounds.push((op, materialize_view(rhs)?));
            }
            Ok(MaterializedValue::Bound(bounds))
        }
        ValueKind::Disjunction => {
            let mut variants = Vec::with_capacity(v.disjunction_len());
            for (is_default, branch) in v.iter_disjunction() {
                variants.push(DisjunctionVariant {
                    is_default,
                    value: materialize_view(branch)?,
                });
            }
            Ok(MaterializedValue::disjunction(variants))
        }
        ValueKind::Validator => {
            // `ValidatorConstraint` is trait-object borrowed; if called via `materialize_view`
            // outside `MaterializedValue`, preserve its description or return incomplete if uncloneable.
            Err(ValidatorError::new(
                BottomKind::EvalError,
                format!(
                    "cannot clone borrowed validator {:?} into MaterializedValue",
                    v.validator().map(|c| c.describe())
                ),
            ))
        }
    }
}

/// The `ConcreteRequired` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConcreteRequired {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

/// Validates concrete/decoded data `val` against a CUE schema/constraint `schema`.
///
/// Supports scalars, exact `int` vs `float` vs `number`, bounds (`!=`, `<`, `<=`, `>`, `>=`,
/// `=~`, `!~`), validators, disjunctions, open/closed lists, and structs (required `!`,
/// optional `?`, closedness, and pattern constraints).
///
/// When `concrete_required` is `true`, missing regular/required struct fields or unresolved
/// schema constraints are rejected (`encoding/json.Validate`, `encoding/yaml.Validate`, `list.MatchN`).
/// When `false` (`encoding/yaml.ValidatePartial`), non-conflicting incomplete constraints pass.
///
/// # Errors
///
/// Returns an error if validate against schema fails.
#[expect(
    clippy::expect_used,
    reason = "invariant checked by the surrounding code; the message names it"
)]
#[expect(
    clippy::branches_sharing_code,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
pub fn validate_against_schema(
    val: &dyn ValueView,
    schema: &dyn ValueView,
    concrete_required: ConcreteRequired,
) -> Result<(), ValidatorError> {
    let concrete_required = matches!(concrete_required, ConcreteRequired::Yes);
    let val = unwrap_default(val);
    check_not_bottom(val)?;
    check_not_bottom(schema)?;

    match schema.kind() {
        ValueKind::Top => {
            if concrete_required {
                require_concrete(val, "validation")?;
            }
            Ok(())
        }
        ValueKind::Bottom => unreachable!("checked above"),
        ValueKind::Null => {
            if val.kind() == ValueKind::Null
                || (!concrete_required && is_incomplete_kind(val.kind()))
            {
                Ok(())
            } else {
                Err(ValidatorError::conflict(format!(
                    "conflicting values {:?} and null",
                    val.kind()
                )))
            }
        }
        ValueKind::Bool => {
            if val.kind() != ValueKind::Bool {
                if !concrete_required && is_incomplete_kind(val.kind()) {
                    return Ok(());
                }
                return Err(ValidatorError::conflict(format!(
                    "mismatched types {:?} and bool",
                    val.kind()
                )));
            }
            if let Some(expected) = schema.as_bool() {
                match val.as_bool() {
                    Some(actual) if actual == expected => Ok(()),
                    Some(actual) => Err(ValidatorError::conflict(format!(
                        "conflicting values {actual} and {expected}"
                    ))),
                    None if !concrete_required => Ok(()),
                    None => Err(ValidatorError::incomplete("incomplete bool value")),
                }
            } else if concrete_required && !val.is_concrete() {
                Err(ValidatorError::incomplete("incomplete bool value"))
            } else {
                Ok(())
            }
        }
        ValueKind::Int => {
            if val.kind() != ValueKind::Int {
                if !concrete_required && matches!(val.kind(), ValueKind::Top | ValueKind::Number) {
                    return Ok(());
                }
                return Err(ValidatorError::conflict(format!(
                    "mismatched types {:?} and int",
                    val.kind()
                )));
            }
            if let Some(expected) = schema.as_int() {
                match val.as_int() {
                    Some(actual) if actual == expected => Ok(()),
                    Some(actual) => Err(ValidatorError::conflict(format!(
                        "conflicting values {actual} and {expected}"
                    ))),
                    None if !concrete_required => Ok(()),
                    None => Err(ValidatorError::incomplete("incomplete int value")),
                }
            } else if concrete_required && !val.is_concrete() {
                Err(ValidatorError::incomplete("incomplete int value"))
            } else {
                Ok(())
            }
        }
        ValueKind::Float => {
            if val.kind() != ValueKind::Float {
                if !concrete_required && matches!(val.kind(), ValueKind::Top | ValueKind::Number) {
                    return Ok(());
                }
                return Err(ValidatorError::conflict(format!(
                    "mismatched types {:?} and float",
                    val.kind()
                )));
            }
            if let Some(expected) = schema.as_float() {
                match val.as_float() {
                    Some(actual) if actual == expected => Ok(()),
                    Some(actual) => Err(ValidatorError::conflict(format!(
                        "conflicting values {actual} and {expected}"
                    ))),
                    None if !concrete_required => Ok(()),
                    None => Err(ValidatorError::incomplete("incomplete float value")),
                }
            } else if concrete_required && !val.is_concrete() {
                Err(ValidatorError::incomplete("incomplete float value"))
            } else {
                Ok(())
            }
        }
        ValueKind::Number => {
            if !matches!(
                val.kind(),
                ValueKind::Int | ValueKind::Float | ValueKind::Number
            ) {
                if !concrete_required && is_incomplete_kind(val.kind()) {
                    return Ok(());
                }
                return Err(ValidatorError::conflict(format!(
                    "mismatched types {:?} and number",
                    val.kind()
                )));
            }
            if concrete_required && !val.is_concrete() {
                Err(ValidatorError::incomplete("incomplete number value"))
            } else {
                Ok(())
            }
        }
        ValueKind::String => {
            if val.kind() != ValueKind::String {
                if !concrete_required && is_incomplete_kind(val.kind()) {
                    return Ok(());
                }
                return Err(ValidatorError::conflict(format!(
                    "mismatched types {:?} and string",
                    val.kind()
                )));
            }
            if let Some(expected) = schema.as_str() {
                match val.as_str() {
                    Some(actual) if actual == expected => Ok(()),
                    Some(actual) => Err(ValidatorError::conflict(format!(
                        "conflicting values {actual:?} and {expected:?}"
                    ))),
                    None if !concrete_required => Ok(()),
                    None => Err(ValidatorError::incomplete("incomplete string value")),
                }
            } else if concrete_required && !val.is_concrete() {
                Err(ValidatorError::incomplete("incomplete string value"))
            } else {
                Ok(())
            }
        }
        ValueKind::Bytes => {
            if val.kind() != ValueKind::Bytes {
                if !concrete_required && is_incomplete_kind(val.kind()) {
                    return Ok(());
                }
                return Err(ValidatorError::conflict(format!(
                    "mismatched types {:?} and bytes",
                    val.kind()
                )));
            }
            if let Some(expected) = schema.as_bytes() {
                match val.as_bytes() {
                    Some(actual) if actual == expected => Ok(()),
                    Some(_) => Err(ValidatorError::conflict("conflicting bytes values")),
                    None if !concrete_required => Ok(()),
                    None => Err(ValidatorError::incomplete("incomplete bytes value")),
                }
            } else if concrete_required && !val.is_concrete() {
                Err(ValidatorError::incomplete("incomplete bytes value"))
            } else {
                Ok(())
            }
        }
        ValueKind::Bound => validate_against_bounds(
            val,
            schema,
            if concrete_required {
                ConcreteRequired::Yes
            } else {
                ConcreteRequired::No
            },
        ),
        ValueKind::Validator => {
            let Some(validator) = schema.validator() else {
                return Err(ValidatorError::incomplete("missing validator constraint"));
            };
            if !val.is_concrete() && !concrete_required {
                return Ok(());
            }
            validator.validate(val)
        }
        ValueKind::Disjunction => {
            if schema.disjunction_len() == 0 {
                return Err(ValidatorError::conflict("empty disjunction"));
            }
            let mut last_err = ValidatorError::conflict("no disjunction branch matched");
            for (_, branch) in schema.iter_disjunction() {
                match validate_against_schema(
                    val,
                    branch,
                    if concrete_required {
                        ConcreteRequired::Yes
                    } else {
                        ConcreteRequired::No
                    },
                ) {
                    Ok(()) => return Ok(()),
                    Err(e) => last_err = e,
                }
            }
            Err(last_err)
        }
        ValueKind::List => {
            if val.kind() != ValueKind::List {
                if !concrete_required && is_incomplete_kind(val.kind()) {
                    return Ok(());
                }
                return Err(ValidatorError::conflict(format!(
                    "mismatched types {:?} and list",
                    val.kind()
                )));
            }
            let val_len = val.list_len();
            let sch_len = schema.list_len();
            if schema.list_is_open() {
                if val_len < sch_len {
                    if !concrete_required && val.list_is_open() {
                        // prefix elements checked below
                    } else {
                        return Err(ValidatorError::conflict(format!(
                            "list length {val_len} is smaller than minimum {sch_len}"
                        )));
                    }
                }
                for i in 0..val_len.min(sch_len) {
                    let ev = val.list_elem(i).expect("index in range");
                    let es = schema.list_elem(i).expect("index in range");
                    validate_against_schema(
                        ev,
                        es,
                        if concrete_required {
                            ConcreteRequired::Yes
                        } else {
                            ConcreteRequired::No
                        },
                    )?;
                }
                if let Some(open_elem) = schema.list_open_elem() {
                    for i in sch_len..val_len {
                        let ev = val.list_elem(i).expect("index in range");
                        validate_against_schema(
                            ev,
                            open_elem,
                            if concrete_required {
                                ConcreteRequired::Yes
                            } else {
                                ConcreteRequired::No
                            },
                        )?;
                    }
                }
                Ok(())
            } else {
                if val_len != sch_len {
                    return Err(ValidatorError::conflict(format!(
                        "list length {val_len} does not match expected {sch_len}"
                    )));
                }
                for i in 0..sch_len {
                    let ev = val.list_elem(i).expect("index in range");
                    let es = schema.list_elem(i).expect("index in range");
                    validate_against_schema(
                        ev,
                        es,
                        if concrete_required {
                            ConcreteRequired::Yes
                        } else {
                            ConcreteRequired::No
                        },
                    )?;
                }
                Ok(())
            }
        }
        ValueKind::Struct => {
            if val.kind() != ValueKind::Struct {
                if !concrete_required && is_incomplete_kind(val.kind()) {
                    return Ok(());
                }
                return Err(ValidatorError::conflict(format!(
                    "mismatched types {:?} and struct",
                    val.kind()
                )));
            }
            let mut matched_val_fields: BTreeSet<String> = BTreeSet::new();

            for (s_info, s_val) in schema.iter_fields() {
                if !s_info.label_kind.is_regular() {
                    continue;
                }
                if let Some(v_field) = val.lookup_field(&s_info.label) {
                    matched_val_fields.insert(s_info.label.clone());
                    validate_against_schema(
                        v_field,
                        s_val,
                        if concrete_required {
                            ConcreteRequired::Yes
                        } else {
                            ConcreteRequired::No
                        },
                    )?;
                } else if (s_info.is_required || !s_info.is_optional) && concrete_required {
                    return Err(ValidatorError::incomplete(format!(
                        "missing required/regular field '{}'",
                        s_info.label
                    )));
                }
            }

            let is_closed = schema.struct_is_closed();
            let has_patterns = schema.pattern_constraint_len() > 0;
            for (v_info, v_field) in val.iter_fields() {
                if !v_info.is_exported_data() {
                    continue;
                }
                let mut allowed_by_schema = matched_val_fields.contains(&v_info.label);
                if has_patterns {
                    let key_val = MaterializedValue::string(v_info.label.clone());
                    for (pat, constraint) in schema.iter_pattern_constraints() {
                        if validate_against_schema(&key_val, pat, ConcreteRequired::No).is_ok() {
                            allowed_by_schema = true;
                            validate_against_schema(
                                v_field,
                                constraint,
                                if concrete_required {
                                    ConcreteRequired::Yes
                                } else {
                                    ConcreteRequired::No
                                },
                            )?;
                        }
                    }
                }
                if is_closed && !allowed_by_schema {
                    return Err(ValidatorError::new(
                        BottomKind::NotAllowedField,
                        format!("field '{}' not allowed in closed struct", v_info.label),
                    ));
                }
            }
            Ok(())
        }
    }
}

fn validate_against_bounds(
    val: &dyn ValueView,
    schema: &dyn ValueView,
    concrete_required: ConcreteRequired,
) -> Result<(), ValidatorError> {
    let concrete_required = matches!(concrete_required, ConcreteRequired::Yes);
    if val.kind() == ValueKind::Top {
        return if concrete_required {
            Err(ValidatorError::incomplete("incomplete value against bound"))
        } else {
            Ok(())
        };
    }

    for (op, bound_val) in schema.iter_bounds() {
        let bound_val = unwrap_default(bound_val);
        check_not_bottom(bound_val)?;
        match op {
            BoundOp::Ne => {
                if bound_val.kind() == ValueKind::Null && val.kind() != ValueKind::Null {
                    continue;
                }
                if val.is_concrete() && bound_val.is_concrete() {
                    if cue_values_equal(val, bound_val)? {
                        return Err(ValidatorError::conflict(
                            "value violates != bound constraint",
                        ));
                    }
                } else if concrete_required {
                    return Err(ValidatorError::incomplete("incomplete value for != bound"));
                }
            }
            BoundOp::Lt | BoundOp::Le | BoundOp::Gt | BoundOp::Ge => {
                if !val.is_concrete() {
                    if concrete_required {
                        return Err(ValidatorError::incomplete("incomplete value for bound"));
                    }
                    continue;
                }
                let ord = cue_values_cmp(val, bound_val)?;
                let ok = match op {
                    BoundOp::Lt => ord == Ordering::Less,
                    BoundOp::Le => ord != Ordering::Greater,
                    BoundOp::Gt => ord == Ordering::Greater,
                    BoundOp::Ge => ord != Ordering::Less,
                    _ => unreachable!(),
                };
                if !ok {
                    return Err(ValidatorError::conflict(format!(
                        "value does not satisfy {op} bound"
                    )));
                }
            }
            BoundOp::Match | BoundOp::NotMatch => {
                let pat = require_str(bound_val, "regex bound")?;
                let target = match val.as_str() {
                    Some(s) => s,
                    None if val.kind() == ValueKind::Bytes => {
                        let b = val.as_bytes().ok_or_else(|| {
                            ValidatorError::incomplete("incomplete bytes for regex bound")
                        })?;
                        std::str::from_utf8(b).map_err(|_| {
                            ValidatorError::conflict("bytes are not valid UTF-8 for regex match")
                        })?
                    }
                    None if !concrete_required && is_incomplete_kind(val.kind()) => continue,
                    None => {
                        return Err(ValidatorError::conflict(format!(
                            "cannot apply regex bound {op} to {:?}",
                            val.kind()
                        )));
                    }
                };
                let re = Regex::new(pat).map_err(|e| {
                    ValidatorError::new(BottomKind::EvalError, format!("invalid regex: {e}"))
                })?;
                let matched = re.is_match(target);
                let ok = if op == BoundOp::Match {
                    matched
                } else {
                    !matched
                };
                if !ok {
                    return Err(ValidatorError::conflict(format!(
                        "string {target:?} does not satisfy {op} {pat:?}"
                    )));
                }
            }
        }
    }
    Ok(())
}

/// Unifies two [`ValueView`]s into a [`MaterializedValue`] (used by universe `and(...)`).
///
/// # Errors
///
/// Returns an error if unify values fails.
#[expect(
    clippy::expect_used,
    reason = "invariant checked by the surrounding code; the message names it"
)]
pub fn unify_values(
    a: &dyn ValueView,
    b: &dyn ValueView,
) -> Result<MaterializedValue, ValidatorError> {
    let a = unwrap_default(a);
    let b = unwrap_default(b);
    check_not_bottom(a)?;
    check_not_bottom(b)?;

    if a.kind() == ValueKind::Top {
        return materialize_view(b);
    }
    if b.kind() == ValueKind::Top {
        return materialize_view(a);
    }

    match (a.kind(), b.kind()) {
        (ValueKind::Number, ValueKind::Int | ValueKind::Float | ValueKind::Number) => {
            materialize_view(b)
        }
        (ValueKind::Int | ValueKind::Float, ValueKind::Number) => materialize_view(a),
        (ValueKind::Bound, ValueKind::Bound) => {
            let mut bounds = Vec::with_capacity(a.bound_len() + b.bound_len());
            for (op, v) in a.iter_bounds() {
                bounds.push((op, materialize_view(v)?));
            }
            for (op, v) in b.iter_bounds() {
                bounds.push((op, materialize_view(v)?));
            }
            Ok(MaterializedValue::Bound(bounds))
        }
        (ValueKind::Bound, _) => {
            validate_against_schema(b, a, ConcreteRequired::No)?;
            materialize_view(b)
        }
        (_, ValueKind::Bound) => {
            validate_against_schema(a, b, ConcreteRequired::No)?;
            materialize_view(a)
        }
        (ValueKind::Validator, _) => {
            validate_against_schema(b, a, ConcreteRequired::No)?;
            materialize_view(b)
        }
        (_, ValueKind::Validator) => {
            validate_against_schema(a, b, ConcreteRequired::No)?;
            materialize_view(a)
        }
        (ValueKind::Disjunction, _) => {
            let mut matched = Vec::new();
            for (is_def, branch) in a.iter_disjunction() {
                if let Ok(u) = unify_values(branch, b) {
                    matched.push(DisjunctionVariant {
                        is_default: is_def,
                        value: u,
                    });
                }
            }
            if matched.is_empty() {
                Err(ValidatorError::conflict("no disjunction branch unified"))
            } else if matched.len() == 1 {
                Ok(matched.remove(0).value)
            } else {
                Ok(MaterializedValue::disjunction(matched))
            }
        }
        (_, ValueKind::Disjunction) => unify_values(b, a),
        (ValueKind::Struct, ValueKind::Struct) => {
            let mut out =
                MaterializedStruct::new().closed(if a.struct_is_closed() || b.struct_is_closed() {
                    Closed::Yes
                } else {
                    Closed::No
                });
            out.attrs = a.struct_attrs().to_vec();
            out.attrs.extend(b.struct_attrs().iter().cloned());

            let mut keys: Vec<String> = Vec::new();
            for (info, _) in a.iter_fields() {
                if !keys.contains(&info.label) {
                    keys.push(info.label);
                }
            }
            for (info, _) in b.iter_fields() {
                if !keys.contains(&info.label) {
                    keys.push(info.label);
                }
            }

            for key in keys {
                let fa = a.iter_fields().find(|(i, _)| i.label == key);
                let fb = b.iter_fields().find(|(i, _)| i.label == key);
                match (fa, fb) {
                    (Some((ia, va)), Some((ib, vb))) => {
                        let mut merged_info = ia;
                        merged_info.is_optional = merged_info.is_optional && ib.is_optional;
                        merged_info.is_required = merged_info.is_required || ib.is_required;
                        merged_info.attrs.extend(ib.attrs);
                        let merged_val = unify_values(va, vb)?;
                        out = out.with_field_info(merged_info, merged_val);
                    }
                    (Some((ia, va)), None) => {
                        if b.struct_is_closed() && !ia.is_optional && ia.label_kind.is_regular() {
                            return Err(ValidatorError::new(
                                BottomKind::NotAllowedField,
                                format!("field '{key}' not allowed in closed struct"),
                            ));
                        }
                        out = out.with_field_info(ia, materialize_view(va)?);
                    }
                    (None, Some((ib, vb))) => {
                        if a.struct_is_closed() && !ib.is_optional && ib.label_kind.is_regular() {
                            return Err(ValidatorError::new(
                                BottomKind::NotAllowedField,
                                format!("field '{key}' not allowed in closed struct"),
                            ));
                        }
                        out = out.with_field_info(ib, materialize_view(vb)?);
                    }
                    (None, None) => unreachable!(),
                }
            }
            Ok(MaterializedValue::Struct(out))
        }
        (ValueKind::List, ValueKind::List) => {
            if a.list_is_open() || b.list_is_open() {
                return Err(ValidatorError::incomplete("cannot unify open lists"));
            }
            if a.list_len() != b.list_len() {
                return Err(ValidatorError::conflict("mismatched list lengths"));
            }
            let mut elems = Vec::with_capacity(a.list_len());
            for i in 0..a.list_len() {
                let ea = a.list_elem(i).expect("index in range");
                let eb = b.list_elem(i).expect("index in range");
                elems.push(unify_values(ea, eb)?);
            }
            Ok(MaterializedValue::List(MaterializedList::closed(elems)))
        }
        _ => {
            // Same scalar kind or concrete equality
            if a.kind() != b.kind() {
                return Err(ValidatorError::conflict(format!(
                    "mismatched types {:?} and {:?}",
                    a.kind(),
                    b.kind()
                )));
            }
            if !a.is_concrete() {
                return materialize_view(b);
            }
            if !b.is_concrete() {
                return materialize_view(a);
            }
            if cue_values_equal(a, b)? {
                materialize_view(a)
            } else {
                Err(ValidatorError::conflict("conflicting values"))
            }
        }
    }
}
