//! Resolving the state store, its credential and the project variables.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use async_trait::async_trait;
use cuenv_core::context::{
    Consumer, Facts, Overrides, Pulled, ScopeRequest, Selection, scope_for, select_scoped,
};
use cuenv_core::environment::ScopeSelection;
use cuenv_infrastructure::StateStore;
use cuenv_infrastructure::secrets::{SecretFailure, SecretReference, SecretResolver, Secrets};
use cuenv_manifest::environment::EnvValue;
use cuenv_manifest::manifest::{
    InfrastructurePolicyAction, InfrastructureSelectionError, InfrastructureState,
    ProviderEnvironment, StateToken,
};
use cuenv_manifest::secrets::Secret;

use super::action::InfrastructureAction;
use super::dispatch::StoreScope;
use super::evaluation::Target;

use super::invocation::Invocation;
use super::provider_environment;
use super::provider_environment::ProviderEnvironmentInputs;
use crate::cli::CliError;

/// What running the command needs from the environment and the state store.
pub(super) struct Resolved {
    pub(super) store: Arc<dyn StateStore>,
    /// Resolved project variables overlaid on the provider's host environment.
    pub(super) provider_environment_variables: BTreeMap<String, String>,
    /// Names removed from the provider's environment after the overlay.
    pub(super) withheld_environment_variables: Vec<String>,
}

/// The variables `infrastructure.env` pulls from `vars`, selected for the
/// action.
fn pulled_variables(
    target: &Target,
    action: InfrastructurePolicyAction,
) -> Result<HashMap<String, EnvValue>, CliError> {
    let pulled = Pulled {
        env: &target.infrastructure.env,
        definitions: &target.contexts,
        environment: target.environment.as_deref(),
        consumer: Consumer::Infrastructure(action),
        directory: &target.project_directory,
    };
    pulled
        .scope()
        .and_then(|scope| select_scoped(pulled.env, &scope))
        .map_err(|error| CliError::config(error.to_string()))
}

/// Resolve the project's environment variables the action may use, connect
/// to the state store, and decide what providers inherit.
#[tracing::instrument(name = "infra.resolve", skip_all)]
pub(super) async fn resolve(
    action: &InfrastructureAction,
    target: &Target,
) -> Result<Resolved, CliError> {
    let policy_name = action.policy_name();
    let mut project_environment_variables = match &target.project_environment {
        Some(project_environment) => Selection {
            env: project_environment,
            definitions: &target.contexts,
            environment: target.environment.as_deref(),
            consumer: Consumer::Infrastructure(policy_name),
            directory: &target.project_directory,
        }
        .variables()
        .map_err(|error| CliError::config(error.to_string()))?,
        None => HashMap::new(),
    };
    project_environment_variables.extend(pulled_variables(target, policy_name)?);
    let policy_withheld: Vec<String> = if action.uses_provider_environment() {
        project_environment_variables
            .iter()
            .filter(|(_, value)| !value.is_accessible_by_infrastructure(policy_name))
            .map(|(name, _)| name.clone())
            .collect()
    } else {
        Vec::new()
    };
    let configured_state = &target.infrastructure.state;
    let state = state_for_contexts(policy_name, target)?;
    let state = state.as_ref();
    // The credentials of every context, active or not, stay away from
    // providers.
    let token_variables: Vec<String> = configured_state
        .credentials()
        .iter()
        .filter_map(|credential| credential.token)
        .chain(configured_state.context_tokens())
        .filter_map(StateToken::passthrough_variable)
        .map(str::to_string)
        .chain(target.infrastructure.scoped_state_passthrough_variables())
        .collect();
    // The state backend's credentials are resolved first and on their own:
    // the store is connected before any other project secret is resolved.
    let credential = resolve_state_token(policy_name, state).await?;
    let store = super::dispatch::connect(
        state,
        credential,
        &StoreScope {
            instance: &target.instance,
            tenant: &target.tenant,
        },
    )
    .map_err(|error| super::failure::failure(&error, &Invocation::default()))?;
    let (resolved_variables, secrets) = resolve_environment_variables(
        policy_name,
        &environment_variables_for_action(action, &project_environment_variables),
    )
    .await?;
    cuenv_events::register_secrets(secrets);
    // A project variable named like the token's passthrough variable never
    // reaches a provider either.
    let mut provider_environment_variables: BTreeMap<String, String> = resolved_variables
        .into_iter()
        .filter(|(name, _)| !token_variables.contains(name))
        .collect();
    let provided: Vec<String> = provider_environment_variables.keys().cloned().collect();
    // The remote cache's credentials are named by the project's configuration.
    // Their values are secrets cuenv holds: redact them, and (below) keep
    // them from providers unless the project passes them.
    cuenv_events::register_secrets(
        target
            .remote_cache_credential_variables
            .iter()
            .filter_map(|name| std::env::var(name).ok())
            .filter(|value| !value.is_empty()),
    );
    let mut withheld_environment_variables = if action.uses_provider_environment() {
        if target.provider_environment == ProviderEnvironment::Isolated {
            // Proxy URLs carrying credentials reach isolated providers
            // without them (an overlay replaces the inherited value).
            provider_environment_variables.extend(provider_environment::isolated_proxy_overlay(
                std::env::vars_os(),
                &provided,
            ));
        }
        provider_environment::withheld_environment_variables(&ProviderEnvironmentInputs {
            mode: target.provider_environment,
            ambient: std::env::vars_os().map(|(name, _)| name).collect(),
            provided: &provided,
            policy_withheld: &policy_withheld,
            configured_credentials: &target.remote_cache_credential_variables,
            token_variables: &token_variables
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
        })
    } else {
        Vec::new()
    };
    // Withheld whatever the action, so an engine never hands it on.
    withheld_environment_variables.extend(token_variables);
    withheld_environment_variables.sort();
    withheld_environment_variables.dedup();
    Ok(Resolved {
        store,
        provider_environment_variables,
        withheld_environment_variables,
    })
}

/// What the scoped values of the state are selected with for `action`; `None`
/// when the state holds none.
fn state_scope(
    action: InfrastructurePolicyAction,
    target: &Target,
) -> Result<Option<ScopeSelection>, CliError> {
    if target.infrastructure.scoped_state.is_none() {
        return Ok(None);
    }
    scope_for(ScopeRequest {
        definitions: &target.contexts,
        environment: target.environment.as_deref(),
        consumer: Consumer::Infrastructure(action),
        directory: &target.project_directory,
    })
    .map(Some)
    .map_err(|error| CliError::config(error.to_string()))
}

/// The state backend with the credentials `action` uses: those of the active
/// context when `infrastructure.state.s3.context` names it, the backend's
/// own otherwise. Facts are detected only when a context has credentials.
pub(super) fn state_for_contexts(
    action: InfrastructurePolicyAction,
    target: &Target,
) -> Result<Cow<'_, InfrastructureState>, CliError> {
    if let Some(scope) = state_scope(action, target)? {
        let selected = target
            .infrastructure
            .state_in(&scope)
            .map_err(|error| match error {
                InfrastructureSelectionError::ScopedConflict(conflict) => {
                    CliError::config(format!("`infrastructure.state`: {conflict}"))
                }
                _ => CliError::config_with_help(
                    "invalid `infrastructure.state` for this command",
                    "Give every required state field a `default`, or a key for each environment and context a command can run with.",
                ),
            })?;
        if let Some(selected) = selected {
            return Ok(Cow::Owned(selected));
        }
    }
    let state = &target.infrastructure.state;
    let InfrastructureState::S3(s3) = state else {
        return Ok(Cow::Borrowed(state));
    };
    if s3.context.is_empty() {
        return Ok(Cow::Borrowed(state));
    }
    let names: Vec<&str> = s3.context.keys().map(String::as_str).collect();
    let active = Overrides {
        field: "infrastructure.state.s3.context",
        names: &names,
        definitions: &target.contexts,
    }
    .active(
        &Facts::detect(&target.project_directory),
        Consumer::Infrastructure(action),
    )
    .map_err(|error| CliError::config(error.to_string()))?;
    tracing::debug!(?action, ?active, "State credentials context");
    Ok(match active {
        Some(name) => Cow::Owned(InfrastructureState::S3(Box::new(
            s3.with_credentials(&s3.context[name]),
        ))),
        None => Cow::Borrowed(state),
    })
}

/// Resolve the variables the policy of `action` allows, one resolution per
/// variable and all at once, so a failure names the variable it concerns.
/// Returns the values and every secret part, for redaction.
pub(super) async fn resolve_environment_variables(
    action: InfrastructurePolicyAction,
    variables: &HashMap<String, EnvValue>,
) -> Result<(HashMap<String, String>, Vec<String>), CliError> {
    let mut resolutions = tokio::task::JoinSet::new();
    for (name, value) in variables
        .iter()
        .filter(|(_, value)| value.is_accessible_by_infrastructure(action))
    {
        let (name, value) = (name.clone(), value.clone());
        resolutions.spawn(async move {
            let single = HashMap::from([(name.clone(), value)]);
            let resolved =
                cuenv_core::environment::Environment::resolve_for_infrastructure_with_secrets(
                    action, &single,
                )
                .await;
            (name, resolved)
        });
    }
    let mut resolved_variables = HashMap::new();
    let mut secret_values = Vec::new();
    let mut failures: BTreeMap<String, CliError> = BTreeMap::new();
    while let Some(joined) = resolutions.join_next().await {
        let (name, resolved) = joined.map_err(|error| {
            CliError::eval(format!("a secret resolution stopped unexpectedly: {error}"))
        })?;
        match resolved {
            Ok((values, secrets)) => {
                resolved_variables.extend(values);
                secret_values.extend(secrets);
            }
            Err(error) => {
                failures.insert(name.clone(), secret_failure(&name, error));
            }
        }
    }
    // Several can fail at once; report the first by name, deterministically.
    match failures.into_values().next() {
        Some(failure) => Err(failure),
        None => Ok((resolved_variables, secret_values)),
    }
}

/// The error for an environment variable whose secret could not be resolved:
/// it names the variable, and it is a failure of the secret provider (exit
/// code 3, like every other secret resolution error), not of the command line.
pub(super) fn secret_failure(variable: &str, error: cuenv_core::Error) -> CliError {
    let message = CliError::from(error).message().to_string();
    let reason = message
        .strip_prefix("Failed to resolve secret 'secret': ")
        .unwrap_or(&message);
    CliError::eval_with_help(
        format!("cannot resolve the secret for environment variable {variable}: {reason}"),
        format!(
            "Check the configuration and credentials of the secret provider behind {variable} \
             (1Password, AWS, Vault, a command...), and that the action's policy \
             (`allowInfrastructure`) lets it be used."
        ),
    )
}

/// The state backend's credentials, resolved: one token for Turso and D1,
/// an access key ID, a secret access key and an optional session token for
/// S3. Every value is registered for redaction.
pub(super) struct StateCredential {
    pub(super) values: Vec<ResolvedCredential>,
}

/// One resolved credential.
pub(super) struct ResolvedCredential {
    /// The configuration field it comes from.
    pub(super) field: &'static str,
    /// The value; `None` when unset or empty.
    pub(super) value: Option<String>,
    /// Why `value` is `None`, naming the configuration field.
    pub(super) absence: String,
}

impl StateCredential {
    /// The credential configured at `field`.
    pub(super) fn get(&self, field: &str) -> Option<&ResolvedCredential> {
        self.values
            .iter()
            .find(|credential| credential.field == field)
    }
}

/// Resolve the state backend's credentials: read a passthrough variable
/// from the cuenv process environment, or resolve a literal, secret or
/// interpolation like a project environment variable. Every resolved secret
/// part and every credential is registered for redaction before anything
/// is connected.
pub(super) async fn resolve_state_token(
    action: InfrastructurePolicyAction,
    state: &InfrastructureState,
) -> Result<StateCredential, CliError> {
    let mut values = Vec::new();
    for credential in state.credentials() {
        values.push(resolve_credential(action, credential.field, credential.token).await?);
    }
    Ok(StateCredential { values })
}

async fn resolve_credential(
    action: InfrastructurePolicyAction,
    field: &'static str,
    token: Option<&StateToken>,
) -> Result<ResolvedCredential, CliError> {
    let (value, absence) = match token {
        None => (None, format!("`{field}` is not configured")),
        Some(StateToken::Passthrough { name }) => (
            std::env::var(name).ok(),
            format!("`{field}` reads {name}, which is not set or is empty"),
        ),
        Some(StateToken::Value(value)) => {
            let single = HashMap::from([(field.to_string(), value.clone())]);
            let (mut values, secrets) =
                cuenv_core::environment::Environment::resolve_for_infrastructure_with_secrets(
                    action, &single,
                )
                .await
                .map_err(|error| state_token_failure(field, error))?;
            cuenv_events::register_secrets(secrets);
            (
                values.remove(field),
                format!("`{field}` resolved to an empty value"),
            )
        }
    };
    let value = value.filter(|value| !value.is_empty());
    // Redact the value from every output from here on, including provider
    // and store errors that might echo it.
    if let Some(value) = &value {
        cuenv_events::register_secret(value.clone());
    }
    Ok(ResolvedCredential {
        field,
        value,
        absence,
    })
}

/// The error for a state token whose secret could not be resolved, a failure
/// of the secret provider like [`secret_failure`].
pub(super) fn state_token_failure(field: &str, error: cuenv_core::Error) -> CliError {
    let message = CliError::from(error).message().to_string();
    let reason = message
        .strip_prefix("Failed to resolve secret 'secret': ")
        .unwrap_or(&message);
    CliError::eval_with_help(
        format!("cannot resolve the state token `{field}`: {reason}"),
        format!(
            "Check the configuration and credentials of the secret provider behind `{field}` \
             (1Password, AWS, Vault, a command...)."
        ),
    )
}

/// The project variables an action resolves: all of them for an action that
/// starts providers, none for a state-only action.
pub(super) fn environment_variables_for_action(
    action: &InfrastructureAction,
    project_environment: &HashMap<String, EnvValue>,
) -> HashMap<String, EnvValue> {
    if action.uses_provider_environment() {
        project_environment.clone()
    } else {
        HashMap::new()
    }
}

/// The secrets of resource and data-source configuration for `action`: each
/// is resolved at most once for the whole command, through the same
/// resolvers as the project's variables. A command that starts no provider
/// never resolves one.
pub(super) fn configuration_secrets(action: &InfrastructureAction) -> Arc<Secrets> {
    let resolver: Arc<dyn SecretResolver> = if action.uses_provider_environment() {
        Arc::new(ConfigurationSecretResolver {
            action: action.policy_name(),
        })
    } else {
        Arc::new(NoSecrets)
    };
    Arc::new(Secrets::new(resolver))
}

/// Resolves a `#Secret` from resource or data-source configuration.
///
/// The secret is declared by the infrastructure configuration itself, so no
/// `allowInfrastructure` policy applies: policies govern the project's shared
/// variables. Failures carry no resolver output, which could echo the value.
struct ConfigurationSecretResolver {
    action: InfrastructurePolicyAction,
}

#[async_trait]
impl SecretResolver for ConfigurationSecretResolver {
    async fn resolve(&self, secret: &SecretReference) -> Result<String, SecretFailure> {
        const NAME: &str = "configuration secret";
        let parsed: Secret =
            serde_json::from_value(serde_json::Value::Object(secret.descriptor().clone()))
                .map_err(|_| SecretFailure::new("its fields do not describe a secret"))?;
        let single = HashMap::from([(NAME.to_string(), EnvValue::Secret(parsed))]);
        let (mut values, parts) =
            cuenv_core::environment::Environment::resolve_for_infrastructure_with_secrets(
                self.action,
                &single,
            )
            .await
            .map_err(|_| SecretFailure::new("the resolver reported an error"))?;
        cuenv_events::register_secrets(parts);
        values
            .remove(NAME)
            .ok_or_else(|| SecretFailure::new("the resolver returned no value"))
    }
}

/// For commands that start no provider: they never need a secret's value.
struct NoSecrets;

#[async_trait]
impl SecretResolver for NoSecrets {
    async fn resolve(&self, _secret: &SecretReference) -> Result<String, SecretFailure> {
        Err(SecretFailure::new(
            "this command does not resolve configuration secrets",
        ))
    }
}
