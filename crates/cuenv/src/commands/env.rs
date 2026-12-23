//! Environment variable management commands.
//!
//! Provides commands for listing and printing environment variables
//! from CUE configurations.

use crate::commands::CommandExecutor;
use cuenv_core::Result;
use cuenv_core::context::{Consumer, Pulled};
use cuenv_core::environment::EnvValue;
use cuenv_core::manifest::{Base, Project};
use cuenv_core::pulls::{ConsumerName, find_task, pulls};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use tracing::instrument;

/// Load the module and get the Base configuration at the specified path.
///
/// Uses the executor's cached module evaluation (single CUE eval per process).
fn load_base_config(path: &str, executor: &CommandExecutor) -> Result<Base> {
    let target_path = Path::new(path).canonicalize().map_err(|e| {
        cuenv_core::Error::io_with_path("canonicalize path", Path::new(path).to_path_buf(), e)
    })?;

    tracing::debug!("Using cached module evaluation from executor");
    let module = executor.module(&target_path)?;
    let relative_path = crate::commands::relative_path_from_root(&module.root, &target_path);

    let instance = module.get(&relative_path).ok_or_else(|| {
        cuenv_core::Error::configuration(format!(
            "No CUE instance found at path: {} (relative: {})",
            target_path.display(),
            relative_path.display()
        ))
    })?;

    instance.deserialize()
}

/// List available environments in the CUE configuration.
///
/// # Errors
///
/// Returns an error if CUE evaluation fails or the format is unsupported.
#[instrument(name = "env_list", skip(executor))]
pub async fn execute_env_list(
    path: &str,
    format: &str,
    executor: &CommandExecutor,
) -> Result<String> {
    tracing::info!("Starting env list command");

    // Load Base configuration using module-wide evaluation
    tracing::debug!("Loading CUE config at path '{}'", path);
    let manifest: Base = load_base_config(path, executor)?;

    let environments: Vec<String> = manifest.environments.keys().cloned().collect();

    // Format and return the output
    let output = match format {
        "json" => serde_json::to_string_pretty(&environments)
            .map_err(|e| cuenv_core::Error::configuration(format!("Failed to format JSON: {e}")))?,
        "text" | "env" | "simple" => environments.join("\n"),
        other => {
            return Err(cuenv_core::Error::configuration(format!(
                "Unsupported format: '{other}'. Supported formats are 'text', 'env', and 'json'."
            )));
        }
    };

    tracing::info!("Env list command completed successfully");
    Ok(output)
}

/// Output and environment selection for `env print`.
#[derive(Debug, Clone, Copy)]
pub struct EnvPrintOptions<'options> {
    /// Output format.
    pub format: &'options str,
    /// Selected environment, if any.
    pub environment: Option<&'options str>,
    /// The one consumer to print the variables of, if any.
    pub consumer: Option<&'options PrintConsumer>,
}

/// The consumer whose variables `env print` prints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrintConsumer {
    /// A task, by its full name.
    Task(String),
    /// A command run by `cuenv exec`, as written on the command line.
    Exec(String),
    /// The shell.
    Shell,
}

/// Print environment variables from the CUE configuration.
///
/// Lists the declared variables, or prints what one consumer receives with the
/// selected environment applied.
///
/// # Errors
///
/// Returns an error if CUE evaluation fails, secrets cannot be resolved,
/// or the format is unsupported.
#[instrument(name = "env_print", skip(executor))]
pub async fn execute_env_print(
    path: &str,
    options: EnvPrintOptions<'_>,
    executor: &CommandExecutor,
) -> Result<String> {
    let EnvPrintOptions {
        format,
        environment,
        consumer,
    } = options;
    tracing::info!("Starting env print command");

    let Some(project) = load_project(path, executor)? else {
        return Err(cuenv_core::Error::configuration(
            "`env print` needs a project; this CUE package is not one".to_string(),
        ));
    };
    if let Some(environment) = environment {
        project
            .check_environment(environment)
            .map_err(|error| cuenv_core::Error::configuration(error.to_string()))?;
    }
    let Some(consumer) = consumer else {
        return list_pulls(&project, format);
    };
    let request = ConsumerRequest {
        project: &project,
        consumer,
        environment,
        directory: Path::new(path),
    };
    let resolved = consumer_variables(&request).await?;
    format_variables(&resolved, format)
}

fn format_variables(resolved_vars: &HashMap<String, String>, format: &str) -> Result<String> {
    let output = match format {
        "json" => serde_json::to_string_pretty(resolved_vars)
            .map_err(|e| cuenv_core::Error::configuration(format!("Failed to format JSON: {e}")))?,
        "env" | "text" | "simple" => format_as_env_vars(resolved_vars),
        other => {
            return Err(cuenv_core::Error::configuration(format!(
                "Unsupported format: '{other}'. Supported formats are 'env', 'text', and 'json'."
            )));
        }
    };

    tracing::info!("Env print command completed successfully");
    Ok(output)
}

/// The project at `path`, or `None` when the instance is not a project.
fn load_project(path: &str, executor: &CommandExecutor) -> Result<Option<Project>> {
    let target_path = Path::new(path).canonicalize().map_err(|e| {
        cuenv_core::Error::io_with_path("canonicalize path", Path::new(path).to_path_buf(), e)
    })?;
    let module = executor.module(&target_path)?;
    let relative_path = crate::commands::relative_path_from_root(&module.root, &target_path);
    let Some(instance) = module.get(&relative_path) else {
        return Ok(None);
    };
    if !matches!(instance.kind, cuenv_core::InstanceKind::Project) {
        return Ok(None);
    }
    instance.deserialize().map(Some)
}

/// What `env print --task|--exec|--shell` prints the variables of.
struct ConsumerRequest<'request> {
    project: &'request Project,
    consumer: &'request PrintConsumer,
    environment: Option<&'request str>,
    directory: &'request Path,
}

/// The variables the consumer receives, resolved: what it pulls into its own
/// `env`, selected with the selected environment and the contexts active for
/// it.
async fn consumer_variables(request: &ConsumerRequest<'_>) -> Result<HashMap<String, String>> {
    let ConsumerRequest {
        project,
        consumer,
        environment,
        directory,
    } = *request;
    let (own, kind): (HashMap<String, EnvValue>, Consumer<'_>) = match consumer {
        PrintConsumer::Task(name) => {
            let task = find_task(project, name).ok_or_else(|| {
                cuenv_core::Error::configuration(format!("task '{name}' is not defined"))
            })?;
            let mut own = HashMap::new();
            for (variable, value) in &task.env {
                // An output reference or a host passthrough is known only
                // when the task runs.
                if let Ok(value) = serde_json::from_value::<EnvValue>(value.clone()) {
                    own.insert(variable.clone(), value);
                }
            }
            (own, Consumer::Task)
        }
        PrintConsumer::Exec(command) => (
            project
                .exec
                .get(command)
                .map_or_default(|exec| exec.env.clone()),
            Consumer::Exec(command),
        ),
        PrintConsumer::Shell => {
            return crate::commands::export::shell_env_vars(project, directory);
        }
    };
    let pulled = Pulled {
        env: &own,
        definitions: &project.contexts,
        environment,
        consumer: kind,
        directory,
    }
    .resolve(&std::collections::BTreeSet::new())
    .await?;
    cuenv_events::register_secrets(pulled.secrets);
    Ok(pulled.vars)
}

/// The `vars` of a project and who pulls each, without values.
fn list_pulls(project: &Project, format: &str) -> Result<String> {
    let pulled = pulls(project);
    let mut by_variable: BTreeMap<&str, Vec<(&ConsumerName, &str)>> = BTreeMap::new();
    for (consumer, list) in &pulled {
        for pull in list {
            for source in &pull.from {
                by_variable
                    .entry(source)
                    .or_default()
                    .push((consumer, &pull.variable));
            }
        }
    }
    let describe = |consumer: &ConsumerName, variable: &str, name: &str| {
        let who = if consumer.name.is_empty() {
            consumer.kind.label().to_string()
        } else {
            format!("{} {}", consumer.kind.label(), consumer.name)
        };
        if variable == name {
            who
        } else {
            format!("{who} (as {variable})")
        }
    };
    match format {
        "json" => {
            let vars: BTreeMap<&String, serde_json::Value> = project
                .vars
                .iter()
                .map(|(name, value)| {
                    let pulled_by: Vec<serde_json::Value> = by_variable
                        .get(name.as_str())
                        .into_iter()
                        .flatten()
                        .map(|(consumer, variable)| {
                            serde_json::json!({
                                "kind": consumer.kind.label(),
                                "name": consumer.name,
                                "as": variable,
                            })
                        })
                        .collect();
                    (
                        name,
                        serde_json::json!({
                            "scoped": matches!(value, EnvValue::Scoped(_)),
                            "secret": value.is_secret(),
                            "pulledBy": pulled_by,
                        }),
                    )
                })
                .collect();
            serde_json::to_string_pretty(&vars).map_err(|e| {
                cuenv_core::Error::configuration(format!("Failed to format JSON: {e}"))
            })
        }
        "env" | "text" | "simple" => {
            let lines: Vec<String> = project
                .vars
                .iter()
                .collect::<BTreeMap<_, _>>()
                .into_iter()
                .map(|(name, value)| {
                    let kind = match (matches!(value, EnvValue::Scoped(_)), value.is_secret()) {
                        (true, true) => "scoped, secret",
                        (true, false) => "scoped",
                        (false, true) => "secret",
                        (false, false) => "plain",
                    };
                    let who: Vec<String> = by_variable
                        .get(name.as_str())
                        .into_iter()
                        .flatten()
                        .map(|(consumer, variable)| describe(consumer, variable, name))
                        .collect();
                    let who = if who.is_empty() {
                        "not pulled".to_string()
                    } else {
                        who.join(", ")
                    };
                    format!("{name} [{kind}]: {who}")
                })
                .collect();
            Ok(lines.join("\n"))
        }
        other => Err(cuenv_core::Error::configuration(format!(
            "Unsupported format: '{other}'. Supported formats are 'env', 'text', and 'json'."
        ))),
    }
}

/// Format environment variables as shell-style KEY=VALUE pairs.
#[must_use]
fn format_as_env_vars(env_map: &std::collections::HashMap<String, String>) -> String {
    let mut lines = Vec::new();

    // Sort keys for consistent output
    let mut keys: Vec<&String> = env_map.keys().collect();
    keys.sort();

    for key in keys {
        let value = &env_map[key];
        lines.push(format!("{key}={value}"));
    }

    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn test_format_as_env_vars_basic() {
        let mut env_map = HashMap::new();
        env_map.insert(
            "DATABASE_URL".to_string(),
            "postgres://localhost/mydb".to_string(),
        );
        env_map.insert("DEBUG".to_string(), "true".to_string());
        env_map.insert("PORT".to_string(), "3000".to_string());

        let result = format_as_env_vars(&env_map);
        let lines: Vec<&str> = result.split('\n').collect();

        // Should be sorted alphabetically
        assert_eq!(lines.len(), 3);
        assert!(lines.contains(&"DATABASE_URL=postgres://localhost/mydb"));
        assert!(lines.contains(&"DEBUG=true"));
        assert!(lines.contains(&"PORT=3000"));
    }

    fn project_with_pulls() -> Project {
        serde_json::from_value(serde_json::json!({
            "name": "web",
            "vars": {
                "LEVEL": "info",
                "TOKEN": {"resolver": "onepassword", "ref": "op://v/i/f"},
                "URL": {"cuenvScopedVar": true, "default": "d", "production": "p"},
                "SPARE": "x",
            },
            "exec": {"bun": {"env": {
                "NPM_TOKEN": {"resolver": "onepassword", "ref": "op://v/i/f"},
            }}},
            "shell": {"env": {"LEVEL": "info"}},
            "tasks": {"build": {"command": "bun", "env": {
                "URL": {"cuenvScopedVar": true, "default": "d", "production": "p"},
            }}},
        }))
        .unwrap()
    }

    #[test]
    fn the_listing_names_who_pulls_each_var_and_no_values() {
        let text = list_pulls(&project_with_pulls(), "text").unwrap();
        assert_eq!(
            text.lines().collect::<Vec<_>>(),
            [
                "LEVEL [plain]: shell",
                "SPARE [plain]: not pulled",
                "TOKEN [secret]: exec bun (as NPM_TOKEN)",
                "URL [scoped]: task build",
            ]
        );
        assert!(!text.contains("op://"));
    }

    #[test]
    fn the_json_listing_marks_scoped_and_secret_vars() {
        let json: serde_json::Value =
            serde_json::from_str(&list_pulls(&project_with_pulls(), "json").unwrap()).unwrap();
        assert_eq!(json["URL"]["scoped"], true);
        assert_eq!(json["TOKEN"]["secret"], true);
        assert_eq!(json["TOKEN"]["pulledBy"][0]["kind"], "exec");
        assert_eq!(json["SPARE"]["pulledBy"], serde_json::json!([]));
    }

    #[test]
    fn an_unsupported_listing_format_is_refused() {
        assert!(list_pulls(&project_with_pulls(), "yaml").is_err());
    }

    #[test]
    fn test_format_as_env_vars_empty() {
        let env_map: HashMap<String, String> = HashMap::new();
        let result = format_as_env_vars(&env_map);
        assert_eq!(result, "");
    }
}
