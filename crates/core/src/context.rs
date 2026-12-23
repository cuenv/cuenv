//! Named contexts: select environment variables for each invocation.
//!
//! `contexts.<name>` is a filter (see `schema/context.cue`): a [`When`] over
//! the facts of an invocation. This module builds the facts and decides which
//! contexts are active; a scoped value then picks the key of an active context.
//!
//! A filter is data. A field left out matches anything, and a string is a
//! regular expression that must match the whole value, so a string without
//! regular expression characters matches exactly itself.
//!
//! Everything a filter reads is reported by the machine running cuenv, so a
//! context chooses what an invocation asks for. It never establishes that the
//! invocation is entitled to it: the secrets backend has to enforce that.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

pub use cuenv_manifest::context::When;
use cuenv_manifest::manifest::InfrastructurePolicyAction;
use serde_json::{Map, Value, json};

use crate::{Error, Result};

mod pulled;

pub use pulled::{Pulled, ResolvedPulled, ScopeRequest, scope_for, select_scoped};

/// The outcome of reading a filter, with the problem in words. [`validate`]
/// names the context when it reports one.
type Checked<T> = std::result::Result<T, String>;

/// The values of the `consumer` fact.
const CONSUMERS: [&str; 4] = ["task", "exec", "infrastructure", "shell"];

/// What is about to receive the environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Consumer<'a> {
    /// A task.
    Task,
    /// A command run by `cuenv exec`: the program as it was written on the
    /// command line, which is also what `exec.<program>` is keyed by.
    Exec(&'a str),
    /// An infrastructure action.
    Infrastructure(InfrastructurePolicyAction),
    /// The shell, or a command that prints the environment.
    Shell,
}

impl Consumer<'_> {
    /// The value of the `consumer` fact.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Exec(_) => "exec",
            Self::Infrastructure(_) => "infrastructure",
            Self::Shell => "shell",
        }
    }
}

/// The CI run cuenv is part of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiFacts {
    /// `github`, `gitlab`, `buildkite` or `unknown`.
    pub provider: String,
    /// The triggering event, as the provider names it.
    pub event: Option<String>,
    /// The ref the run is for, as the provider names it.
    pub reference: Option<String>,
    /// Who triggered the run.
    pub actor: Option<String>,
}

impl CiFacts {
    /// Read the CI run from environment variables; `None` outside CI.
    pub fn from_variables(variable: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let set = |name: &str| variable(name).filter(|value| !value.is_empty());
        let enabled = |name: &str| set(name).is_some_and(|value| value != "false" && value != "0");
        let (provider, names) = if enabled("GITHUB_ACTIONS") {
            (
                "github",
                ["GITHUB_EVENT_NAME", "GITHUB_REF", "GITHUB_ACTOR"],
            )
        } else if enabled("GITLAB_CI") {
            (
                "gitlab",
                [
                    "CI_PIPELINE_SOURCE",
                    "CI_COMMIT_REF_NAME",
                    "GITLAB_USER_LOGIN",
                ],
            )
        } else if enabled("BUILDKITE") {
            (
                "buildkite",
                [
                    "BUILDKITE_SOURCE",
                    "BUILDKITE_BRANCH",
                    "BUILDKITE_BUILD_CREATOR",
                ],
            )
        } else if enabled("CI") {
            return Some(Self {
                provider: "unknown".to_string(),
                event: None,
                reference: None,
                actor: None,
            });
        } else {
            return None;
        };
        let [event, reference, actor] = names;
        Some(Self {
            provider: provider.to_string(),
            event: set(event),
            reference: set(reference),
            actor: set(actor),
        })
    }
}

/// The facts of an invocation that do not depend on the consumer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    /// The CI run, or `None` outside CI.
    pub ci: Option<CiFacts>,
    /// `git config user.name`.
    pub user_name: Option<String>,
    /// `git config user.email`.
    pub user_email: Option<String>,
    /// The operating system (`std::env::consts::OS`).
    pub host_os: String,
    /// The architecture (`std::env::consts::ARCH`).
    pub host_arch: String,
    /// The host's name.
    pub host_name: Option<String>,
    /// The checked-out branch.
    pub branch: Option<String>,
}

impl Facts {
    /// Detect the facts for a project directory. Detection opens the git
    /// repository, so the result is kept for the life of the process.
    #[must_use]
    pub fn detect(directory: &Path) -> Arc<Self> {
        static DETECTED: OnceLock<Mutex<HashMap<PathBuf, Arc<Facts>>>> = OnceLock::new();
        let detected = DETECTED.get_or_init(Mutex::default);
        if let Ok(known) = detected.lock()
            && let Some(facts) = known.get(directory)
        {
            return Arc::clone(facts);
        }
        let repository = gix::discover(directory).ok();
        let setting = |key: &str| {
            let value = repository.as_ref()?.config_snapshot().string(key)?;
            non_empty(&value.to_string())
        };
        let facts = Arc::new(Self {
            ci: CiFacts::from_variables(|name| std::env::var(name).ok()),
            user_name: setting("user.name"),
            user_email: setting("user.email"),
            host_os: std::env::consts::OS.to_string(),
            host_arch: std::env::consts::ARCH.to_string(),
            host_name: host_name(),
            branch: repository.as_ref().and_then(branch),
        });
        if let Ok(mut known) = detected.lock() {
            known.insert(directory.to_path_buf(), Arc::clone(&facts));
        }
        facts
    }

    /// The facts a [`When`] filters, for one consumer. Every fact is present;
    /// one that does not apply is `null`.
    #[must_use]
    pub fn document(&self, consumer: Consumer<'_>) -> Value {
        let (exec, infrastructure) = match consumer {
            Consumer::Exec(program) => (json!(program), Value::Null),
            Consumer::Infrastructure(action) => (Value::Null, json!(action)),
            Consumer::Task | Consumer::Shell => (Value::Null, Value::Null),
        };
        json!({
            "consumer": consumer.name(),
            "exec": exec,
            "infrastructure": infrastructure,
            "ci": self.ci.as_ref().map(|ci| json!({
                "provider": ci.provider,
                "event": ci.event,
                "ref": ci.reference,
                "actor": ci.actor,
            })),
            "user": {"name": self.user_name, "email": self.user_email},
            "host": {"os": self.host_os, "arch": self.host_arch, "name": self.host_name},
            "vcs": {"branch": self.branch},
        })
    }
}

/// The trimmed text, unless nothing is left of it.
fn non_empty(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// The branch `HEAD` names; `None` when it is detached.
fn branch(repository: &gix::Repository) -> Option<String> {
    let name = repository.head_name().ok()??;
    non_empty(&name.shorten().to_string())
}

/// The name the operating system has for this host.
#[cfg(unix)]
fn host_name() -> Option<String> {
    non_empty(&rustix::system::uname().nodename().to_string_lossy())
}

/// The name the operating system has for this host.
#[cfg(not(unix))]
fn host_name() -> Option<String> {
    std::env::var("COMPUTERNAME")
        .ok()
        .as_deref()
        .and_then(non_empty)
}

/// Compile a filter string: a regular expression that must match the whole
/// value. An expression is compiled once for the life of the process: the
/// contexts are decided again for every task of a graph.
fn pattern(text: &str) -> Checked<regex::Regex> {
    static COMPILED: OnceLock<Mutex<HashMap<String, regex::Regex>>> = OnceLock::new();
    let compiled = COMPILED.get_or_init(Mutex::default);
    if let Ok(known) = compiled.lock()
        && let Some(expression) = known.get(text)
    {
        return Ok(expression.clone());
    }
    let invalid = |error| format!("`{text}` is not a valid regular expression: {error}");
    // The string must be an expression on its own. Otherwise `a)|(b` would
    // close the group below and stop being held to the whole value.
    regex::Regex::new(text).map_err(invalid)?;
    let expression = regex::Regex::new(&whole_value(text)).map_err(invalid)?;
    if let Ok(mut known) = compiled.lock() {
        known.insert(text.to_string(), expression.clone());
    }
    Ok(expression)
}

/// The expression that holds a filter string to the whole value.
fn whole_value(text: &str) -> String {
    format!("^(?:{text})$")
}

/// Whether a fact satisfies its filter.
fn fact_matches(filter: &Value, fact: &Value) -> Checked<bool> {
    match (filter, fact) {
        (Value::Null, fact) => Ok(fact.is_null()),
        (Value::String(text), Value::String(fact)) => Ok(pattern(text)?.is_match(fact)),
        (Value::Object(filters), Value::Object(facts)) => facts_match(filters, facts),
        _ => Ok(false),
    }
}

/// Whether every filtered fact is present and satisfies its filter.
fn facts_match(filters: &Map<String, Value>, facts: &Map<String, Value>) -> Checked<bool> {
    for (name, filter) in filters {
        let Some(fact) = facts.get(name) else {
            return Ok(false);
        };
        if !fact_matches(filter, fact)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether a context is active for a consumer whose facts are `document`.
fn is_active(definition: &When, document: &Value) -> Checked<bool> {
    Ok(document
        .as_object()
        .map(|facts| facts_match(&definition.0, facts))
        .transpose()?
        .unwrap_or(false))
}

/// The names of the contexts active for a consumer, sorted.
///
/// # Errors
///
/// Returns an error if a filter holds an invalid regular expression.
pub fn active_contexts(
    definitions: &HashMap<String, When>,
    facts: &Facts,
    consumer: Consumer<'_>,
) -> Result<Vec<String>> {
    let document = facts.document(consumer);
    let mut active = Vec::new();
    for (name, definition) in definitions {
        if is_active(definition, &document).map_err(|problem| problem_in(name, &problem))? {
            active.push(name.clone());
        }
    }
    active.sort();
    Ok(active)
}

fn problem_in(name: &str, problem: &str) -> Error {
    Error::configuration(format!("contexts.{name}: {problem}"))
}

/// The fields of the facts at a path, or `None` for a fact that has no fields.
fn document_fields(path: &[&str]) -> Option<&'static [&'static str]> {
    match path {
        [] => Some(&[
            "consumer",
            "exec",
            "infrastructure",
            "ci",
            "user",
            "host",
            "vcs",
        ]),
        ["ci"] => Some(&["provider", "event", "ref", "actor"]),
        ["user"] => Some(&["name", "email"]),
        ["host"] => Some(&["os", "arch", "name"]),
        ["vcs"] => Some(&["branch"]),
        _ => None,
    }
}

/// Every value of a fact that has a fixed set of them.
fn known_values(path: &[&str]) -> Option<Vec<&'static str>> {
    match path {
        ["consumer"] => Some(CONSUMERS.to_vec()),
        ["infrastructure"] => Some(
            InfrastructurePolicyAction::ALL
                .iter()
                .map(|action| action.as_str())
                .collect(),
        ),
        _ => None,
    }
}

/// Reject a filter over a fact an invocation does not have: it would be a
/// context that never matches.
fn check_facts<'filter>(
    filters: &'filter Map<String, Value>,
    path: &mut Vec<&'filter str>,
) -> Checked<()> {
    let known = document_fields(path).unwrap_or_default();
    for (name, filter) in filters {
        path.push(name);
        if !known.contains(&name.as_str()) {
            return Err(format!(
                "`{}` is not a fact of an invocation",
                path.join(".")
            ));
        }
        check_fact(filter, path)?;
        path.pop();
    }
    Ok(())
}

/// Reject a filter that is not a string, `null` or fields, a string that is
/// not a regular expression, and one that matches none of a fact's values.
fn check_fact<'filter>(filter: &'filter Value, path: &mut Vec<&'filter str>) -> Checked<()> {
    match filter {
        Value::Null => Ok(()),
        Value::String(text) => {
            let expression = pattern(text)?;
            match known_values(path) {
                Some(values) if !values.iter().any(|value| expression.is_match(value)) => {
                    Err(format!(
                        "`{text}` matches no value of `{}` ({})",
                        path.join("."),
                        values.join(", ")
                    ))
                }
                _ => Ok(()),
            }
        }
        Value::Object(filters) => check_facts(filters, path),
        _ => Err(format!(
            "`{}` must be a string, null or the fields of a fact",
            path.join(".")
        )),
    }
}

fn check_definition(definition: &When) -> Checked<()> {
    if definition.0.is_empty() {
        return Err("the filter is empty: name a fact (`schema.#When`)".to_string());
    }
    check_facts(&definition.0, &mut Vec::new())
}

/// Whether a context can be active for `consumer` ("task", "exec",
/// "infrastructure" or "shell"). A definition cuenv can't read might be.
#[must_use]
pub fn can_be_active_for(definition: &When, consumer: &str) -> bool {
    consumers(definition).map_or(true, |possible| possible.contains(&consumer))
}

/// The consumers a context can be active for.
fn consumers(definition: &When) -> Checked<Vec<&'static str>> {
    let when = &definition.0;
    let mut possible = CONSUMERS.to_vec();
    if let Some(Value::String(text)) = when.get("consumer") {
        let expression = pattern(text)?;
        possible.retain(|consumer| expression.is_match(consumer));
    }
    // `exec` and `infrastructure` are null for every other consumer.
    for fact in ["exec", "infrastructure"] {
        match when.get(fact) {
            Some(Value::String(_)) => possible.retain(|consumer| *consumer == fact),
            Some(Value::Null) => possible.retain(|consumer| *consumer != fact),
            _ => {}
        }
    }
    Ok(possible)
}

/// Check that every context is a valid filter: it names facts an invocation
/// has, and its strings are regular expressions.
///
/// Two contexts that are both active for one invocation and both have a key
/// in the same scoped value are an error when that value is selected.
///
/// # Errors
///
/// Returns a configuration error naming the first invalid context.
pub fn validate(definitions: &HashMap<String, When>) -> Result<()> {
    let sorted_definitions: BTreeMap<_, _> = definitions.iter().collect();
    for (name, definition) in sorted_definitions {
        check_definition(definition).map_err(|problem| problem_in(name, &problem))?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "context_tests.rs"]
mod tests;
