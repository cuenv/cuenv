//! Infrastructure as code for cuenv.
//!
//! `cuenv-infrastructure` drives unmodified Terraform provider binaries directly
//! over their gRPC plugin protocol (tfplugin5 and tfplugin6) — no Terraform
//! or OpenTofu CLI involved. Resources are declared in CUE under a
//! project's `infrastructure` block and every managed resource is stored as its own
//! record in a remote SQLite database: Turso (libSQL) or Cloudflare D1.
//!
//! State is multi-tenant: records are always keyed by the CUE module path
//! (the tenant) and the cuenv project name (the discriminator), so many
//! modules and projects can share one database safely.
//!
//! ```text
//! CUE `infrastructure` ──► InfrastructureEngine ──► ProviderClient ──gRPC──► terraform-provider-*
//!                     │
//!                     └──► StateStore (Turso or D1) ── one row per managed resource
//! ```

pub mod cancellation;
pub mod cue_imports;
pub mod cue_types;
pub mod engine;
pub mod error;
pub mod in_flight;
mod lossless_json;
pub mod object_change;
pub mod plugin;
mod protocol;
pub mod references;
pub mod registry;
pub mod schema;
pub mod secrets;
pub mod state;
pub mod tenant;
pub mod type_system;
pub mod unrecorded;
mod write_only;

pub use cancellation::{Cancellation, RecordingGuard};
pub use engine::{
    Action, ApplyContext, ApplyEvent, DataSourcePlan, EngineOptions, EngineSetup,
    InfrastructureEngine, Plan, PlanDigest, PlanMode, PlanStyle, PlanSummary, ResourceChange,
    ReviewedPlanDigest, declared_resource, render_plan, render_plan_styled, validate_configuration,
};
pub use error::{
    InfrastructureError, Result, UnrecordedFileProblem, failure_category, strip_control_characters,
    strip_control_characters_except_newlines,
};
pub use in_flight::{IN_FLIGHT_RESOURCE_TYPE, InFlightChange};
pub use state::{
    AddressingChoice, ConditionalPut, Credentials, D1Configuration, D1StateStore, HistoryEntry,
    LastWriter, LockDetails, LockIdentity, LockInformation, LockRequest, MIGRATION_FENCE_PREFIX,
    ManagedResource, ManifestEntry, MemoryStateStore, MigrationManifest, ObjectLocation,
    ObjectStateFeatures, ObjectStateStore, ObjectStoreConfiguration, ObjectTenant, RecordVersion,
    ResourceAddress, RestoreRequest, StateChange, StateLock, StateSize, StateStore,
    StateTransaction, StoredTenant, TenantImport, TenantLock, TursoConfiguration, TursoStateStore,
};
pub use tenant::{ProjectInstance, TenantKey, read_module_path};

/// The in-process fake S3 server, for tests of crates that drive the
/// object store.
#[cfg(any(test, feature = "fake-s3"))]
pub use state::object::fake;
pub use unrecorded::{
    BackendMismatch, ChangedRecord, RecoverOptions, RecoverOverrides, UnrecordedRecord,
    UnrecordedStore,
};

/// Install the process-wide rustls cryptography provider reqwest needs.
///
/// The workspace builds reqwest with `rustls-no-provider`; the CLI installs
/// `ring` at startup, and this makes library and test use safe too.
pub(crate) fn ensure_rustls_cryptography_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        // Losing an install race to another thread is fine.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    }
}
