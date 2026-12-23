//! Environment schema value DTOs.
//!
//! Async secret resolution for these values lives in `cuenv-core`
//! (`EnvValueExt`); this module holds only the serde types and pure helpers.

use crate::manifest::InfrastructurePolicyAction;
use crate::scoped::{SCOPED_MARKER, ScopedConflict, ScopedValue};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Placeholder for redacted secrets; mirrors `cuenv_events::REDACTED_PLACEHOLDER`.
const REDACTED_PLACEHOLDER: &str = "*_*";

/// Why a null environment variable value is rejected.
const NULL_VALUE: &str = "environment variable value is null; an incomplete CUE value (for example \
                          `string` with no value) is exported as null";

/// Why `#EnvPassthrough` is rejected in the project `env`.
const PASSTHROUGH_UNSUPPORTED: &str = "environment variable `#EnvPassthrough` is supported only in a task's `env`, \
     where it forwards a variable of the process running cuenv; the project `env` \
     takes a value, a secret, an interpolated array or `{ value, policies }`";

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

/// Policy for controlling environment variable access
///
/// Unknown fields are rejected so a misspelled allowlist (`allowInfrastucture`)
/// fails instead of silently granting nothing.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    /// Allowlist of task names that can access this variable
    #[serde(skip_serializing_if = "Option::is_none", rename = "allowTasks")]
    pub allow_tasks: Option<Vec<String>>,

    /// Allowlist of exec commands that can access this variable
    #[serde(skip_serializing_if = "Option::is_none", rename = "allowExec")]
    pub allow_exec: Option<Vec<String>>,

    /// Allowlist of infrastructure actions that can access this variable
    #[serde(
        skip_serializing_if = "Option::is_none",
        rename = "allowInfrastructure"
    )]
    pub allow_infrastructure: Option<Vec<InfrastructurePolicyAction>>,
}

/// Environment variable with optional access policies
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct EnvVarWithPolicies {
    /// The actual value
    pub value: EnvValueSimple,

    /// Optional access policies
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policies: Option<Vec<Policy>>,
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
/// interpolated arrays, or values with policies.
/// When exported to actual environment, these will always be strings.
///
/// Deserialization chooses the variant from the JSON shape and reports why a
/// value does not fit: a misspelled policy field, or an incomplete CUE value
/// (exported as `null`), is named instead of "did not match any variant".
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(untagged)]
pub enum EnvValue {
    /// Value with access policies: an object with a `value` field.
    WithPolicies(EnvVarWithPolicies),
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
                if fields.get("value").is_some_and(Value::is_null) {
                    return Err(NULL_VALUE.to_string());
                }
                let policies_form = fields.contains_key("value") || fields.contains_key("policies");
                let value = Value::Object(fields);
                if policies_form {
                    serde_json::from_value(value)
                        .map(Self::WithPolicies)
                        .map_err(|error| {
                            format!("invalid environment variable with policies: {error}")
                        })
                } else {
                    serde_json::from_value(value)
                        .map(Self::Secret)
                        .map_err(|error| format!("invalid environment variable secret: {error}"))
                }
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

/// Environment configuration with environment-specific overrides
/// Based on schema/env.cue
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Env {
    /// Environment-specific overrides
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<HashMap<String, HashMap<String, EnvValue>>>,

    /// Overrides applied while the named context is active
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<HashMap<String, ContextEnv>>,

    /// Base environment variables
    /// Keys must match pattern: ^[A-Z][A-Z0-9_]*$
    #[serde(flatten)]
    pub base: HashMap<String, EnvValue>,
}

/// The variables one named context sets (`env.context.<name>`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct ContextEnv {
    /// Environment-specific overrides within the context
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<HashMap<String, HashMap<String, EnvValue>>>,

    /// Variables set whenever the context is active
    #[serde(flatten)]
    pub base: HashMap<String, EnvValue>,
}

impl ContextEnv {
    /// Every variable name the context sets, in any environment.
    pub fn variable_names(&self) -> impl Iterator<Item = &String> {
        self.base.keys().chain(
            self.environment
                .iter()
                .flatten()
                .flat_map(|(_, v)| v.keys()),
        )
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

/// Which of an [`Env`]'s variables to select.
#[derive(Debug, Clone, Copy, Default)]
pub struct EnvSelection<'a> {
    /// The selected environment (`-e`, `CUENV_ENVIRONMENT`).
    pub environment: Option<&'a str>,
    /// The names of the active contexts.
    pub contexts: &'a [String],
}

impl Env {
    /// Get the variables for a selection. Later layers win: base, then the
    /// environment, then each active context, then that context's environment.
    #[must_use]
    pub fn select(&self, selection: EnvSelection<'_>) -> HashMap<String, EnvValue> {
        let mut result = match selection.environment {
            Some(name) => self.for_environment(name),
            None => self.base.clone(),
        };
        let Some(contexts) = &self.context else {
            return result;
        };
        for name in selection.contexts {
            let Some(context) = contexts.get(name) else {
                continue;
            };
            result.extend(context.base.clone());
            if let Some(environment) = selection.environment
                && let Some(overrides) = context
                    .environment
                    .as_ref()
                    .and_then(|environments| environments.get(environment))
            {
                result.extend(overrides.clone());
            }
        }
        result
    }

    /// Whether any context sets variables.
    #[must_use]
    pub fn has_context_variables(&self) -> bool {
        self.context
            .as_ref()
            .is_some_and(|contexts| !contexts.is_empty())
    }

    /// Get environment variables for a specific environment
    #[must_use]
    pub fn for_environment(&self, env_name: &str) -> HashMap<String, EnvValue> {
        let mut result = self.base.clone();

        if let Some(environments) = &self.environment
            && let Some(env_overrides) = environments.get(env_name)
        {
            result.extend(env_overrides.clone());
        }

        result
    }
}

/// Whether a name listed under `allowTasks` covers a task: it is the task,
/// or a group (`name.child`) or sequence (`name[0]`) the task is part of.
fn names_task(listed: &str, task: &str) -> bool {
    task.strip_prefix(listed)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['.', '[']))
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

    /// Check if a task has access to this environment variable. A policy
    /// that lists a group or sequence allows every task under it.
    #[must_use]
    pub fn is_accessible_by_task(&self, task_name: &str) -> bool {
        match self {
            // Simple values are always accessible
            Self::String(_)
            | Self::Int(_)
            | Self::Bool(_)
            | Self::Secret(_)
            | Self::Scoped(_)
            | Self::Interpolated(_) => true,

            // Check policies for restricted variables
            Self::WithPolicies(var) => match &var.policies {
                None => true,                                  // No policies means accessible
                Some(policies) if policies.is_empty() => true, // Empty policies means accessible
                Some(policies) => {
                    // Check if any policy allows this task
                    policies.iter().any(|policy| {
                        policy.allow_tasks.as_ref().is_some_and(|tasks| {
                            tasks.iter().any(|listed| names_task(listed, task_name))
                        })
                    })
                }
            },
        }
    }

    /// Check if an exec command has access to this environment variable
    #[must_use]
    pub fn is_accessible_by_exec(&self, command: &str) -> bool {
        match self {
            // Simple values are always accessible
            Self::String(_)
            | Self::Int(_)
            | Self::Bool(_)
            | Self::Secret(_)
            | Self::Scoped(_)
            | Self::Interpolated(_) => true,

            // Check policies for restricted variables
            Self::WithPolicies(var) => match &var.policies {
                None => true,                                  // No policies means accessible
                Some(policies) if policies.is_empty() => true, // Empty policies means accessible
                Some(policies) => {
                    // Check if any policy allows this exec command
                    policies.iter().any(|policy| {
                        policy
                            .allow_exec
                            .as_ref()
                            .is_some_and(|execs| execs.iter().any(|e| e == command))
                    })
                }
            },
        }
    }

    /// Check if an infrastructure action has access to this environment variable.
    #[must_use]
    pub fn is_accessible_by_infrastructure(&self, action: InfrastructurePolicyAction) -> bool {
        match self {
            Self::WithPolicies(var) => match &var.policies {
                None => true,
                Some(policies) if policies.is_empty() => true,
                Some(policies) => policies.iter().any(|policy| {
                    policy
                        .allow_infrastructure
                        .as_ref()
                        .is_some_and(|actions| actions.contains(&action))
                }),
            },
            _ => true,
        }
    }

    /// Check if the interactive shell integration (`cuenv export`) may receive
    /// this environment variable.
    ///
    /// Policies name tasks, exec commands and infrastructure actions; none of
    /// them names the shell. A value with a non-empty policy list is therefore
    /// restricted to its listed consumers and never exported to the shell.
    #[must_use]
    pub fn is_accessible_by_shell(&self) -> bool {
        match self {
            Self::WithPolicies(var) => var.policies.as_ref().is_none_or(Vec::is_empty),
            _ => true,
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
            Self::WithPolicies(var) => match &var.value {
                EnvValueSimple::String(s) => s.clone(),
                EnvValueSimple::Int(i) => i.to_string(),
                EnvValueSimple::Bool(b) => b.to_string(),
                EnvValueSimple::Secret(_) => REDACTED_PLACEHOLDER.to_string(),
                EnvValueSimple::Interpolated(parts) => Self::parts_to_string_value(parts),
            },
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
            Self::WithPolicies(var) => match &var.value {
                EnvValueSimple::Secret(_) => true,
                EnvValueSimple::Interpolated(parts) => parts.iter().any(EnvPart::is_secret),
                _ => false,
            },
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
            Self::WithPolicies(var) => match &var.value {
                EnvValueSimple::Secret(s) => vec![(0, s)],
                EnvValueSimple::Interpolated(parts) => Self::collect_secrets_from_parts(parts),
                _ => vec![],
            },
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
            Self::WithPolicies(var) => match &var.value {
                EnvValueSimple::String(s) => (s.clone(), vec![]),
                EnvValueSimple::Int(i) => (i.to_string(), vec![]),
                EnvValueSimple::Bool(b) => (b.to_string(), vec![]),
                EnvValueSimple::Secret(_) => {
                    let resolved = resolved_secrets.get(&0).cloned().unwrap_or_default();
                    (resolved.clone(), vec![resolved])
                }
                EnvValueSimple::Interpolated(parts) => {
                    Self::reassemble_parts(parts, resolved_secrets)
                }
            },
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
