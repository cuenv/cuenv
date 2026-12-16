//! CUE `"uuid"` standard library package.

use rscue_core::num::CueInt;
use rscue_core::value::{
    BottomKind, MaterializedStruct, MaterializedValue, ValidatorConstraint, ValidatorError,
    ValueKind, ValueView,
};
use uuid::{Uuid, Variant};

use crate::helpers::{require_bytes_or_str, require_int, require_str};
use crate::traits::{
    DefaultStdlibPackage, StdlibPackage, ZeroArgValidatorBuiltin, ZeroArgValidatorBuiltinNewArgs,
};

/// Builds the `"uuid"` standard library package.
pub fn build_package() -> impl StdlibPackage {
    let ns_struct = MaterializedValue::Struct(
        MaterializedStruct::new()
            .with_field(
                "DNS",
                MaterializedValue::string("6ba7b810-9dad-11d1-80b4-00c04fd430c8"),
            )
            .with_field(
                "URL",
                MaterializedValue::string("6ba7b811-9dad-11d1-80b4-00c04fd430c8"),
            )
            .with_field(
                "OID",
                MaterializedValue::string("6ba7b812-9dad-11d1-80b4-00c04fd430c8"),
            )
            .with_field(
                "X500",
                MaterializedValue::string("6ba7b814-9dad-11d1-80b4-00c04fd430c8"),
            )
            .with_field(
                "Nil",
                MaterializedValue::string("00000000-0000-0000-0000-000000000000"),
            ),
    );
    let variants_struct = MaterializedValue::Struct(
        MaterializedStruct::new()
            .with_field("Invalid", MaterializedValue::int(0))
            .with_field("RFC4122", MaterializedValue::int(1))
            .with_field("Reserved", MaterializedValue::int(2))
            .with_field("Microsoft", MaterializedValue::int(3))
            .with_field("Future", MaterializedValue::int(4)),
    );

    DefaultStdlibPackage::new("uuid")
        .with_const("ns", ns_struct)
        .with_const("variants", variants_struct)
        .with_builtin(ZeroArgValidatorBuiltin::new(
            ZeroArgValidatorBuiltinNewArgs {
                package_path: "uuid",
                symbol: "Valid",
                constraint: UuidValidValidator,
                error_on_direct_false: true,
            },
        ))
        .with_fn("Parse", 1..=1, parse_fn)
        .with_fn("URN", 1..=1, urn_fn)
        .with_fn("ToURN", 1..=1, urn_fn)
        .with_fn("FromInt", 1..=1, from_int)
        .with_fn("ToInt", 1..=1, to_int)
        .with_fn("Variant", 1..=1, variant_fn)
        .with_fn("Version", 1..=1, version_fn)
        .with_fn("SHA1", 2..=2, sha1_fn)
        .with_fn("MD5", 2..=2, md5_fn)
}

#[derive(Debug)]
struct UuidValidValidator;

impl ValidatorConstraint for UuidValidValidator {
    fn name(&self) -> &str {
        "uuid.Valid"
    }

    fn expected_kind(&self) -> ValueKind {
        ValueKind::String
    }

    fn validate(&self, value: &dyn ValueView) -> Result<(), ValidatorError> {
        let s = require_str(value, "uuid.Valid")?;
        parse_uuid_str(s).map(|_| ())
    }

    fn describe(&self) -> String {
        "uuid.Valid()".to_string()
    }
}

fn parse_uuid_str(s: &str) -> Result<Uuid, ValidatorError> {
    Uuid::parse_str(s)
        .map_err(|e| ValidatorError::new(BottomKind::EvalError, format!("invalid UUID {s:?}: {e}")))
}

fn parse_fn(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "uuid.Parse")?;
    let u = parse_uuid_str(s)?;
    Ok(MaterializedValue::string(u.hyphenated().to_string()))
}

fn urn_fn(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "uuid.URN")?;
    let u = parse_uuid_str(s)?;
    Ok(MaterializedValue::string(u.urn().to_string()))
}

fn from_int(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let i = require_int(args[0], "uuid.FromInt")?;
    let val = i.to_i128().ok_or_else(|| {
        ValidatorError::new(
            BottomKind::EvalError,
            "uuid.FromInt: integer out of 128-bit range",
        )
    })?;
    let raw = u128::try_from(val).map_err(|_| {
        ValidatorError::new(BottomKind::EvalError, "uuid.FromInt: negative integer")
    })?;
    let u = Uuid::from_u128(raw);
    Ok(MaterializedValue::string(u.hyphenated().to_string()))
}

fn to_int(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "uuid.ToInt")?;
    let u = parse_uuid_str(s)?;
    let val = u.as_u128();
    let big = num_bigint::BigInt::from(val);
    Ok(MaterializedValue::Int(Some(CueInt::from_bigint(big))))
}

fn variant_fn(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "uuid.Variant")?;
    let u = parse_uuid_str(s)?;
    let code = match u.get_variant() {
        Variant::RFC4122 => 1,
        Variant::NCS => 2,
        Variant::Microsoft => 3,
        Variant::Future => 4,
        _ => 0,
    };
    Ok(MaterializedValue::int(code))
}

fn version_fn(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "uuid.Version")?;
    let u = parse_uuid_str(s)?;
    Ok(MaterializedValue::int(
        i64::try_from(u.get_version_num()).unwrap_or(i64::MAX),
    ))
}

fn sha1_fn(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let space = require_str(args[0], "uuid.SHA1 space")?;
    let data = require_bytes_or_str(args[1], "uuid.SHA1 data")?;
    let ns = parse_uuid_str(space)?;
    let u = Uuid::new_v5(&ns, data);
    Ok(MaterializedValue::string(u.hyphenated().to_string()))
}

fn md5_fn(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let space = require_str(args[0], "uuid.MD5 space")?;
    let data = require_bytes_or_str(args[1], "uuid.MD5 data")?;
    let ns = parse_uuid_str(space)?;
    let u = Uuid::new_v3(&ns, data);
    Ok(MaterializedValue::string(u.hyphenated().to_string()))
}
