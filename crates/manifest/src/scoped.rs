//! Scoped values: one variable, one value per environment or context.
//!
//! The CUE type is `schema.#Scoped` (`schema/scoped.cue`):
//!
//! ```cue
//! vars: API_URL: schema.#Scoped & {
//!     default:    "http://localhost:3000"
//!     production: "https://api.example.com"
//! }
//! ```

use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};
use std::collections::BTreeMap;

use crate::environment::{EnvSelection, EnvValueSimple};

/// The field that marks a scoped value in the exported data.
pub(crate) const SCOPED_MARKER: &str = "cuenvScopedVar";

/// The field holding the value used when no key matches.
const DEFAULT_KEY: &str = "default";

/// Two contexts that are active together both have a key.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "contexts {} are active together and a scoped value has a key for each; give the value a key \
     for only one of them",
    quoted(.contexts)
)]
pub struct ScopedConflict {
    /// The active contexts that have a key, sorted.
    pub contexts: Vec<String>,
}

fn quoted(names: &[String]) -> String {
    names
        .iter()
        .map(|name| format!("`{name}`"))
        .collect::<Vec<_>>()
        .join(" and ")
}

/// The environment and active contexts a consumer receives its variables
/// with: the owned form of [`EnvSelection`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScopeSelection {
    /// The selected environment (`-e`, `CUENV_ENVIRONMENT`).
    pub environment: Option<String>,
    /// The names of the active contexts.
    pub contexts: Vec<String>,
}

impl ScopeSelection {
    /// The selection as [`ScopedValue::select`] reads it.
    #[must_use]
    pub fn as_selection(&self) -> EnvSelection<'_> {
        EnvSelection {
            environment: self.environment.as_deref(),
            contexts: &self.contexts,
        }
    }
}

/// The key of a scoped value that a selection picks: the active context's,
/// else the selected environment's. `None` means `default` is the value.
fn chosen_key<'selection>(
    selection: EnvSelection<'selection>,
    has: impl Fn(&str) -> bool,
) -> Result<Option<&'selection str>, ScopedConflict> {
    let mut active: Vec<&'selection str> = selection
        .contexts
        .iter()
        .map(String::as_str)
        .filter(|name| has(name))
        .collect();
    active.sort_unstable();
    active.dedup();
    match active.as_slice() {
        [] => {}
        [only] => return Ok(Some(only)),
        several => {
            return Err(ScopedConflict {
                contexts: several.iter().map(ToString::to_string).collect(),
            });
        }
    }
    Ok(selection.environment.filter(|name| has(name)))
}

/// Replace every scoped value in `value`, at any depth, with the one the
/// selection picks, or remove the field when it has none.
///
/// The value is read as exported, before it is decoded: a state backend's
/// fields can hold kinds of value that are not environment values (a host
/// passthrough).
///
/// # Errors
///
/// Returns [`ScopedConflict`] when two active contexts both have a key.
pub fn select_in_json(
    value: &mut serde_json::Value,
    selection: EnvSelection<'_>,
) -> Result<(), ScopedConflict> {
    match value {
        serde_json::Value::Object(fields) => {
            let names: Vec<String> = fields.keys().cloned().collect();
            for name in names {
                let Some(field) = fields.get_mut(&name) else {
                    continue;
                };
                let is_scoped = field
                    .as_object()
                    .is_some_and(|object| object.contains_key(SCOPED_MARKER));
                if !is_scoped {
                    select_in_json(field, selection)?;
                    continue;
                }
                let picked = match field.as_object_mut() {
                    Some(object) => {
                        let key = chosen_key(selection, |key| {
                            key != SCOPED_MARKER && key != DEFAULT_KEY && object.contains_key(key)
                        })?
                        .unwrap_or(DEFAULT_KEY)
                        .to_string();
                        object.remove(&key)
                    }
                    None => None,
                };
                match picked {
                    Some(mut picked) => {
                        select_in_json(&mut picked, selection)?;
                        fields.insert(name, picked);
                    }
                    None => {
                        fields.remove(&name);
                    }
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                select_in_json(item, selection)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Whether `value` holds a scoped value at any depth.
#[must_use]
pub fn contains_scoped(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(fields) => {
            fields.contains_key(SCOPED_MARKER) || fields.values().any(contains_scoped)
        }
        serde_json::Value::Array(items) => items.iter().any(contains_scoped),
        _ => false,
    }
}

/// The names of the host variables that `value` reads with a passthrough, in
/// every arm of every scoped value.
pub fn passthrough_names(value: &serde_json::Value, into: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(fields) => {
            if fields.get("cuenvPassthrough") == Some(&serde_json::Value::Bool(true))
                && let Some(name) = fields.get("name").and_then(serde_json::Value::as_str)
            {
                into.push(name.to_string());
            }
            for field in fields.values() {
                passthrough_names(field, into);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                passthrough_names(item, into);
            }
        }
        _ => {}
    }
}

/// A value with a `default` and a specific value per environment or context.
#[derive(Debug, Clone, PartialEq)]
pub struct ScopedValue {
    /// The value when no key matches, if there is one.
    pub default: Option<EnvValueSimple>,
    /// The value per key: a declared environment or a context.
    pub keys: BTreeMap<String, EnvValueSimple>,
}

impl ScopedValue {
    /// Read the exported form of a `#Scoped`.
    ///
    /// # Errors
    ///
    /// Returns why a key does not hold a value: an incomplete CUE value is
    /// exported as `null`.
    pub fn from_fields(fields: serde_json::Map<String, serde_json::Value>) -> Result<Self, String> {
        let mut default = None;
        let mut keys = BTreeMap::new();
        for (key, value) in fields {
            if key == SCOPED_MARKER {
                continue;
            }
            if value.is_null() {
                return Err(format!(
                    "scoped value `{key}` is null; an incomplete CUE value (for example `string` \
                     with no value) is exported as null"
                ));
            }
            if value.get("cuenvPassthrough").is_some() {
                return Err(format!(
                    "scoped value `{key}` is an `#EnvPassthrough`, which a variable cannot have as \
                     a scoped value; only state credentials read the host environment this way"
                ));
            }
            let arm: EnvValueSimple = serde_json::from_value(value)
                .map_err(|error| format!("invalid scoped value `{key}`: {error}"))?;
            if key == DEFAULT_KEY {
                default = Some(arm);
            } else {
                keys.insert(key, arm);
            }
        }
        Ok(Self { default, keys })
    }

    /// The value for a selection: the key of the active context, else the key
    /// of the selected environment, else `default`. `None` means the variable
    /// has no value there and is not delivered.
    ///
    /// # Errors
    ///
    /// Returns [`ScopedConflict`] when two active contexts both have a key.
    pub fn select(
        &self,
        selection: EnvSelection<'_>,
    ) -> Result<Option<&EnvValueSimple>, ScopedConflict> {
        Ok(
            match chosen_key(selection, |key| self.keys.contains_key(key))? {
                Some(key) => self.keys.get(key),
                None => self.default.as_ref(),
            },
        )
    }

    /// Every value the variable can take, in key order after the default.
    pub fn values(&self) -> impl Iterator<Item = &EnvValueSimple> {
        self.default.iter().chain(self.keys.values())
    }
}

impl Serialize for ScopedValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(1 + self.keys.len() + 1))?;
        map.serialize_entry(SCOPED_MARKER, &true)?;
        if let Some(default) = &self.default {
            map.serialize_entry(DEFAULT_KEY, default)?;
        }
        for (key, value) in &self.keys {
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}

#[cfg(test)]
#[path = "scoped_tests.rs"]
mod tests;
