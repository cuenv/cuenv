//! The context a command runs in, and dispatching an action to its handler.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use cuenv_events::emit_stderr;
use cuenv_infrastructure::references::ConfigurationEvaluator;
use cuenv_infrastructure::secrets::Secrets;
use cuenv_infrastructure::{
    AddressingChoice, Credentials, D1Configuration, D1StateStore, EngineOptions, EngineSetup,
    InfrastructureEngine, InfrastructureError, ObjectLocation, ObjectStateStore,
    ObjectStoreConfiguration, PlanMode, ProjectInstance, StateStore, TenantKey, TursoConfiguration,
    TursoStateStore, UnrecordedStore,
};
use cuenv_manifest::lockfile::LockedInfrastructureProvider;
use cuenv_manifest::manifest::{
    Infrastructure, InfrastructurePolicyAction, InfrastructureState, S3Addressing, S3State,
};

use super::action::{InfrastructureAction, LockListing, MigrateRequest, StateAction};
use super::apply::{Convergence, ImportRequest};
use super::confirm::Answers;

use super::guard::Siblings;
use super::interrupts::Interrupts;
use super::invocation::Invocation;
use super::migrate::MigrationRun;
use super::object_state::Restore;
use super::output::Output;
use super::resolve::StateCredential;

use super::types;
use crate::cli::CliError;

/// What every stateful subcommand works with.
pub(super) struct CommandContext<'context> {
    pub(super) store: &'context Arc<dyn StateStore>,
    pub(super) tenant: &'context TenantKey,
    /// The CUE instance (directory and package) this run evaluated.
    pub(super) instance: &'context ProjectInstance,
    /// The project's other state identities.
    pub(super) siblings: &'context Siblings,
    /// How hints name this run's project and environment.
    pub(super) invocation: &'context Invocation,
    pub(super) output: &'context Output,
    pub(super) interrupts: &'context Interrupts,
    pub(super) answers: &'context dyn Answers,
}

/// What an engine is built from, besides the context.
pub(super) struct EngineInputs {
    pub(super) infrastructure: Infrastructure,
    pub(super) configuration_evaluator: Option<Arc<dyn ConfigurationEvaluator>>,
    /// Provider releases the CUE module's `cuenv.lock` pins.
    pub(super) locked_providers: BTreeMap<String, LockedInfrastructureProvider>,
    pub(super) project_directory: PathBuf,
    /// Resolved project variables overlaid on the provider's host environment.
    pub(super) provider_environment_variables: BTreeMap<String, String>,
    /// Project variables rejected by policy must not leak through inherited
    /// host variables with the same name.
    pub(super) withheld_environment_variables: Vec<String>,
    /// Where unrecorded changes are saved; the user state directory when
    /// `None`.
    pub(super) unrecorded_directory: Option<PathBuf>,
    /// Resolves the secrets of resource and data-source configuration, once
    /// each for the whole command.
    pub(super) secrets: Arc<Secrets>,
}

pub(super) async fn dispatch(
    action: &InfrastructureAction,
    context: &CommandContext<'_>,
    inputs: EngineInputs,
) -> Result<(), CliError> {
    match action {
        InfrastructureAction::State(StateAction::List) => {
            let resources = context
                .interrupts
                .until_interrupted(context.store.list(context.tenant))
                .await?
                .map_err(|error| super::failure::failure(&error, context.invocation))?;
            let other_environments =
                super::state_actions::resources_in_other_environments(context).await?;
            context.output.state(
                context.tenant,
                &resources,
                context.store.location(context.tenant).as_deref(),
            );
            context.output.other_environments(&other_environments);
            Ok(())
        }
        InfrastructureAction::State(StateAction::Locks(listing)) => {
            let module = context.tenant.module_path();
            let listed = match (listing, context.store.object_features()) {
                (LockListing::Module, Some(features)) => {
                    context
                        .interrupts
                        .until_interrupted(features.module_locks(module))
                        .await?
                }
                _ => {
                    context
                        .interrupts
                        .until_interrupted(context.store.locks())
                        .await?
                }
            };
            let mut locks = listed.map_err(|error| {
                let failed = super::failure::failure(&error, context.invocation);
                if *listing == LockListing::All && error.to_string().contains("AccessDenied") {
                    failed.with_help(
                        "The state credential is probably prefix-scoped to some modules: list \
                         this module's locks without --all.",
                    )
                } else {
                    failed
                }
            })?;
            if *listing == LockListing::Module {
                locks.retain(|held| held.module_path == module);
            }
            context.output.locks(&locks, context.invocation);
            Ok(())
        }
        InfrastructureAction::State(StateAction::Pull) => super::object_state::pull(context).await,
        InfrastructureAction::State(StateAction::Restore {
            serial,
            confirmation,
        }) => {
            super::object_state::restore(
                context,
                &Restore {
                    unrecorded: &unrecorded_store(&inputs, context)?,
                    serial: *serial,
                    confirmation: *confirmation,
                },
            )
            .await
        }
        InfrastructureAction::State(StateAction::Rename(source)) => {
            super::object_state::rename(context, source, &unrecorded_store(&inputs, context)?).await
        }
        InfrastructureAction::State(StateAction::Migrate(request)) => {
            // Boxed: the migration's future is large and runs once.
            Box::pin(migrate_state(context, &inputs, *request)).await
        }
        InfrastructureAction::State(StateAction::Remove { address }) => {
            super::state_actions::remove_resource(context, address).await
        }
        InfrastructureAction::State(StateAction::Recover { overrides }) => {
            super::state_actions::recover(context, &unrecorded_store(&inputs, context)?, *overrides)
                .await
        }
        InfrastructureAction::State(StateAction::Adopt) => {
            super::state_actions::adopt(context);
            Ok(())
        }
        InfrastructureAction::Unlock {
            lock_identifier,
            fence,
            ..
        } => {
            context
                .interrupts
                .until_interrupted(super::state_actions::unlock(
                    context,
                    lock_identifier.as_deref(),
                    *fence,
                ))
                .await?
        }
        InfrastructureAction::Plan => super::apply::plan(context, inputs).await,
        InfrastructureAction::Import {
            address,
            identifier,
            identity,
        } => {
            super::apply::import(ImportRequest {
                context,
                inputs,
                address,
                identifier,
                identity: *identity,
            })
            .await
        }
        InfrastructureAction::Apply {
            confirmation,
            identity,
            expected_plan,
            ..
        } => {
            super::apply::converge(
                &Convergence {
                    mode: PlanMode::Apply,
                    confirmation: *confirmation,
                    identity: *identity,
                    expected_plan: expected_plan.as_deref(),
                    context,
                },
                inputs,
            )
            .await
        }
        InfrastructureAction::Destroy {
            confirmation,
            identity,
        } => {
            super::apply::converge(
                &Convergence {
                    mode: PlanMode::Destroy,
                    confirmation: *confirmation,
                    identity: *identity,
                    expected_plan: None,
                    context,
                },
                inputs,
            )
            .await
        }
    }
}

/// `state migrate`: connect the `migrateStateTo` store and migrate.
async fn migrate_state(
    context: &CommandContext<'_>,
    inputs: &EngineInputs,
    request: MigrateRequest,
) -> Result<(), CliError> {
    super::run::require_migration_maintenance(&request)?;
    let Some(target) = &inputs.infrastructure.migrate_state_to else {
        return Err(CliError::config_with_help(
            "`state migrate` needs `infrastructure.migrateStateTo`, naming the backend to copy \
             the state to",
            "Keep `state` naming the backend the state is in now, and add \
             `migrateStateTo: s3: {...}`.",
        ));
    };
    let InfrastructureState::S3(s3) = target else {
        return Err(CliError::config(format!(
            "`state migrate` copies state to S3 only; `migrateStateTo` names {}",
            target.backend()
        )));
    };
    if !s3.context.is_empty() {
        return Err(CliError::config(
            "`migrateStateTo.s3.context` is not supported: a migration target takes one set of \
             credentials",
        ));
    }
    let credential =
        super::resolve::resolve_state_token(InfrastructurePolicyAction::StateMigrate, target)
            .await?;
    let store = connect_object_store(
        s3,
        &credential,
        &StoreScope {
            instance: context.instance,
            tenant: context.tenant,
        },
    )
    .map_err(|error| super::failure::failure(&error, context.invocation))?;
    super::migrate::migrate(
        context,
        &MigrationRun {
            target: &store,
            unrecorded: &unrecorded_store(inputs, context)?,
            source_label: inputs.infrastructure.state.backend().to_string(),
            target_root: s3.root.as_deref(),
            request,
        },
    )
    .await
}

/// The provider releases the `cuenv.lock` of the CUE module holding
/// `project_directory` pins; none outside a CUE module or without a lockfile.
pub(super) fn locked_providers(
    project_directory: &std::path::Path,
) -> Result<BTreeMap<String, LockedInfrastructureProvider>, CliError> {
    match types::Module::containing(project_directory) {
        Ok(module) => Ok(module.lockfile()?.infrastructure_providers),
        Err(_) => Ok(BTreeMap::new()),
    }
}

pub(super) fn engine_setup(context: &CommandContext<'_>, inputs: EngineInputs) -> EngineSetup {
    let withheld_environment_variables = inputs.withheld_environment_variables;
    EngineSetup {
        tenant: context.tenant.clone(),
        store: Arc::clone(context.store),
        infrastructure: inputs.infrastructure,
        options: EngineOptions {
            project_directory: inputs.project_directory,
            plugin_cache_directory: None,
            withheld_environment_variables,
            provider_environment_variables: inputs.provider_environment_variables,
            unrecorded_directory: inputs.unrecorded_directory,
            // Every provider the engine launches is registered with the
            // command's interrupt handling.
            cancellation: context.interrupts.cancellation().clone(),
            locked_providers: inputs.locked_providers,
        },
    }
}

pub(super) fn engine(
    context: &CommandContext<'_>,
    mut inputs: EngineInputs,
) -> InfrastructureEngine {
    let evaluator = inputs.configuration_evaluator.take();
    let secrets = Arc::clone(&inputs.secrets);
    let mut engine = InfrastructureEngine::new(engine_setup(context, inputs));
    if let Some(evaluator) = evaluator {
        engine.set_configuration_evaluator(evaluator);
    }
    engine.set_secrets(secrets);
    engine
}

pub(super) fn unrecorded_store(
    inputs: &EngineInputs,
    context: &CommandContext<'_>,
) -> Result<UnrecordedStore, CliError> {
    let unrecorded = inputs
        .unrecorded_directory
        .as_ref()
        .map_or_else(UnrecordedStore::default_location, |directory| {
            Ok(UnrecordedStore::at(directory))
        })
        .map_err(|error| super::failure::failure(&error, context.invocation))?;
    unrecorded
        .bound_to(context.store.as_ref())
        .map_err(|error| super::failure::failure(&error, context.invocation))
}

/// What a connection is for: the CUE instance whose package an object store
/// keys state by, and the tenant whose prefix its checks use.
pub(super) struct StoreScope<'scope> {
    pub(super) instance: &'scope ProjectInstance,
    pub(super) tenant: &'scope TenantKey,
}

/// Connect to the state store. Nothing is sent yet: reads never create
/// tables, and [`under_lock`] creates or upgrades them (or, for an object
/// store, checks the bucket's conditional requests) before any write.
pub(super) fn connect(
    state: &InfrastructureState,
    credential: StateCredential,
    scope: &StoreScope<'_>,
) -> cuenv_infrastructure::Result<Arc<dyn StateStore>> {
    match state {
        InfrastructureState::Turso(turso) => {
            let (token, absence) = single_token(credential);
            if token.is_none() {
                emit_stderr!(format!(
                    "warning: {absence}; connecting to Turso without an authentication token"
                ));
            }
            Ok(Arc::new(TursoStateStore::try_new(TursoConfiguration {
                url: turso.url.clone(),
                authentication_token: token,
            })?))
        }
        // The Cloudflare API refuses every request without a token.
        InfrastructureState::D1(d1) => {
            let (token, absence) = single_token(credential);
            let api_token = token.ok_or_else(|| {
                InfrastructureError::configuration(format!(
                    "{absence}; D1 state needs a Cloudflare API token with D1 Edit access"
                ))
            })?;
            Ok(Arc::new(D1StateStore::try_new(D1Configuration {
                account_id: d1.account_id.clone(),
                database_id: d1.database_id.clone(),
                api_token,
            })?))
        }
        InfrastructureState::S3(s3) => Ok(Arc::new(connect_object_store(s3, &credential, scope)?)),
    }
}

/// Build the object store an `s3` block names.
pub(super) fn connect_object_store(
    s3: &S3State,
    credential: &StateCredential,
    scope: &StoreScope<'_>,
) -> cuenv_infrastructure::Result<ObjectStateStore> {
    let required = |field: &str| -> cuenv_infrastructure::Result<String> {
        let resolved = credential.get(field);
        resolved
            .and_then(|resolved| resolved.value.clone())
            .ok_or_else(|| {
                let absence = resolved.map_or_else(
                    || format!("`{field}` is not configured"),
                    |resolved| resolved.absence.clone(),
                );
                InfrastructureError::configuration(format!(
                    "{absence}; S3 state needs an access key ID and a secret access key"
                ))
            })
    };
    ObjectStateStore::try_new(ObjectStoreConfiguration {
        endpoint: s3.endpoint.clone(),
        bucket: s3.bucket.clone(),
        region: s3.region.clone(),
        root: s3.root.clone(),
        addressing: object_location(s3).addressing,
        credentials: Credentials {
            access_key_id: required(S3State::ACCESS_KEY_ID_FIELD)?,
            secret_access_key: required(S3State::SECRET_ACCESS_KEY_FIELD)?,
            session_token: credential
                .get(S3State::SESSION_TOKEN_FIELD)
                .and_then(|resolved| resolved.value.clone()),
        },
        package: scope.instance.package().to_string(),
        history: s3.history,
        minimum_write_interval: s3
            .min_write_interval
            .as_deref()
            .map(parse_write_interval)
            .transpose()?,
        probe_tenant: Some(scope.tenant.clone()),
    })
}

/// Where an `s3` state block keeps state.
pub(super) fn object_location(s3: &S3State) -> ObjectLocation<'_> {
    ObjectLocation {
        endpoint: s3.endpoint.as_deref(),
        bucket: &s3.bucket,
        region: &s3.region,
        root: s3.root.as_deref(),
        addressing: match s3.addressing {
            S3Addressing::Auto => AddressingChoice::Auto,
            S3Addressing::VirtualHosted => AddressingChoice::VirtualHosted,
            S3Addressing::Path => AddressingChoice::Path,
        },
    }
}

/// The token of a database backend, and why it is missing.
fn single_token(credential: StateCredential) -> (Option<String>, String) {
    credential.values.into_iter().next().map_or_else(
        || (None, "no state token is configured".to_string()),
        |resolved| (resolved.value, resolved.absence),
    )
}

/// Parse `minWriteInterval`: a whole number of milliseconds (`250ms`) or
/// seconds (`1s`).
pub(super) fn parse_write_interval(text: &str) -> cuenv_infrastructure::Result<Duration> {
    let invalid = || {
        InfrastructureError::configuration(format!(
            "`infrastructure.state.s3.minWriteInterval` must be a whole number of `ms` or `s`, \
             such as \"250ms\" or \"1s\", not \"{}\"",
            cuenv_infrastructure::strip_control_characters(text)
        ))
    };
    let (digits, unit) = text
        .strip_suffix("ms")
        .map(|digits| (digits, Duration::from_millis as fn(u64) -> Duration))
        .or_else(|| {
            text.strip_suffix('s')
                .map(|digits| (digits, Duration::from_secs as fn(u64) -> Duration))
        })
        .ok_or_else(invalid)?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid());
    }
    digits.parse::<u64>().map(unit).map_err(|_| invalid())
}

/// Say where the project's state was last written from, when that was
/// another directory: the project moved, or another checkout with the same
/// module path wrote it. Reads only; nothing is refused, since project names
/// are unique and the state belongs to the project, not to a directory.
#[tracing::instrument(name = "infra.note_last_writer", skip_all)]
pub(super) async fn note_last_writer(context: &CommandContext<'_>) -> Result<(), CliError> {
    let writer = context
        .interrupts
        .until_interrupted(context.store.last_writer(context.tenant))
        .await?
        .map_err(|error| super::failure::failure(&error, context.invocation))?;
    if let Some(writer) = writer
        && writer.instance != *context.instance
    {
        emit_stderr!(format!(
            "note: the state of {} was last written from {} ({}); this run is {}",
            super::guard::tenant_label(context.tenant),
            cuenv_infrastructure::strip_control_characters(writer.instance.as_str()),
            cuenv_infrastructure::strip_control_characters(&writer.recorded_at),
            cuenv_infrastructure::strip_control_characters(context.instance.as_str())
        ));
    }
    Ok(())
}
