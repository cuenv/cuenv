//! CUE `"struct"` standard library package.

use std::sync::Arc;

use rscue_core::value::{ValidatorConstraint, ValidatorError, ValueKind, ValueView, ValueViewExt};

use crate::helpers::{require_i64, require_str, require_struct};
use crate::traits::{
    DefaultStdlibPackage, ParameterizedValidatorBuiltin, ParameterizedValidatorBuiltinNewArgs,
    StdlibPackage,
};

/// Builds the `"struct"` standard library package.
#[must_use]
pub fn build_package() -> impl StdlibPackage {
    DefaultStdlibPackage::new("struct")
        .with_builtin(ParameterizedValidatorBuiltin::new(
            ParameterizedValidatorBuiltinNewArgs {
                package_path: "struct",
                symbol: "MinFields",
                constraint_arity: 1,
                error_on_direct_false: false,
                factory: |args| {
                    let n = require_i64(args[0], "struct.MinFields n")?;
                    Ok(Arc::new(FieldCountValidator {
                        is_min: true,
                        limit: n,
                    }))
                },
            },
        ))
        .with_builtin(ParameterizedValidatorBuiltin::new(
            ParameterizedValidatorBuiltinNewArgs {
                package_path: "struct",
                symbol: "MaxFields",
                constraint_arity: 1,
                error_on_direct_false: false,
                factory: |args| {
                    let n = require_i64(args[0], "struct.MaxFields n")?;
                    Ok(Arc::new(FieldCountValidator {
                        is_min: false,
                        limit: n,
                    }))
                },
            },
        ))
        .with_builtin(ParameterizedValidatorBuiltin::new(
            ParameterizedValidatorBuiltinNewArgs {
                package_path: "struct",
                symbol: "HasField",
                constraint_arity: 1,
                error_on_direct_false: false,
                factory: |args| {
                    let name = require_str(args[0], "struct.HasField name")?.to_string();
                    Ok(Arc::new(HasFieldValidator { field_name: name }))
                },
            },
        ))
}

#[derive(Debug)]
struct FieldCountValidator {
    is_min: bool,
    limit: i64,
}

impl ValidatorConstraint for FieldCountValidator {
    fn name(&self) -> &str {
        if self.is_min {
            "struct.MinFields"
        } else {
            "struct.MaxFields"
        }
    }

    fn expected_kind(&self) -> ValueKind {
        ValueKind::Struct
    }

    fn validate(&self, value: &dyn ValueView) -> Result<(), ValidatorError> {
        let s = require_struct(value, self.name())?;
        let count = i64::try_from(
            s.iter_fields()
                .filter(|(info, _)| info.is_exported_data())
                .count(),
        )
        .unwrap_or(i64::MAX);
        if self.is_min {
            if count >= self.limit {
                Ok(())
            } else if !s.struct_is_closed() {
                Err(ValidatorError::incomplete(format!(
                    "len(fields) < MinFields({}) ({count} < {})",
                    self.limit, self.limit
                )))
            } else {
                Err(ValidatorError::conflict(format!(
                    "len(fields) < MinFields({}) ({count} < {})",
                    self.limit, self.limit
                )))
            }
        } else if count <= self.limit {
            Ok(())
        } else {
            Err(ValidatorError::conflict(format!(
                "len(fields) > MaxFields({}) ({count} > {})",
                self.limit, self.limit
            )))
        }
    }

    fn describe(&self) -> String {
        format!("{}({})", self.name(), self.limit)
    }
}

#[derive(Debug)]
struct HasFieldValidator {
    field_name: String,
}

impl ValidatorConstraint for HasFieldValidator {
    fn name(&self) -> &str {
        "struct.HasField"
    }

    fn expected_kind(&self) -> ValueKind {
        ValueKind::Struct
    }

    fn validate(&self, value: &dyn ValueView) -> Result<(), ValidatorError> {
        let s = require_struct(value, "struct.HasField")?;
        let found = s
            .iter_fields()
            .any(|(info, _)| info.is_exported_data() && info.label == self.field_name);
        if found {
            Ok(())
        } else {
            Err(ValidatorError::conflict(format!(
                "struct missing required field {:?}",
                self.field_name
            )))
        }
    }

    fn describe(&self) -> String {
        format!("struct.HasField({:?})", self.field_name)
    }
}
