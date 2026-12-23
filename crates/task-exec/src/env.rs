//! Task-level environment variable handling.

use cuenv_core::environment::{EnvValue, Environment, ScopeSelection, is_withheld};
use cuenv_core::{Error, Result};
use serde_json::Value;
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};

/// The field that marks a scoped value in a task's exported `env`.
const SCOPED_MARKER: &str = "cuenvScopedVar";

/// Select the value of each scoped entry of a task's `env`: the key of an
/// active context, else of the selected environment, else its `default`. An
/// entry with no value for the selection is not delivered.
///
/// A task's `env` is borrowed unchanged when it holds no scoped entry.
///
/// # Errors
///
/// Returns an error when an entry is not a valid scoped value, or when two
/// active contexts both have a key for it.
pub fn select_scoped<'env>(
    task_name: &str,
    task_env: &'env HashMap<String, Value>,
    scope: &ScopeSelection,
) -> Result<Cow<'env, HashMap<String, Value>>> {
    let is_scoped = |value: &Value| {
        value
            .as_object()
            .is_some_and(|fields| fields.contains_key(SCOPED_MARKER))
    };
    if !task_env.values().any(is_scoped) {
        return Ok(Cow::Borrowed(task_env));
    }
    let mut selected = HashMap::with_capacity(task_env.len());
    for (key, value) in task_env {
        if !is_scoped(value) {
            selected.insert(key.clone(), value.clone());
            continue;
        }
        let scoped: EnvValue = serde_json::from_value(value.clone()).map_err(|e| {
            Error::configuration(format!(
                "Invalid scoped value for task '{task_name}' variable '{key}': {e}"
            ))
        })?;
        let chosen = scoped.flatten(scope.as_selection()).map_err(|e| {
            Error::configuration(format!("Task '{task_name}' variable '{key}': {e}"))
        })?;
        if let Some(chosen) = chosen {
            let json = serde_json::to_value(chosen).map_err(|e| {
                Error::configuration(format!(
                    "Task '{task_name}' variable '{key}' cannot be delivered: {e}"
                ))
            })?;
            selected.insert(key.clone(), json);
        }
    }
    Ok(Cow::Owned(selected))
}

/// Resolve task-level environment values into process environment variables.
///
/// Task env values arrive as JSON because they may include runtime-only objects
/// such as output references, host passthrough markers, or secret refs.
///
/// # Errors
///
/// Returns an error when a value that is not a string, number, boolean, or
/// host passthrough is not a valid environment value, or when a secret it
/// references cannot be resolved by its provider.
pub async fn resolve_task_env(
    task_name: &str,
    task_env: &HashMap<String, Value>,
) -> Result<(HashMap<String, String>, Vec<String>)> {
    resolve_task_env_withheld(task_name, task_env, &BTreeSet::new()).await
}

/// Resolve task environment values while excluding reserved host variables
/// from passthrough and secret resolution.
///
/// # Errors
/// Returns an error if a task variable is invalid or a secret cannot resolve.
pub async fn resolve_task_env_withheld(
    task_name: &str,
    task_env: &HashMap<String, Value>,
    withheld_env: &BTreeSet<String>,
) -> Result<(HashMap<String, String>, Vec<String>)> {
    let mut resolved = HashMap::new();
    let mut deferred = HashMap::new();

    for (key, value) in task_env {
        if is_withheld(withheld_env, key) {
            continue;
        }
        if let Some(string_value) = value.as_str() {
            if let Some(host_var) = super::output_refs::parse_passthrough(string_value) {
                if let Some(host_value) = read_passthrough(host_var, withheld_env) {
                    resolved.insert(key.clone(), host_value);
                }
            } else if !string_value.starts_with("cuenv:ref:") {
                resolved.insert(key.clone(), string_value.to_string());
            }
        } else if let Some(number) = value.as_i64() {
            resolved.insert(key.clone(), number.to_string());
        } else if let Some(boolean) = value.as_bool() {
            resolved.insert(key.clone(), boolean.to_string());
        } else if let Some(placeholder) = super::output_refs::try_extract_passthrough(value, key) {
            if let Some(host_var) = super::output_refs::parse_passthrough(&placeholder)
                && let Some(host_value) = read_passthrough(host_var, withheld_env)
            {
                resolved.insert(key.clone(), host_value);
            }
        } else {
            let env_value: EnvValue = serde_json::from_value(value.clone()).map_err(|e| {
                Error::configuration(format!(
                    "Invalid environment value for task '{task_name}' variable '{key}': {e}"
                ))
            })?;
            deferred.insert(key.clone(), env_value);
        }
    }

    if deferred.is_empty() {
        return Ok((resolved, Vec::new()));
    }

    let (deferred_resolved, secrets) =
        Environment::resolve_for_task_withheld(task_name, &deferred, withheld_env).await?;
    resolved.extend(deferred_resolved);

    Ok((resolved, secrets))
}

fn read_passthrough(host_var: &str, withheld_env: &BTreeSet<String>) -> Option<String> {
    if is_withheld(withheld_env, host_var) {
        return None;
    }
    std::env::var(host_var).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn scoped_env() -> HashMap<String, Value> {
        HashMap::from([
            ("PLAIN".to_string(), json!("literal")),
            (
                "API_URL".to_string(),
                json!({
                    "cuenvScopedVar": true,
                    "default": "http://localhost",
                    "production": "https://api.example.com",
                    "plan": "https://plan.example.com",
                }),
            ),
            (
                "ONLY_PRODUCTION".to_string(),
                json!({"cuenvScopedVar": true, "production": "p"}),
            ),
        ])
    }

    fn scope(environment: Option<&str>, contexts: &[&str]) -> ScopeSelection {
        ScopeSelection {
            environment: environment.map(str::to_string),
            contexts: contexts.iter().map(ToString::to_string).collect(),
        }
    }

    #[test]
    fn env_without_a_scoped_value_is_borrowed() {
        let env = HashMap::from([("PLAIN".to_string(), json!("literal"))]);
        let selected = select_scoped("build", &env, &ScopeSelection::default()).unwrap();
        assert!(matches!(selected, Cow::Borrowed(_)));
    }

    #[test]
    fn a_scoped_value_uses_default_without_an_environment() {
        let env = scoped_env();
        let selected = select_scoped("build", &env, &ScopeSelection::default()).unwrap();
        assert_eq!(selected.get("API_URL"), Some(&json!("http://localhost")));
        assert_eq!(selected.get("PLAIN"), Some(&json!("literal")));
        assert!(!selected.contains_key("ONLY_PRODUCTION"));
    }

    #[test]
    fn a_scoped_value_uses_the_selected_environment() {
        let env = scoped_env();
        let selected = select_scoped("build", &env, &scope(Some("production"), &[])).unwrap();
        assert_eq!(
            selected.get("API_URL"),
            Some(&json!("https://api.example.com"))
        );
        assert_eq!(selected.get("ONLY_PRODUCTION"), Some(&json!("p")));
    }

    #[test]
    fn an_active_context_wins_over_the_environment() {
        let env = scoped_env();
        let selected = select_scoped("build", &env, &scope(Some("production"), &["plan"])).unwrap();
        assert_eq!(
            selected.get("API_URL"),
            Some(&json!("https://plan.example.com"))
        );
    }

    #[test]
    fn a_scoped_value_that_is_not_valid_names_the_task_and_variable() {
        let env = HashMap::from([(
            "BROKEN".to_string(),
            json!({"cuenvScopedVar": true, "default": null}),
        )]);
        let error = select_scoped("build", &env, &ScopeSelection::default())
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("'build'") && error.contains("'BROKEN'"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn a_selected_scoped_secret_resolves() {
        let env = HashMap::from([(
            "TOKEN".to_string(),
            json!({
                "cuenvScopedVar": true,
                "production": {
                    "resolver": "exec",
                    "command": "echo",
                    "args": ["prod-secret"],
                },
            }),
        )]);
        let selected = select_scoped("publish", &env, &scope(Some("production"), &[])).unwrap();
        let (resolved, secrets) = resolve_task_env("publish", &selected).await.unwrap();
        assert_eq!(resolved.get("TOKEN"), Some(&"prod-secret".to_string()));
        assert_eq!(secrets, vec!["prod-secret".to_string()]);

        let selected = select_scoped("publish", &env, &ScopeSelection::default()).unwrap();
        let (resolved, secrets) = resolve_task_env("publish", &selected).await.unwrap();
        assert!(resolved.is_empty() && secrets.is_empty());
    }

    #[tokio::test]
    async fn resolve_task_env_supports_passthrough_and_secret_values() {
        let home = std::env::var("HOME").unwrap();

        let task_env = HashMap::from([
            ("PLAIN".to_string(), json!("literal")),
            (
                "FROM_HOST".to_string(),
                json!({
                    "cuenvPassthrough": true,
                    "name": "HOME"
                }),
            ),
            (
                "SECRET".to_string(),
                json!({
                    "resolver": "exec",
                    "command": "echo",
                    "args": ["resolved-secret"]
                }),
            ),
        ]);

        let (resolved, secrets) = resolve_task_env("publish", &task_env).await.unwrap();
        assert_eq!(resolved.get("PLAIN"), Some(&"literal".to_string()));
        assert_eq!(resolved.get("FROM_HOST"), Some(&home));
        assert_eq!(resolved.get("SECRET"), Some(&"resolved-secret".to_string()));
        assert_eq!(secrets, vec!["resolved-secret".to_string()]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn task_env_withholds_cache_credentials()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        const CREDENTIAL: &str = "CUENV_TASK_TEST_CACHE_CREDENTIAL";
        const SENTINEL: &str = "private-cache-credential-sentinel";
        if std::env::var(CREDENTIAL).as_deref() != Ok(SENTINEL) {
            let child = std::process::Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "env::tests::task_env_withholds_cache_credentials",
                ])
                .env(CREDENTIAL, SENTINEL)
                .output()?;
            let output = String::from_utf8_lossy(&child.stdout);
            assert!(
                child.status.success() && output.contains("1 passed"),
                "{output}"
            );
            return Ok(());
        }

        let withheld_env = BTreeSet::from([CREDENTIAL.to_owned()]);
        let exec_value = json!({
            "resolver": "exec",
            "command": "sh",
            "args": ["-c", r#"test -z "${CUENV_TASK_TEST_CACHE_CREDENTIAL+x}" && printf resolver-value"#],
        });
        let blocked_value = json!({
            "resolver": "exec",
            "command": "sh",
            "args": ["-c", "exit 17"],
        });
        let task_env = HashMap::from([
            (
                "OBJECT_ALIAS".to_owned(),
                json!({"cuenvPassthrough": true, "name": CREDENTIAL}),
            ),
            (
                "STRING_ALIAS".to_owned(),
                json!(format!("cuenv:passthrough:{CREDENTIAL}")),
            ),
            ("SECRET".to_owned(), exec_value.clone()),
            (CREDENTIAL.to_owned(), blocked_value.clone()),
        ]);
        let (resolved, secrets) =
            resolve_task_env_withheld("test", &task_env, &withheld_env).await?;
        let expected = HashMap::from([("SECRET".to_owned(), "resolver-value".to_owned())]);
        assert_eq!(resolved, expected);
        assert_eq!(secrets, ["resolver-value"]);

        let project_env = HashMap::from([
            ("SECRET".to_owned(), serde_json::from_value(exec_value)?),
            (
                CREDENTIAL.to_owned(),
                serde_json::from_value(blocked_value)?,
            ),
        ]);
        let (resolved, secrets) =
            Environment::resolve_all_withheld(&project_env, &withheld_env).await?;
        assert_eq!(resolved, expected);
        assert_eq!(secrets, ["resolver-value"]);
        assert_eq!(std::env::var(CREDENTIAL)?, SENTINEL);
        Ok(())
    }
}
