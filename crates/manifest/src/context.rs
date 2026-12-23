//! Named context DTOs.
//!
//! A context is a filter over one invocation of cuenv (see
//! `schema/context.cue`). A filter is data: a field left out matches anything,
//! and a string is a regular expression that must match the whole value.
//! Matching lives in `cuenv-core` (`context`).

use serde::{Deserialize, Serialize};

/// A filter over the facts of an invocation (`#When`), by fact name. A value
/// is a string, `null`, or the fields of a fact that has some.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(transparent)]
pub struct When(pub serde_json::Map<String, serde_json::Value>);
