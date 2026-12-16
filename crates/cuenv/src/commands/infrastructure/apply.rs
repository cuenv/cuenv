//! Planning, importing, converging and applying changes.

use std::path::PathBuf;

use cuenv_events::emit_stderr;
use cuenv_infrastructure::{
    ApplyContext, ApplyEvent, InfrastructureEngine, InfrastructureError, Plan, PlanMode,
    ReviewedPlanDigest, StateLock,
};
use cuenv_manifest::manifest::InfrastructureState;

use super::action::{ConfirmationPolicy, Identity};

use super::dispatch::{CommandContext, EngineInputs};

use super::interrupts::Interrupts;
use super::invocation::Invocation;

use super::object_state::{RenameCheck, RenameResponse};
use super::output;
use super::output::{Converged, Output};

use crate::cli::CliError;

/// `plan`: refresh and plan without the lock.
pub(super) async fn plan(
    context: &CommandContext<'_>,
    inputs: EngineInputs,
) -> Result<(), CliError> {
    let checks = ChangeChecks::of(&inputs);
    let engine = super::dispatch::engine(context, inputs);
    let mut engine = BeforePlanning {
        context,
        checks: &checks,
        policy: RenamePolicy {
            identity: Identity::Detect,
            response: RenameResponse::Report,
        },
        mode: PlanMode::Apply,
        access: StateAccess::ReadOnly,
    }
    .run(engine)
    .await?;
    // Planning honours the interrupt itself: providers are asked to stop
    // and the next resource is not planned.
    let result = engine.plan(PlanMode::Apply).await;
    engine.shutdown().await;
    let plan = result.map_err(|error| super::failure::failure(&error, context.invocation))?;
    context.interrupts.check()?;
    context.output.plan(&plan);
    context
        .output
        .state_location(context.store.location(context.tenant).as_deref());
    Ok(())
}

/// The inputs needed to import a provider resource.
pub(super) struct ImportRequest<'command, 'context> {
    pub(super) context: &'command CommandContext<'context>,
    pub(super) inputs: EngineInputs,
    pub(super) address: &'command str,
    pub(super) identifier: &'command str,
    pub(super) identity: Identity,
}

#[derive(Clone, Copy)]
struct RenamePolicy {
    identity: Identity,
    response: RenameResponse,
}

/// The checks before a run that may create a tenant's state: a migration
/// under way, a tenant not migrated yet, and a probable rename.
/// What the checks before a run read from the engine's inputs, copied so the
/// inputs can move into the engine while the checks run beside it.
struct ChangeChecks {
    migrate_state_to: Option<InfrastructureState>,
    project_directory: PathBuf,
}

impl ChangeChecks {
    fn of(inputs: &EngineInputs) -> Self {
        Self {
            migrate_state_to: inputs.infrastructure.migrate_state_to.clone(),
            project_directory: inputs.project_directory.clone(),
        }
    }
}

/// Whether the run writes to the state store, which makes the store verify
/// what it needs for writing (for an object store, a capability probe).
#[derive(Clone, Copy, PartialEq, Eq)]
enum StateAccess {
    ReadOnly,
    Writes,
}

/// Everything that happens before the lock is taken, or before planning for a
/// command without one. The providers start while the checks and the state
/// store's own verification run: each waits on a different thing (processes
/// and their APIs, the state bucket), so together they take as long as the
/// slower, not the sum.
struct BeforePlanning<'run, 'context> {
    context: &'run CommandContext<'context>,
    checks: &'run ChangeChecks,
    policy: RenamePolicy,
    mode: PlanMode,
    access: StateAccess,
}

impl BeforePlanning<'_, '_> {
    #[tracing::instrument(name = "infra.before_planning", skip_all)]
    async fn run(self, mut engine: InfrastructureEngine) -> Result<InfrastructureEngine, CliError> {
        let context = self.context;
        let (checked, prepared) = tokio::join!(
            async {
                super::dispatch::note_last_writer(context).await?;
                before_change(context, self.checks, self.policy).await?;
                if self.access == StateAccess::Writes {
                    // The lock needs the store verified; do it now, beside the
                    // providers, rather than after them.
                    context
                        .store
                        .migrate()
                        .await
                        .map_err(|error| super::failure::failure(&error, context.invocation))?;
                }
                Ok::<(), CliError>(())
            },
            engine.prepare_providers(self.mode)
        );
        let outcome = checked.and_then(|()| {
            prepared.map_err(|error| super::failure::failure(&error, context.invocation))
        });
        match outcome {
            Ok(()) => Ok(engine),
            Err(error) => {
                engine.shutdown().await;
                Err(error)
            }
        }
    }
}

#[tracing::instrument(name = "infra.before_change", skip_all)]
async fn before_change(
    context: &CommandContext<'_>,
    inputs: &ChangeChecks,
    policy: RenamePolicy,
) -> Result<(), CliError> {
    if let Some(target) = &inputs.migrate_state_to {
        emit_stderr!(format!(
            "warning: `migrateStateTo` names {} state: a migration is under way. Once `{}` has \
             copied every environment, make it the `state` and remove `migrateStateTo`",
            target.backend(),
            context
                .invocation
                .command("state migrate --confirm-maintenance --source-physical-identity <source-uuid> --target-physical-identity <target-uuid> --all")
        ));
    }
    super::object_state::refuse_unmigrated(context).await?;
    super::object_state::check_rename(
        context,
        &RenameCheck {
            project_directory: &inputs.project_directory,
            identity: policy.identity,
            response: policy.response,
        },
    )
    .await
}

/// Import a provider resource while holding the tenant lock.
pub(super) async fn import(request: ImportRequest<'_, '_>) -> Result<(), CliError> {
    let ImportRequest {
        context,
        inputs,
        address,
        identifier,
        identity,
    } = request;
    let target = super::run::parse_resource_address(address)?;
    let checks = ChangeChecks::of(&inputs);
    let engine = super::dispatch::engine(context, inputs);
    let mut engine = BeforePlanning {
        context,
        checks: &checks,
        policy: RenamePolicy {
            identity,
            response: RenameResponse::Refuse,
        },
        mode: PlanMode::Apply,
        access: StateAccess::Writes,
    }
    .run(engine)
    .await?;
    let importing = &mut engine;
    let result = super::lock::under_lock(context, "import", |lock| async move {
        let warnings = importing
            .import(&target, identifier, &lock)
            .await
            .map_err(|error| super::failure::failure(&error, context.invocation))?;
        context.interrupts.check()?;
        for warning in warnings {
            emit_stderr!(format!("warning: {warning}"));
        }
        context
            .output
            .imported(context.tenant, &target, &context.invocation.command("plan"));
        Ok(())
    })
    .await;
    engine.shutdown().await;
    result
}

/// How a converging command runs.
pub(super) struct Convergence<'run> {
    pub(super) mode: PlanMode,
    pub(super) confirmation: ConfirmationPolicy,
    pub(super) identity: Identity,
    /// The reviewed plan digest the plan made under the lock must have.
    pub(super) expected_plan: Option<&'run str>,
    pub(super) context: &'run CommandContext<'run>,
}

/// `apply` and `destroy`: take the lock, plan, confirm
/// while holding the lock (unless `--yes`), apply exactly that plan.
pub(super) async fn converge(
    convergence: &Convergence<'_>,
    inputs: EngineInputs,
) -> Result<(), CliError> {
    let Convergence {
        mode,
        context,
        identity,
        ..
    } = *convergence;
    let expected_plan = convergence
        .expected_plan
        .map(ReviewedPlanDigest::parse)
        .transpose()
        .map_err(|error| CliError::config(error.to_string()))?;
    let checks = ChangeChecks::of(&inputs);
    let engine = super::dispatch::engine(context, inputs);
    let mut engine = BeforePlanning {
        context,
        checks: &checks,
        policy: RenamePolicy {
            identity,
            response: RenameResponse::Refuse,
        },
        mode,
        access: StateAccess::Writes,
    }
    .run(engine)
    .await?;
    let planning = &mut engine;
    let expected_plan = &expected_plan;
    let result =
        super::lock::under_lock(context, output::operation_name(mode), |lock| async move {
            let plan = planning
                .plan(mode)
                .await
                .map_err(|error| super::failure::failure(&error, context.invocation))?;
            context.interrupts.check()?;
            if mode == PlanMode::Apply {
                super::object_state::refuse_full_state(context, &plan).await?;
            }
            context.output.preview(&plan);
            if let Some(expected) = expected_plan {
                refuse_unreviewed(&plan, expected, context.invocation)?;
            }
            if plan.has_work() && convergence.confirmation == ConfirmationPolicy::Prompt {
                super::confirm::confirm(mode, context).await?;
            }
            apply_plan(Application {
                engine: planning,
                plan: &plan,
                lock: &lock,
                mode,
                output: context.output,
                invocation: context.invocation,
                interrupts: context.interrupts,
            })
            .await?;
            context
                .output
                .state_location(context.store.location(context.tenant).as_deref());
            Ok(())
        })
        .await;
    engine.shutdown().await;
    result
}

/// Refuse a plan whose reviewed digest is not the one a reviewer approved:
/// configuration, state or the real objects changed since that plan.
fn refuse_unreviewed(
    plan: &Plan,
    expected: &ReviewedPlanDigest,
    invocation: &Invocation,
) -> Result<(), CliError> {
    let actual = plan.reviewed_digest();
    if actual == *expected {
        return Ok(());
    }
    Err(CliError::infrastructure(
        format!(
            "the plan made under the lock has reviewed plan digest {actual}, not the approved \
             {expected}; nothing was applied"
        ),
        Some(format!(
            "The configuration, the recorded state or the real objects changed after the plan \
             was reviewed. Review the new plan with `{}` and approve its digest.",
            invocation.command("plan")
        )),
        crate::cli::InfrastructureFailureKind::Failed,
    ))
}

/// A plan to apply under a held lock.
pub(super) struct Application<'application> {
    pub(super) engine: &'application mut InfrastructureEngine,
    pub(super) plan: &'application Plan,
    pub(super) lock: &'application StateLock,
    pub(super) mode: PlanMode,
    pub(super) output: &'application Output,
    pub(super) invocation: &'application Invocation,
    pub(super) interrupts: &'application Interrupts,
}

/// Apply a plan made under the lock, when it has any work.
pub(super) async fn apply_plan(application: Application<'_>) -> Result<(), CliError> {
    let Application {
        engine,
        plan,
        lock,
        mode,
        output,
        invocation,
        interrupts,
    } = application;
    interrupts.check()?;
    if !plan.has_work() {
        output.converged(&Converged {
            mode,
            plan,
            applied: None,
        });
        return Ok(());
    }
    // Replacements whose old object is gone and whose new one was not
    // created, as the engine reports them while it runs: the only source on
    // the paths that end without an `ApplyIncomplete` (an interrupt, a fatal
    // error).
    let mut reported_deleted_not_recreated: Vec<String> = Vec::new();
    let mut on_event = |event: ApplyEvent| match event {
        ApplyEvent::Started { address, action } => {
            output.progress(format!("{} {address}: applying...", action.symbol()));
        }
        ApplyEvent::Finished { address, .. } => output.progress(format!("  {address}: done")),
        ApplyEvent::Refreshed { address } => {
            output.progress(format!("  {address}: stored state refreshed"));
        }
        ApplyEvent::Failed { address, action } => {
            output.progress(format!("  {address}: {} failed", action.symbol()));
        }
        ApplyEvent::Skipped { address, action } => {
            output.progress(format!(
                "  {address}: {} skipped because a change it depends on failed",
                action.symbol()
            ));
        }
        ApplyEvent::DeletedNotRecreated { address } => {
            emit_stderr!(format!(
                "warning: {address} was deleted and NOT recreated; the next apply creates it"
            ));
            reported_deleted_not_recreated.push(address.to_string());
        }
        ApplyEvent::Warning(warning) => {
            emit_stderr!(format!(
                "warning: {}",
                super::failure::printable_text(&warning)
            ));
        }
    };
    let applied = engine
        .apply(plan, ApplyContext { lock }, &mut on_event)
        .await
        .map_err(|error| {
            super::failure::failure(&error, invocation).with_deleted_not_recreated(
                deleted_not_recreated(&error, &reported_deleted_not_recreated),
            )
        })?;
    let converged = Converged {
        mode,
        plan,
        applied: Some(applied),
    };
    // The last operation may have been in flight when the signal arrived: it
    // finished and was recorded, but the run was interrupted and says so (the
    // exit code is 130, like any interrupted run), still reporting what was
    // applied.
    if interrupts.is_requested() {
        return Err(super::interrupts::interrupted_after_completion(
            &output::applied_phrase(&converged),
            invocation,
        )
        .with_detail("result", output::converged_json(&converged)));
    }
    output.converged(&converged);
    Ok(())
}

/// Addresses of the replacements a failed apply deleted (the first half of a
/// replacement) and did not recreate: the engine's own list when the apply
/// ended incomplete, plus every one it reported while running (the only
/// source when the run was interrupted or failed fatally). Each address once.
pub(super) fn deleted_not_recreated(
    error: &InfrastructureError,
    reported: &[String],
) -> Vec<String> {
    let mut addresses: Vec<String> = match error {
        InfrastructureError::ApplyIncomplete(incomplete) => incomplete
            .deleted_not_recreated
            .iter()
            .map(ToString::to_string)
            .collect(),
        _ => Vec::new(),
    };
    for address in reported {
        if !addresses.contains(address) {
            addresses.push(address.clone());
        }
    }
    addresses
}
