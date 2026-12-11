//! CUE `"encoding/yaml"` standard library package.

use std::sync::Arc;

use rescue_core::value::{
    MaterializedValue, ValidatorConstraint, ValidatorError, ValueKind, ValueView,
};

use crate::helpers::{
    materialize_view, require_bytes_or_str, validate_against_schema,
};
use crate::traits::{
    DefaultStdlibPackage, ParameterizedValidatorBuiltin, StdlibPackage, ZeroArgValidatorBuiltin,
};
use crate::yaml::{
    is_valid_yaml, marshal_yaml, marshal_yaml_stream, parse_yaml_documents, unmarshal_yaml,
    unmarshal_yaml_stream,
};

/// Builds the `"encoding/yaml"` standard library package.
pub fn build_package() -> impl StdlibPackage {
    DefaultStdlibPackage::new("encoding/yaml")
        .with_builtin(ZeroArgValidatorBuiltin::new(
            "encoding/yaml",
            "Valid",
            YamlValidValidator,
            false,
        ))
        .with_fn("Marshal", 1, 1, marshal)
        .with_fn("MarshalStream", 1, 1, marshal_stream)
        .with_fn("Unmarshal", 1, 1, unmarshal)
        .with_fn("UnmarshalStream", 1, 1, unmarshal_stream)
        .with_builtin(ParameterizedValidatorBuiltin::new(
            "encoding/yaml",
            "Validate",
            1,
            true,
            |args| {
                let schema = materialize_view(args[0])?;
                Ok(Arc::new(YamlValidateConstraint {
                    schema,
                    concrete_required: true,
                }))
            },
        ))
        .with_builtin(ParameterizedValidatorBuiltin::new(
            "encoding/yaml",
            "ValidatePartial",
            1,
            true,
            |args| {
                let schema = materialize_view(args[0])?;
                Ok(Arc::new(YamlValidateConstraint {
                    schema,
                    concrete_required: false,
                }))
            },
        ))
}

#[derive(Debug)]
struct YamlValidValidator;

impl ValidatorConstraint for YamlValidValidator {
    fn name(&self) -> &str {
        "encoding/yaml.Valid"
    }

    fn expected_kind(&self) -> ValueKind {
        ValueKind::String
    }

    fn validate(&self, value: &dyn ValueView) -> Result<(), ValidatorError> {
        let data = require_bytes_or_str(value, "encoding/yaml.Valid")?;
        if is_valid_yaml(data) {
            Ok(())
        } else {
            Err(ValidatorError::conflict("invalid YAML"))
        }
    }

    fn describe(&self) -> String {
        "encoding/yaml.Valid()".to_string()
    }
}

#[derive(Debug)]
struct YamlValidateConstraint {
    schema: MaterializedValue,
    concrete_required: bool,
}

impl ValidatorConstraint for YamlValidateConstraint {
    fn name(&self) -> &str {
        if self.concrete_required {
            "encoding/yaml.Validate"
        } else {
            "encoding/yaml.ValidatePartial"
        }
    }

    fn expected_kind(&self) -> ValueKind {
        ValueKind::String
    }

    fn validate(&self, value: &dyn ValueView) -> Result<(), ValidatorError> {
        let data = require_bytes_or_str(value, self.name())?;
        let docs = parse_yaml_documents(data)?;
        for doc in &docs {
            validate_against_schema(doc, &self.schema, self.concrete_required)?;
        }
        Ok(())
    }

    fn describe(&self) -> String {
        format!("{}(...)", self.name())
    }
}

fn marshal(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    marshal_yaml(args[0]).map(MaterializedValue::string)
}

fn marshal_stream(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    marshal_yaml_stream(args[0]).map(MaterializedValue::string)
}

fn unmarshal(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let src = require_bytes_or_str(args[0], "encoding/yaml.Unmarshal")?;
    unmarshal_yaml(src)
}

fn unmarshal_stream(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let src = require_bytes_or_str(args[0], "encoding/yaml.UnmarshalStream")?;
    unmarshal_yaml_stream(src)
}
