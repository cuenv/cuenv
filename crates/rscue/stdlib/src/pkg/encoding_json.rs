//! CUE `"encoding/json"` standard library package.

use std::sync::Arc;

use rscue_core::value::{
    MaterializedValue, ValidatorConstraint, ValidatorError, ValueKind, ValueView,
};

use crate::helpers::{
    ConcreteRequired, materialize_view, require_bytes_or_str, require_str, validate_against_schema,
};
use crate::json_fmt::{
    compact_json, html_escape_json, indent_json, is_valid_json, marshal_json, marshal_json_stream,
    unmarshal_json, unmarshal_json_stream,
};
use crate::traits::{
    DefaultStdlibPackage, ParameterizedValidatorBuiltin, ParameterizedValidatorBuiltinNewArgs,
    StdlibPackage, ZeroArgValidatorBuiltin, ZeroArgValidatorBuiltinNewArgs,
};

/// Builds the `"encoding/json"` standard library package.
pub fn build_package() -> impl StdlibPackage {
    DefaultStdlibPackage::new("encoding/json")
        .with_builtin(ZeroArgValidatorBuiltin::new(
            ZeroArgValidatorBuiltinNewArgs {
                package_path: "encoding/json",
                symbol: "Valid",
                constraint: JsonValidValidator,
                error_on_direct_false: false,
            },
        ))
        .with_fn("Compact", 1..=1, compact)
        .with_fn("Indent", 3..=3, indent)
        .with_fn("HTMLEscape", 1..=1, html_escape)
        .with_fn("Marshal", 1..=1, marshal)
        .with_fn("MarshalStream", 1..=1, marshal_stream)
        .with_fn("Unmarshal", 1..=1, unmarshal)
        .with_fn("UnmarshalStream", 1..=1, unmarshal_stream)
        .with_builtin(ParameterizedValidatorBuiltin::new(
            ParameterizedValidatorBuiltinNewArgs {
                package_path: "encoding/json",
                symbol: "Validate",
                constraint_arity: 1,
                error_on_direct_false: true,
                factory: |args| {
                    let schema = materialize_view(args[0])?;
                    Ok(Arc::new(JsonValidateConstraint { schema }))
                },
            },
        ))
}

#[derive(Debug)]
struct JsonValidValidator;

impl ValidatorConstraint for JsonValidValidator {
    fn name(&self) -> &str {
        "encoding/json.Valid"
    }

    fn expected_kind(&self) -> ValueKind {
        ValueKind::String
    }

    fn validate(&self, value: &dyn ValueView) -> Result<(), ValidatorError> {
        let data = require_bytes_or_str(value, "encoding/json.Valid")?;
        if is_valid_json(data) {
            Ok(())
        } else {
            Err(ValidatorError::conflict("invalid JSON"))
        }
    }

    fn describe(&self) -> String {
        "encoding/json.Valid()".to_string()
    }
}

#[derive(Debug)]
struct JsonValidateConstraint {
    schema: MaterializedValue,
}

impl ValidatorConstraint for JsonValidateConstraint {
    fn name(&self) -> &str {
        "encoding/json.Validate"
    }

    fn expected_kind(&self) -> ValueKind {
        ValueKind::String
    }

    fn validate(&self, value: &dyn ValueView) -> Result<(), ValidatorError> {
        let data = require_bytes_or_str(value, "encoding/json.Validate")?;
        let parsed = unmarshal_json(data)?;
        validate_against_schema(&parsed, &self.schema, ConcreteRequired::Yes)
    }

    fn describe(&self) -> String {
        "encoding/json.Validate(...)".to_string()
    }
}

fn compact(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let src = require_bytes_or_str(args[0], "encoding/json.Compact")?;
    compact_json(src).map(MaterializedValue::string)
}

fn indent(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let src = require_bytes_or_str(args[0], "encoding/json.Indent src")?;
    let prefix = require_str(args[1], "encoding/json.Indent prefix")?;
    let ind = require_str(args[2], "encoding/json.Indent indent")?;
    indent_json(src, prefix, ind).map(MaterializedValue::string)
}

fn html_escape(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let src = require_bytes_or_str(args[0], "encoding/json.HTMLEscape")?;
    Ok(MaterializedValue::string(html_escape_json(src)))
}

fn marshal(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    marshal_json(args[0]).map(MaterializedValue::string)
}

fn marshal_stream(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    marshal_json_stream(args[0]).map(MaterializedValue::string)
}

fn unmarshal(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let src = require_bytes_or_str(args[0], "encoding/json.Unmarshal")?;
    unmarshal_json(src)
}

fn unmarshal_stream(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let src = require_bytes_or_str(args[0], "encoding/json.UnmarshalStream")?;
    unmarshal_json_stream(src)
}
