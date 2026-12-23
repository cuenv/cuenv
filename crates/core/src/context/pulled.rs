//! The variables a consumer pulls into its own `env`.
//!
//! `exec.<program>.env`, `shell.env` and `infrastructure.env` name the
//! variables of `vars` the consumer receives. A pulled value can be scoped
//! (`schema.#Scoped`): it is selected with the selected environment and the
//! contexts active for the consumer, and a value with nothing for that
//! selection is not delivered.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use cuenv_manifest::context::ContextDefinition;
use cuenv_manifest::environment::EnvValue;
use cuenv_manifest::scoped::ScopeSelection;

use super::{Consumer, Facts, active_contexts};
use crate::environment::Environment;
use crate::{Error, Result};

/// Select the value of each scoped entry of `env`.
///
/// # Errors
///
/// Returns an error when two active contexts both have a key for an entry.
pub fn select_scoped(
    env: &HashMap<String, EnvValue>,
    scope: &ScopeSelection,
) -> Result<HashMap<String, EnvValue>> {
    let mut selected = HashMap::with_capacity(env.len());
    for (name, value) in env {
        let chosen = value
            .flatten(scope.as_selection())
            .map_err(|conflict| Error::configuration(format!("variable '{name}': {conflict}")))?;
        if let Some(chosen) = chosen {
            selected.insert(name.clone(), chosen);
        }
    }
    Ok(selected)
}

/// The `env` of one consumer, and what it is selected with.
#[derive(Debug, Clone, Copy)]
pub struct Pulled<'a> {
    /// The consumer's `env`.
    pub env: &'a HashMap<String, EnvValue>,
    /// The project's `contexts`.
    pub definitions: &'a HashMap<String, ContextDefinition>,
    /// The selected environment (`-e`, `CUENV_ENVIRONMENT`).
    pub environment: Option<&'a str>,
    /// What receives the variables.
    pub consumer: Consumer<'a>,
    /// The project directory, for the git facts.
    pub directory: &'a Path,
}

/// What a pulled value is selected for: the project's context definitions,
/// the active environment, who is pulling, and where to detect git facts.
#[derive(Clone, Copy)]
pub struct ScopeRequest<'a> {
    /// The project's own context definitions.
    pub definitions: &'a HashMap<String, ContextDefinition>,
    /// The active environment, if any.
    pub environment: Option<&'a str>,
    /// Who the scope is selected for.
    pub consumer: Consumer<'a>,
    /// Where to detect git facts, when the project defines contexts.
    pub directory: &'a Path,
}

/// What a consumer's scoped values are selected with: the selected
/// environment and the contexts active for the consumer. The git facts are
/// detected only when the project defines contexts.
///
/// # Errors
///
/// Returns an error if a context filter cannot be read.
pub fn scope_for(request: ScopeRequest<'_>) -> Result<ScopeSelection> {
    let ScopeRequest {
        definitions,
        environment,
        consumer,
        directory,
    } = request;
    let contexts = if definitions.is_empty() {
        Vec::new()
    } else {
        active_contexts(definitions, &Facts::detect(directory), consumer)?
    };
    Ok(ScopeSelection {
        environment: environment.map(str::to_string),
        contexts,
    })
}

impl Pulled<'_> {
    /// What the pulled values are selected with. The git facts are detected
    /// only when a pulled value is scoped and the project defines contexts.
    ///
    /// # Errors
    ///
    /// Returns an error if a context filter cannot be read.
    pub fn scope(&self) -> Result<ScopeSelection> {
        let scoped = self
            .env
            .values()
            .any(|value| matches!(value, EnvValue::Scoped(_)));
        if !scoped {
            return Ok(ScopeSelection {
                environment: self.environment.map(str::to_string),
                contexts: Vec::new(),
            });
        }
        scope_for(ScopeRequest {
            definitions: self.definitions,
            environment: self.environment,
            consumer: self.consumer,
            directory: self.directory,
        })
    }

    /// Select, then resolve the pulled values, returning them with the
    /// secret values to redact and the names that hold a secret.
    ///
    /// # Errors
    ///
    /// Returns an error if a scoped value has a key for two active contexts
    /// or a secret cannot be resolved.
    pub async fn resolve(&self, withheld: &BTreeSet<String>) -> Result<ResolvedPulled> {
        let selected = select_scoped(self.env, &self.scope()?)?;
        let (vars, secrets) = Environment::resolve_all_withheld(&selected, withheld).await?;
        let secret_names = selected
            .iter()
            .filter(|(_, value)| value.is_secret())
            .map(|(name, _)| name.clone())
            .collect();
        Ok(ResolvedPulled {
            vars,
            secrets,
            secret_names,
        })
    }
}

/// Pulled variables, resolved.
#[derive(Debug, Clone, Default)]
pub struct ResolvedPulled {
    /// The variables and their values.
    pub vars: HashMap<String, String>,
    /// Secret values to redact from output.
    pub secrets: Vec<String>,
    /// The variables whose value is, or is built around, a secret.
    pub secret_names: BTreeSet<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn env(value: serde_json::Value) -> HashMap<String, EnvValue> {
        serde_json::from_value(value).unwrap()
    }

    fn pulled<'a>(
        env: &'a HashMap<String, EnvValue>,
        definitions: &'a HashMap<String, ContextDefinition>,
        environment: Option<&'a str>,
    ) -> Pulled<'a> {
        Pulled {
            env,
            definitions,
            environment,
            consumer: Consumer::Exec("bun"),
            directory: Path::new("."),
        }
    }

    #[tokio::test]
    async fn a_pulled_value_is_selected_by_environment() {
        let values = env(json!({
            "PLAIN": "p",
            "URL": {"cuenvScopedVar": true, "default": "local", "production": "prod"},
            "ONLY_PRODUCTION": {"cuenvScopedVar": true, "production": "x"},
        }));
        let definitions = HashMap::new();
        let local = pulled(&values, &definitions, None)
            .resolve(&BTreeSet::new())
            .await
            .unwrap();
        assert_eq!(local.vars.get("URL"), Some(&"local".to_string()));
        assert!(!local.vars.contains_key("ONLY_PRODUCTION"));

        let production = pulled(&values, &definitions, Some("production"))
            .resolve(&BTreeSet::new())
            .await
            .unwrap();
        assert_eq!(production.vars.get("URL"), Some(&"prod".to_string()));
        assert_eq!(
            production.vars.get("ONLY_PRODUCTION"),
            Some(&"x".to_string())
        );
        assert_eq!(production.vars.get("PLAIN"), Some(&"p".to_string()));
    }

    #[tokio::test]
    async fn a_pulled_secret_is_resolved_and_named() {
        let values = env(json!({
            "TOKEN": {"cuenvScopedVar": true, "production": {
                "resolver": "exec", "command": "echo", "args": ["s3cret"],
            }},
            "PLAIN": "p",
        }));
        let definitions = HashMap::new();
        let resolved = pulled(&values, &definitions, Some("production"))
            .resolve(&BTreeSet::new())
            .await
            .unwrap();
        assert_eq!(resolved.vars.get("TOKEN"), Some(&"s3cret".to_string()));
        assert_eq!(resolved.secrets, vec!["s3cret".to_string()]);
        assert_eq!(
            resolved.secret_names.iter().collect::<Vec<_>>(),
            [&"TOKEN".to_string()]
        );
    }

    #[test]
    fn no_facts_are_detected_without_a_scoped_value() {
        let values = env(json!({"PLAIN": "p"}));
        let definitions: HashMap<String, ContextDefinition> =
            serde_json::from_value(json!({"apply": {"consumer": "exec"}})).unwrap();
        let scope = pulled(&values, &definitions, Some("production"))
            .scope()
            .unwrap();
        assert_eq!(scope.environment.as_deref(), Some("production"));
        assert_eq!(scope.contexts, [] as [String; 0]);
    }

    #[test]
    fn an_active_context_is_part_of_the_scope() {
        let values = env(json!({
            "URL": {"cuenvScopedVar": true, "default": "d", "apply": "a"},
        }));
        let definitions: HashMap<String, ContextDefinition> =
            serde_json::from_value(json!({"apply": {"consumer": "exec"}})).unwrap();
        let pulled = pulled(&values, &definitions, None);
        let scope = pulled.scope().unwrap();
        assert_eq!(scope.contexts, ["apply"]);
        let selected = select_scoped(&values, &scope).unwrap();
        assert_eq!(selected["URL"].to_string_value(), "a");
    }

    #[test]
    fn two_active_contexts_with_a_key_each_conflict() {
        let values = env(json!({
            "URL": {"cuenvScopedVar": true, "apply": "a", "workload": "w"},
        }));
        let scope = ScopeSelection {
            environment: None,
            contexts: vec!["apply".to_string(), "workload".to_string()],
        };
        let error = select_scoped(&values, &scope).unwrap_err().to_string();
        assert!(
            error.contains("variable 'URL'") && error.contains("`apply`"),
            "{error}"
        );
    }
}
