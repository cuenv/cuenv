//! Environment schema value DTOs.
//!
//! Async secret resolution for these values lives in `cuenv-core`
//! (`EnvValueExt`); this module holds only the serde types and pure helpers.

use crate::scoped::{SCOPED_MARKER, ScopedConflict, ScopedValue};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Placeholder for redacted secrets; mirrors `cuenv_events::REDACTED_PLACEHOLDER`.
const REDACTED_PLACEHOLDER: &str = "*_*";

/// Why a null environment variable value is rejected.
const NULL_VALUE: &str = "environment variable value is null; an incomplete CUE value (for example \
                          `string` with no value) is exported as null";

/// Why `#EnvPassthrough` is rejected in `vars`.
const PASSTHROUGH_UNSUPPORTED: &str = "environment variable `#EnvPassthrough` is supported only in a task's `env`, \
     where it forwards a variable of the process running cuenv; `vars` \
     takes a value, a secret, an interpolated array or a scoped value";

/// Why `{ value, policies }` is rejected.
const POLICIES_REMOVED: &str = "environment variable `{ value, policies }` was removed in 1.0: a variable reaches only \
     the consumers that name it in their own `env` (`NAME: vars.NAME`), so there is no \
     allowlist to write; run `cuenv migrate env` to rewrite the project";

/// A part of an interpolated environment variable value.
/// Can be a literal string or a secret that needs runtime resolution.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum EnvPart {
    /// A secret that needs runtime resolution (must come first for serde untagged)
    Secret(crate::secrets::Secret),
    /// A literal string value
    Literal(String),
}

impl EnvPart {
    /// Check if this part is a secret
    #[must_use]
    pub fn is_secret(&self) -> bool {
        matches!(self, Self::Secret(_))
    }
}

/// Simple environment variable values (non-recursive)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum EnvValueSimple {
    /// A secret that needs runtime resolution
    Secret(crate::secrets::Secret),
    /// An interpolated value composed of literal strings and secrets
    Interpolated(Vec<EnvPart>),
    /// A simple string value
    String(String),
    /// An integer value
    Int(i64),
    /// A boolean value
    Bool(bool),
}

/// Environment variable values can be strings, integers, booleans, secrets,
/// interpolated arrays, or scoped values.
/// When exported to actual environment, these will always be strings.
///
/// Deserialization chooses the variant from the JSON shape and reports why a
/// value does not fit: an incomplete CUE value
/// (exported as `null`), is named instead of "did not match any variant".
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(untagged)]
pub enum EnvValue {
    /// A secret that needs runtime resolution: an object with a `resolver`.
    Secret(crate::secrets::Secret),
    /// An interpolated value composed of literals and secrets: a list.
    Interpolated(Vec<EnvPart>),
    /// A value with a `default` and one value per environment or context
    /// (`schema.#Scoped`). Select it with [`EnvValue::flatten`] before use.
    Scoped(Box<ScopedValue>),
    /// A simple string value
    String(String),
    /// An integer value
    Int(i64),
    /// A boolean value
    Bool(bool),
}

impl EnvValue {
    fn from_json(value: serde_json::Value) -> Result<Self, String> {
        use serde_json::Value;
        match value {
            Value::String(text) => Ok(Self::String(text)),
            Value::Bool(flag) => Ok(Self::Bool(flag)),
            Value::Number(number) => number.as_i64().map(Self::Int).ok_or_else(|| {
                format!("environment variable value {number} must be an integer, string or boolean")
            }),
            Value::Array(_) => serde_json::from_value(value)
                .map(Self::Interpolated)
                .map_err(|error| {
                    format!("invalid interpolated environment variable value: {error}")
                }),
            Value::Object(fields) => {
                if fields.contains_key("cuenvPassthrough") {
                    return Err(PASSTHROUGH_UNSUPPORTED.to_string());
                }
                if fields.contains_key(SCOPED_MARKER) {
                    return ScopedValue::from_fields(fields)
                        .map(|scoped| Self::Scoped(Box::new(scoped)));
                }
                if fields.contains_key("policies")
                    || (fields.contains_key("value") && !fields.contains_key("resolver"))
                {
                    return Err(POLICIES_REMOVED.to_string());
                }
                serde_json::from_value(Value::Object(fields))
                    .map(Self::Secret)
                    .map_err(|error| format!("invalid environment variable secret: {error}"))
            }
            Value::Null => Err(NULL_VALUE.to_string()),
        }
    }
}

impl<'de> Deserialize<'de> for EnvValue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        Self::from_json(value).map_err(serde::de::Error::custom)
    }
}

/// What one consumer (`exec` command, `shell`) receives: the variables it
/// names in its own `env`, each an entry of `vars` or a value of its own.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct ConsumerEnv {
    /// The variables the consumer receives.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub env: HashMap<String, EnvValue>,
}

/// Which value of a scoped variable to select.
#[derive(Debug, Clone, Copy, Default)]
pub struct EnvSelection<'a> {
    /// The selected environment (`-e`, `CUENV_ENVIRONMENT`).
    pub environment: Option<&'a str>,
    /// The names of the active contexts.
    pub contexts: &'a [String],
}

impl EnvValueSimple {
    /// The value as a string; secrets are redacted as `*_*`.
    #[must_use]
    pub fn to_string_value(&self) -> String {
        match self {
            Self::String(s) => s.clone(),
            Self::Int(i) => i.to_string(),
            Self::Bool(b) => b.to_string(),
            Self::Secret(_) => REDACTED_PLACEHOLDER.to_string(),
            Self::Interpolated(parts) => EnvValue::parts_to_string_value(parts),
        }
    }

    /// Whether the value is, or is built around, a secret.
    #[must_use]
    pub fn is_secret(&self) -> bool {
        match self {
            Self::Secret(_) => true,
            Self::Interpolated(parts) => parts.iter().any(EnvPart::is_secret),
            _ => false,
        }
    }
}

impl From<EnvValueSimple> for EnvValue {
    fn from(value: EnvValueSimple) -> Self {
        match value {
            EnvValueSimple::Secret(secret) => Self::Secret(secret),
            EnvValueSimple::Interpolated(parts) => Self::Interpolated(parts),
            EnvValueSimple::String(text) => Self::String(text),
            EnvValueSimple::Int(number) => Self::Int(number),
            EnvValueSimple::Bool(flag) => Self::Bool(flag),
        }
    }
}

impl EnvValue {
    /// The value for a selection. A scoped value becomes the one value its
    /// keys and `default` give for the selection, or `None` when it has none
    /// there (the variable is not delivered); any other value is itself.
    ///
    /// # Errors
    ///
    /// Returns [`ScopedConflict`] when two active contexts both have a key.
    pub fn flatten(&self, selection: EnvSelection<'_>) -> Result<Option<Self>, ScopedConflict> {
        match self {
            Self::Scoped(scoped) => Ok(scoped.select(selection)?.cloned().map(Self::from)),
            other => Ok(Some(other.clone())),
        }
    }

    /// Get the actual string value of the environment variable.
    /// Secrets are redacted as `*_*` placeholders.
    #[must_use]
    pub fn to_string_value(&self) -> String {
        match self {
            // A scoped value shows its default; select it first to show another.
            Self::Scoped(scoped) => scoped
                .default
                .as_ref()
                .map_or_default(EnvValueSimple::to_string_value),
            Self::String(s) => s.clone(),
            Self::Int(i) => i.to_string(),
            Self::Bool(b) => b.to_string(),
            Self::Secret(_) => REDACTED_PLACEHOLDER.to_string(),
            Self::Interpolated(parts) => Self::parts_to_string_value(parts),
        }
    }

    /// Convert interpolated parts to a string value with secrets redacted.
    fn parts_to_string_value(parts: &[EnvPart]) -> String {
        parts
            .iter()
            .map(|p| match p {
                EnvPart::Literal(s) => s.clone(),
                EnvPart::Secret(_) => REDACTED_PLACEHOLDER.to_string(),
            })
            .collect()
    }

    /// Check if this environment value contains any secrets (requires resolution)
    #[must_use]
    pub fn is_secret(&self) -> bool {
        match self {
            Self::Secret(_) => true,
            Self::Interpolated(parts) => parts.iter().any(EnvPart::is_secret),
            Self::Scoped(scoped) => scoped.values().any(EnvValueSimple::is_secret),
            _ => false,
        }
    }

    /// Collect all secrets from this value, returning them with their part index.
    ///
    /// The part index is used to match resolved values back to their position
    /// during reassembly. For non-interpolated secrets, index 0 is used.
    #[doc(hidden)]
    #[must_use]
    pub fn collect_secrets(&self) -> Vec<(usize, &crate::secrets::Secret)> {
        match self {
            Self::Secret(s) => vec![(0, s)],
            Self::Interpolated(parts) => Self::collect_secrets_from_parts(parts),
            // A scoped value has no secrets of its own: select it (`flatten`)
            // before resolving.
            _ => vec![],
        }
    }

    /// Collect secrets from interpolated parts with their indices.
    fn collect_secrets_from_parts(parts: &[EnvPart]) -> Vec<(usize, &crate::secrets::Secret)> {
        parts
            .iter()
            .enumerate()
            .filter_map(|(i, part)| match part {
                EnvPart::Secret(s) => Some((i, s)),
                EnvPart::Literal(_) => None,
            })
            .collect()
    }

    /// Reassemble the resolved string value given pre-resolved secret values.
    ///
    /// `resolved_secrets` maps part indices to their resolved string values.
    /// Returns the final concatenated string and the list of secret values for redaction.
    #[doc(hidden)]
    #[must_use]
    pub fn reassemble_with_resolved(
        &self,
        resolved_secrets: &HashMap<usize, String>,
    ) -> (String, Vec<String>) {
        match self {
            Self::String(s) => (s.clone(), vec![]),
            Self::Int(i) => (i.to_string(), vec![]),
            Self::Bool(b) => (b.to_string(), vec![]),
            Self::Secret(_) => {
                let val = resolved_secrets.get(&0).cloned().unwrap_or_default();
                (val.clone(), vec![val])
            }
            Self::Interpolated(parts) => Self::reassemble_parts(parts, resolved_secrets),
            // Select a scoped value (`flatten`) before resolving its secrets.
            Self::Scoped(_) => (String::new(), vec![]),
        }
    }

    /// Reassemble interpolated parts using pre-resolved secret values.
    fn reassemble_parts(
        parts: &[EnvPart],
        resolved_secrets: &HashMap<usize, String>,
    ) -> (String, Vec<String>) {
        let mut result = String::new();
        let mut secrets = Vec::new();
        for (i, part) in parts.iter().enumerate() {
            match part {
                EnvPart::Literal(s) => result.push_str(s),
                EnvPart::Secret(_) => {
                    if let Some(resolved) = resolved_secrets.get(&i) {
                        result.push_str(resolved);
                        secrets.push(resolved.clone());
                    }
                }
            }
        }
        (result, secrets)
    }
}

#[cfg(test)]
#[path = "environment_tests.rs"]
mod tests;
