//! Ephemeral resources: values that exist only while a run needs them.
//!
//! Planning validates an ephemeral resource's configuration and nothing else:
//! it is never opened, and its outputs are unknown. Apply opens it the first
//! time a consumer needs one of its outputs, renews it when its provider asked
//! to be renewed, and closes every resource it opened when the run ends,
//! whether the run succeeded, failed or was interrupted. Results are never
//! recorded: they reach a write-only argument or another ephemeral resource,
//! and nothing else.
//!
//! Renewal is checked when an output is read and between operations, not by a
//! background task, so a single operation that outlasts a lease is not renewed
//! while it runs.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::sync::OnceCell;

use crate::error::{InfrastructureError, Result};
use crate::protocol;
use crate::references::{ConfigurationReferences, OutputIdentity, SourceAddress};
use crate::state::{ManagedResource, ResourceAddress};
use crate::type_system::{self, Value};

use super::sensitivity::SensitiveProviderValue;
use super::{
    ConfigurationInput, ConfigurationPhase, DigestWriter, InfrastructureEngine,
    ReferenceValueInput, SecretUse, data_sources,
};

/// One ephemeral resource a plan may open at apply.
#[derive(Debug, Clone)]
pub struct EphemeralPlan {
    /// Provider type and declaration name; render with an `ephemeral.` prefix.
    pub address: ResourceAddress,
    /// Local provider name.
    pub provider: String,
    pub(super) configuration: Value,
    pub(super) references: ConfigurationReferences,
    pub(super) dependencies: Vec<SourceAddress>,
    pub(super) sensitive: Vec<String>,
}

impl EphemeralPlan {
    pub(super) fn digest(&self, digest: &mut DigestWriter) {
        digest.field(self.address.to_string().as_bytes());
        digest.field(self.provider.as_bytes());
        digest.value(&self.configuration);
        digest.count(self.sensitive.len());
        for name in &self.sensitive {
            digest.field(name.as_bytes());
        }
        digest.count(self.dependencies.len());
        for dependency in &self.dependencies {
            digest.field(dependency.to_string().as_bytes());
        }
        digest.count(self.references.references().len());
        for reference in self.references.references() {
            digest.reference(reference);
        }
    }
}

/// What a provider needs back to renew or close one open resource.
#[derive(Debug)]
struct Lease {
    provider: String,
    type_name: String,
    state: tokio::sync::Mutex<LeaseState>,
}

#[derive(Debug)]
struct LeaseState {
    private: Option<Vec<u8>>,
    renew_at: Option<SystemTime>,
}

#[derive(Debug)]
struct OpenEphemeral {
    lease: Arc<Lease>,
    value: Value,
}

type OpenCell = Arc<OnceCell<Arc<OpenEphemeral>>>;

/// The ephemeral resources one apply has open. Interior mutability: a run
/// reads the engine through a shared reference.
#[derive(Debug, Default)]
pub(super) struct EphemeralSession {
    plans: Mutex<BTreeMap<ResourceAddress, EphemeralPlan>>,
    cells: Mutex<BTreeMap<ResourceAddress, OpenCell>>,
    /// In the order the provider opened them.
    leases: Mutex<Vec<Arc<Lease>>>,
}

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl EphemeralSession {
    pub(super) fn begin(&self, plans: &[EphemeralPlan]) {
        *locked(&self.plans) = plans
            .iter()
            .map(|plan| (plan.address.clone(), plan.clone()))
            .collect();
        locked(&self.cells).clear();
    }

    fn plan(&self, address: &ResourceAddress) -> Option<EphemeralPlan> {
        locked(&self.plans).get(address).cloned()
    }

    fn cell(&self, address: &ResourceAddress) -> OpenCell {
        Arc::clone(locked(&self.cells).entry(address.clone()).or_default())
    }

    fn opened(&self, lease: &Arc<Lease>) {
        locked(&self.leases).push(Arc::clone(lease));
    }

    fn take_leases(&self) -> Vec<Arc<Lease>> {
        std::mem::take(&mut *locked(&self.leases))
    }

    fn leases(&self) -> Vec<Arc<Lease>> {
        locked(&self.leases).clone()
    }
}

fn timestamp(timestamp: &protocol::Timestamp) -> Option<SystemTime> {
    let seconds = u64::try_from(timestamp.seconds).ok()?;
    let nanos = u32::try_from(timestamp.nanos).ok()?;
    UNIX_EPOCH.checked_add(Duration::new(seconds, nanos))
}

type BoxedOpen<'future> =
    Pin<Box<dyn Future<Output = Result<Arc<OpenEphemeral>>> + Send + 'future>>;

/// What an open reads: the recorded rows and this run's data results.
#[derive(Clone, Copy)]
struct OpenInputs<'read> {
    rows: &'read BTreeMap<ResourceAddress, ManagedResource>,
    data_sources: &'read BTreeMap<ResourceAddress, Value>,
}

/// Inputs for resolving one apply-time reference to an ephemeral output.
pub(super) struct EphemeralRead<'read> {
    pub(super) destination: &'read ResourceAddress,
    pub(super) reference: &'read crate::references::ResourceOutputReference,
    pub(super) rows: &'read BTreeMap<ResourceAddress, ManagedResource>,
    pub(super) data_sources: &'read BTreeMap<ResourceAddress, Value>,
}

impl InfrastructureEngine {
    /// Validate one ephemeral resource's configuration while planning. It is
    /// never opened here: its secrets stay placeholders and its outputs stay
    /// unknown.
    /// Plan an ephemeral resource. Its provider must already be loaded and
    /// configured ([`InfrastructureEngine::warm_providers`]).
    pub(super) async fn plan_ephemeral(
        &self,
        input: EphemeralPlanning<'_>,
        warnings: &mut Vec<String>,
    ) -> Result<EphemeralPlan> {
        let declared = data_sources::declaration(&self.infrastructure, input.source)
            .cloned()
            .ok_or_else(|| {
                InfrastructureError::configuration(format!("{} is not declared", input.source))
            })?;
        let provider_name = declared.provider_name().to_string();
        let provider = self.loaded(&provider_name)?;
        let schema =
            data_sources::ephemeral_schema(provider, &input.source.address().resource_type)?;
        let references = input
            .graph
            .references
            .get(input.source)
            .cloned()
            .unwrap_or_default();
        let sensitive_destinations =
            self.validate_output_references(input.source.address(), &references, &schema.block)?;
        let configuration = self
            .prepare_configuration(
                ConfigurationInput {
                    consumer: input.source,
                    declaration: &declared,
                    references: &references,
                    block: &schema.block,
                    phase: ConfigurationPhase::Planning,
                    secrets: SecretUse::Placeholder,
                },
                |reference| data_sources::planned_output(input.outputs, reference),
            )
            .await?;
        let configuration = schema.block.normalize_configuration(configuration);
        let value_type = schema.block.implied_type();
        let sensitive = super::masked_attributes(&schema.block, sensitive_destinations);
        super::sensitivity::register_typed_attributes(&configuration, &sensitive, &value_type);
        self.ensure_not_stopped()?;
        let diagnostics = provider
            .client
            .validate_ephemeral_resource_configuration(
                &input.source.address().resource_type,
                type_system::to_message_pack(&configuration, &value_type)?,
            )
            .await?;
        super::check_diagnostics(
            &format!("validate {}", input.source),
            &diagnostics,
            warnings,
        )?;
        Ok(EphemeralPlan {
            address: input.source.address().clone(),
            provider: provider_name,
            configuration,
            references,
            dependencies: input.graph.dependencies_of(input.source),
            sensitive,
        })
    }

    /// The value of one ephemeral output, opening the resource if this run has
    /// not yet, and renewing it first when its provider asked for that.
    pub(super) async fn ephemeral_output(
        &self,
        input: EphemeralRead<'_>,
        warnings: &mut Vec<String>,
    ) -> Result<Value> {
        let EphemeralRead {
            destination,
            reference,
            rows,
            data_sources,
        } = input;
        let open = self
            .open_ephemeral(
                reference.source.address().clone(),
                OpenInputs { rows, data_sources },
                warnings,
            )
            .await?;
        self.renew_if_due(&open.lease).await?;
        reference
            .attribute
            .read(&open.value)?
            .cloned()
            .ok_or_else(|| {
                super::reference_error(
                    destination,
                    reference,
                    "ephemeral result lacks the attribute",
                )
            })
    }

    fn open_ephemeral<'open>(
        &'open self,
        address: ResourceAddress,
        inputs: OpenInputs<'open>,
        warnings: &'open mut Vec<String>,
    ) -> BoxedOpen<'open> {
        Box::pin(async move {
            let cell = self.ephemeral.cell(&address);
            cell.get_or_try_init(|| self.open_new_ephemeral(&address, inputs, warnings))
                .await
                .cloned()
        })
    }

    async fn open_new_ephemeral(
        &self,
        address: &ResourceAddress,
        inputs: OpenInputs<'_>,
        warnings: &mut Vec<String>,
    ) -> Result<Arc<OpenEphemeral>> {
        let plan = self.ephemeral.plan(address).ok_or_else(|| {
            InfrastructureError::configuration(format!(
                "ephemeral.{address} is not part of this plan"
            ))
        })?;
        let mut outputs = BTreeMap::new();
        for reference in plan.references.references() {
            let value = self
                .reference_output_value(
                    ReferenceValueInput {
                        destination: address,
                        reference,
                        rows: inputs.rows,
                        data_sources: inputs.data_sources,
                    },
                    warnings,
                )
                .await?;
            outputs.insert(
                OutputIdentity {
                    source: reference.source.clone(),
                    attribute: reference.attribute.clone(),
                },
                value,
            );
        }
        let provider = self.loaded(&plan.provider)?;
        let schema = data_sources::ephemeral_schema(provider, &address.resource_type)?;
        let value_type = schema.block.implied_type();
        let consumer = SourceAddress::Ephemeral(address.clone());
        let declared =
            data_sources::declaration(&self.infrastructure, &consumer).ok_or_else(|| {
                InfrastructureError::configuration("ephemeral declaration disappeared")
            })?;
        let configuration = self
            .prepare_configuration(
                ConfigurationInput {
                    consumer: &consumer,
                    declaration: declared,
                    references: &plan.references,
                    block: &schema.block,
                    phase: ConfigurationPhase::Apply,
                    secrets: SecretUse::Resolve,
                },
                |reference| {
                    outputs
                        .get(&OutputIdentity {
                            source: reference.source.clone(),
                            attribute: reference.attribute.clone(),
                        })
                        .cloned()
                        .ok_or_else(|| {
                            super::reference_error(address, reference, "was not resolved")
                        })
                },
            )
            .await?;
        let configuration = schema.block.normalize_configuration(configuration);
        super::sensitivity::register_typed_attributes(&configuration, &plan.sensitive, &value_type);
        let configuration_bytes = type_system::to_message_pack(&configuration, &value_type)?;
        self.ensure_not_stopped()?;
        let diagnostics = provider
            .client
            .validate_ephemeral_resource_configuration(
                &address.resource_type,
                configuration_bytes.clone(),
            )
            .await?;
        super::check_diagnostics(
            &format!("validate ephemeral.{address}"),
            &diagnostics,
            warnings,
        )?;
        self.ensure_not_stopped()?;
        let response = provider
            .client
            .open_ephemeral_resource(&address.resource_type, configuration_bytes)
            .await?;
        // Whatever the provider opened is closed when the run ends, even if its
        // result is then refused.
        let lease = Arc::new(Lease {
            provider: plan.provider.clone(),
            type_name: address.resource_type.clone(),
            state: tokio::sync::Mutex::new(LeaseState {
                private: response.private.clone(),
                renew_at: response.renew_at.as_ref().and_then(timestamp),
            }),
        });
        if !response_failed(&response) {
            self.ephemeral.opened(&lease);
        }
        let result_sensitive = super::masked_attributes(&schema.block, Vec::new());
        // Register returned secrets before diagnostics or errors can echo them.
        let (value, _) = super::sensitivity::sensitive_provider_value(SensitiveProviderValue {
            value: response.result.as_ref(),
            value_type: &value_type,
            sensitive: &result_sensitive,
        })
        .map_err(|error| {
            InfrastructureError::plugin(format!("open ephemeral.{address}: {error}"))
        })?;
        super::check_diagnostics(
            &format!("open ephemeral.{address}"),
            &response.diagnostics,
            warnings,
        )?;
        if response.deferred.is_some() {
            return Err(InfrastructureError::plugin(format!(
                "provider deferred ephemeral.{address}; provider-requested deferral is unsupported"
            )));
        }
        if value.is_null() || value.contains_unknown() {
            return Err(InfrastructureError::plugin(format!(
                "ephemeral.{address} returned a null or unknown result"
            )));
        }
        Ok(Arc::new(OpenEphemeral { lease, value }))
    }

    /// Renew one open resource when its provider's renewal time has come.
    async fn renew_if_due(&self, lease: &Lease) -> Result<()> {
        let mut state = lease.state.lock().await;
        let now = SystemTime::now();
        if state.renew_at.is_none_or(|renew_at| renew_at > now) {
            return Ok(());
        }
        self.ensure_not_stopped()?;
        let provider = self.loaded(&lease.provider)?;
        let response = provider
            .client
            .renew_ephemeral_resource(&lease.type_name, state.private.clone())
            .await?;
        super::check_diagnostics(
            &format!("renew ephemeral {}", lease.type_name),
            &response.diagnostics,
            &mut Vec::new(),
        )?;
        state.renew_at = response.renew_at.as_ref().and_then(timestamp);
        if response.private.is_some() {
            state.private = response.private;
        }
        Ok(())
    }

    /// Renew every open resource that is due. Run between operations.
    pub(super) async fn renew_ephemerals(&self) -> Result<()> {
        for lease in self.ephemeral.leases() {
            self.renew_if_due(&lease).await?;
        }
        Ok(())
    }

    /// Start a session for one apply.
    pub(super) fn begin_ephemerals(&self, plans: &[EphemeralPlan]) {
        self.ephemeral.begin(plans);
    }

    /// Close every resource this run opened, newest first. Returns what could
    /// not be closed; closing continues past a failure.
    pub(super) async fn close_ephemerals(&self) -> Vec<String> {
        let mut failures = Vec::new();
        for lease in self.ephemeral.take_leases().into_iter().rev() {
            let state = lease.state.lock().await;
            let closed = match self.loaded(&lease.provider) {
                Ok(provider) => {
                    provider
                        .client
                        .close_ephemeral_resource(&lease.type_name, state.private.clone())
                        .await
                }
                Err(error) => Err(error),
            };
            let outcome = closed.and_then(|diagnostics| {
                super::check_diagnostics(
                    &format!("close ephemeral {}", lease.type_name),
                    &diagnostics,
                    &mut Vec::new(),
                )
            });
            if let Err(error) = outcome {
                failures.push(error.to_string());
            }
        }
        failures
    }
}

fn response_failed(response: &protocol::OpenEphemeralResourceResponse) -> bool {
    response.diagnostics.iter().any(|diagnostic| {
        !matches!(
            protocol::Severity::try_from(diagnostic.severity),
            Ok(protocol::Severity::Warning)
        )
    })
}

pub(super) struct EphemeralPlanning<'input> {
    pub(super) source: &'input SourceAddress,
    pub(super) graph: &'input data_sources::DeclarationGraph,
    pub(super) outputs: &'input BTreeMap<SourceAddress, Value>,
}
