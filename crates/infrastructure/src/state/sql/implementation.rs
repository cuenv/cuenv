//! SQLite state-store implementation shared by the SQL transports.

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;

use super::super::{
    ConditionalPut, LastWriter, LockIdentity, LockInformation, LockRequest, ManagedResource,
    RecordVersion, ResourceAddress, StateLock, TenantLock,
};
use crate::error::{InfrastructureError, Result};
use crate::tenant::{ProjectInstance, TenantKey};

/// One schema migration: the statements that move the database to `version`.
pub(in crate::state) struct Migration {
    pub(in crate::state) version: i64,
    pub(in crate::state) statements: &'static [&'static str],
}

/// Ordered schema migrations. Never edit an existing entry; append a new one.
///
/// Version 1 is the first schema anyone is meant to use. No released cuenv
/// ever wrote an earlier layout; a database holding the tables of an
/// unreleased development build is refused by name (see
/// [`UNRELEASED_LAYOUT_TABLES`]) instead of being adopted or silently
/// ignored.
pub(in crate::state) const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        statements: &[
            "CREATE TABLE cuenv_infrastructure_resources (
            module_path TEXT NOT NULL,
            project TEXT NOT NULL,
            environment TEXT NOT NULL,
            resource_type TEXT NOT NULL,
            resource_name TEXT NOT NULL,
            provider TEXT NOT NULL,
            provider_source TEXT NOT NULL,
            schema_version INTEGER NOT NULL,
            state_json TEXT NOT NULL,
            private BLOB,
            dependencies_json TEXT NOT NULL DEFAULT '[]',
            tainted INTEGER NOT NULL DEFAULT 0,
            identity_json TEXT,
            serial INTEGER NOT NULL DEFAULT 1,
            generation TEXT NOT NULL,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            PRIMARY KEY (module_path, project, environment, resource_type, resource_name)
        ) WITHOUT ROWID",
            "CREATE TABLE cuenv_infrastructure_locks (
            module_path TEXT NOT NULL,
            project TEXT NOT NULL,
            environment TEXT NOT NULL,
            lock_identifier TEXT NOT NULL,
            holder TEXT NOT NULL,
            acquired_at TEXT NOT NULL,
            PRIMARY KEY (module_path, project, environment)
        ) WITHOUT ROWID",
            "CREATE TABLE cuenv_infrastructure_owners (
            module_path TEXT NOT NULL,
            project TEXT NOT NULL,
            environment TEXT NOT NULL,
            instance TEXT NOT NULL,
            claimed_at TEXT NOT NULL,
            PRIMARY KEY (module_path, project, environment)
        ) WITHOUT ROWID",
            "CREATE TABLE cuenv_infrastructure_pending_migration (
            version INTEGER NOT NULL PRIMARY KEY,
            expires_at INTEGER NOT NULL
        )",
        ],
    },
    Migration {
        version: 2,
        statements: &[
            "ALTER TABLE cuenv_infrastructure_resources ADD COLUMN sensitive_attributes TEXT NOT NULL DEFAULT '[]'",
            // Invalidate a version-one SELECT that passed its schema check
            // before this transaction: it must never read new sensitive state
            // through its old projection, which has no sensitivity metadata.
            "ALTER TABLE cuenv_infrastructure_resources RENAME COLUMN state_json TO resource_state_json",
        ],
    },
];

/// The first schema version. It creates the lock table, so only later
/// migrations can be fenced by it.
pub(in crate::state) const INITIAL_SCHEMA_VERSION: i64 = 1;

/// Newest schema version this build knows.
pub(in crate::state) const LATEST_SCHEMA_VERSION: i64 = MIGRATIONS[MIGRATIONS.len() - 1].version;

/// Records the migrations applied. Unreleased development builds recorded
/// their (different) versions 1 to 5 in `cuenv_infrastructure_schema`; this
/// table has another name so those never collide with the versions this one
/// records, and a database that has only the old table is recognised as theirs.
pub(in crate::state) const SCHEMA_TABLE: &str = "cuenv_infrastructure_migrations";

/// The data tables version 1 creates.
const DATA_TABLES: [&str; 4] = [
    "cuenv_infrastructure_resources",
    "cuenv_infrastructure_locks",
    "cuenv_infrastructure_owners",
    "cuenv_infrastructure_pending_migration",
];

/// Names that only unreleased development builds of cuenv created: their
/// schema table, their per-environment tables, and the misspelled table
/// family of the earliest layout (matched by prefix).
const UNRELEASED_LAYOUT_TABLES: [&str; 1] = ["cuenv_infrastructure_schema"];

/// Name prefixes of the tables unreleased development builds created.
const UNRELEASED_LAYOUT_PREFIXES: [&str; 2] = [
    "cuenv_infrastructure_environment_",
    "cuenv_infrastructurestructure_",
];

/// The `environment` column of a run without `--env`. A named environment is
/// never empty ([`TenantKey::with_environment`]), so the two cannot collide.
const NO_ENVIRONMENT: &str = "";

/// The largest serial D1 can read without ambiguity after JavaScript number
/// rounding. An update must not advance beyond this value.
const MAXIMUM_SERIAL: i64 = (1_i64 << 53) - 1;

pub(in crate::state) const CREATE_SCHEMA_TABLE: &str =
    "CREATE TABLE IF NOT EXISTS cuenv_infrastructure_migrations (version INTEGER NOT NULL)";

pub(in crate::state) const SELECT_SCHEMA_VERSION: &str =
    "SELECT COALESCE(MAX(version), 0) FROM cuenv_infrastructure_migrations";

/// Every table whose name starts like one of cuenv's (`_` also matches any
/// single character, which only widens the search).
const SELECT_CUENV_TABLES: &str = "SELECT name FROM sqlite_master WHERE type = 'table' \
     AND name LIKE 'cuenv_infrastructure%' ORDER BY name";

/// Every lock of every tenant, oldest first.
pub(in crate::state) const SELECT_ALL_LOCKS: &str = "SELECT module_path, project, environment, lock_identifier, \
     holder, acquired_at FROM cuenv_infrastructure_locks \
     ORDER BY acquired_at, module_path, project, environment";

/// The key columns of one tenant's records.
pub(in crate::state) const SELECT_ADDRESSES: &str = "SELECT resource_type, resource_name \
     FROM cuenv_infrastructure_resources \
     WHERE module_path = ? AND project = ? AND environment = ? \
     ORDER BY resource_type, resource_name";

/// The migration a waiting migrator announced, when its announcement has not
/// expired. One argument: the current time in seconds since the epoch.
const SELECT_PENDING_MIGRATION: &str = "SELECT version FROM cuenv_infrastructure_pending_migration \
     WHERE expires_at > ?";

pub(in crate::state) const SELECT_RESOURCES: &str = "SELECT resource_type, resource_name, provider, provider_source, \
     schema_version, resource_state_json, private, dependencies_json, tainted, identity_json, serial, \
     generation, sensitive_attributes FROM cuenv_infrastructure_resources \
     WHERE module_path = ? AND project = ? AND environment = ? \
     ORDER BY resource_type, resource_name";

/// One record of a tenant, with the columns of [`SELECT_RESOURCES`].
const SELECT_RESOURCE: &str = "SELECT resource_type, resource_name, provider, provider_source, \
     schema_version, resource_state_json, private, dependencies_json, tainted, identity_json, serial, \
     generation, sensitive_attributes FROM cuenv_infrastructure_resources \
     WHERE module_path = ? AND project = ? AND environment = ? \
     AND resource_type = ? AND resource_name = ?";

/// Every environment of a project that holds a record, a lock or an owner
/// row (the last writer).
const SELECT_ENVIRONMENTS: &str = "SELECT environment FROM cuenv_infrastructure_resources \
     WHERE module_path = ? AND project = ? \
     UNION SELECT environment FROM cuenv_infrastructure_locks \
     WHERE module_path = ? AND project = ? \
     UNION SELECT environment FROM cuenv_infrastructure_owners \
     WHERE module_path = ? AND project = ? \
     ORDER BY environment";

const SELECT_OWNER: &str = "SELECT instance, claimed_at FROM cuenv_infrastructure_owners \
     WHERE module_path = ? AND project = ? AND environment = ?";

const SELECT_LOCK: &str = "SELECT lock_identifier, holder, acquired_at \
     FROM cuenv_infrastructure_locks \
     WHERE module_path = ? AND project = ? AND environment = ?";

/// Arguments: the tenant, then the lock identifier.
const LOCK_HELD: &str = "EXISTS (SELECT 1 FROM cuenv_infrastructure_locks \
     WHERE module_path = ? AND project = ? AND environment = ? AND lock_identifier = ?)";

const RESOURCE_KEY: &str = "module_path, project, environment, resource_type, resource_name";

const TENANT_KEY: &str = "module_path, project, environment";

/// How a backend spells the parameters it cannot bind as themselves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::state) struct Dialect {
    /// Placeholder of a blob argument ([`SqlValue::Blob`], or
    /// [`SqlValue::Null`] for no bytes).
    pub(in crate::state) blob_parameter: &'static str,
    /// Placeholder of an optional text argument ([`SqlValue::Text`] or
    /// [`SqlValue::Null`]).
    pub(in crate::state) optional_text_parameter: &'static str,
}

impl Dialect {
    /// A backend that binds blobs and nulls as themselves.
    pub(in crate::state) const NATIVE: Self = Self {
        blob_parameter: "?",
        optional_text_parameter: "?",
    };

    /// Arguments: the tenant, the address, the columns of
    /// [`RecordColumns::insert_arguments`]. Callers append a lock check and a
    /// conflict clause.
    fn insert_resource(self) -> String {
        format!(
            "INSERT INTO cuenv_infrastructure_resources \
             (module_path, project, environment, resource_type, resource_name, provider, \
             provider_source, schema_version, resource_state_json, private, dependencies_json, tainted, \
             identity_json, sensitive_attributes, serial, created_at, updated_at, generation) \
             SELECT ?, ?, ?, ?, ?, ?, ?, ?, ?, {}, ?, ?, {}, ?, 1, ?, ?, ?",
            self.blob_parameter, self.optional_text_parameter
        )
    }

    /// The columns of [`RecordColumns::update_arguments`], as assignments.
    fn update_assignments(self) -> String {
        format!(
            "provider = ?, provider_source = ?, schema_version = ?, resource_state_json = ?, \
             private = {}, dependencies_json = ?, tainted = ?, identity_json = {}, \
             sensitive_attributes = ?, serial = serial + 1, updated_at = ?",
            self.blob_parameter, self.optional_text_parameter
        )
    }
}

/// How failures worth another attempt are retried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::state) struct RetryPolicy {
    /// Retries of a [`FailureKind::Transient`] failure.
    pub(in crate::state) retries: u32,
    /// Delay before the first retry; doubled before each further retry.
    pub(in crate::state) initial_delay: Duration,
    /// How long a [`FailureKind::Busy`] database is tried again. Measured in
    /// time, not attempts: how many attempts it takes depends on how many
    /// other writers there are, and each of them finishes in moments.
    pub(in crate::state) busy_budget: Duration,
}

impl RetryPolicy {
    pub(in crate::state) const DEFAULT: Self = Self {
        retries: 3,
        initial_delay: Duration::from_millis(200),
        busy_budget: Duration::from_secs(30),
    };

    /// Delay before retry number `retry` (zero based): 200 ms, 400 ms, 800 ms.
    pub(in crate::state) fn delay(self, retry: u32) -> Duration {
        self.initial_delay
            .saturating_mul(2_u32.saturating_pow(retry))
    }
}

/// The longest wait between two attempts on a busy database.
const MAXIMUM_BUSY_DELAY: Duration = Duration::from_secs(2);

/// `delay`, less a random share of up to half of it, so that writers that
/// collided do not try again in step.
fn jittered(delay: Duration) -> Duration {
    let half = delay / 2;
    let range = u64::try_from(half.as_nanos()).unwrap_or(u64::MAX);
    let (random, _) = uuid::Uuid::new_v4().as_u64_pair();
    half + Duration::from_nanos(random % range.saturating_add(1))
}

/// The retries one operation has taken, and what its policy leaves it.
struct Retries {
    policy: RetryPolicy,
    transient: u32,
    busy: u32,
    busy_since: Option<Instant>,
}

impl Retries {
    const fn new(policy: RetryPolicy) -> Self {
        Self {
            policy,
            transient: 0,
            busy: 0,
            busy_since: None,
        }
    }

    /// Take another retry after `failure`: how long to wait before it, or
    /// `None` when none is left.
    fn after(&mut self, failure: &Failure) -> Option<Duration> {
        match failure.kind {
            FailureKind::Transient if self.transient < self.policy.retries => {
                let delay = failure.delay(self.policy, self.transient);
                self.transient += 1;
                Some(delay)
            }
            FailureKind::Busy
                if self.busy_since.get_or_insert_with(Instant::now).elapsed()
                    < self.policy.busy_budget =>
            {
                let delay = self.policy.delay(self.busy).min(MAXIMUM_BUSY_DELAY);
                self.busy = self.busy.saturating_add(1);
                Some(jittered(delay))
            }
            FailureKind::Transient
            | FailureKind::Busy
            | FailureKind::Statement
            | FailureKind::Permanent => None,
        }
    }

    /// How many attempts have been made once the retries taken so far ran.
    const fn attempts(&self) -> u32 {
        self.transient.saturating_add(self.busy).saturating_add(1)
    }
}

/// How a migration that finds locks held waits for them, while keeping new
/// locks from being taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::state) struct MigrationWait {
    /// The longest a migration waits for the locks to be released.
    pub(in crate::state) bound: Duration,
    /// How often it looks again.
    pub(in crate::state) poll_interval: Duration,
    /// How long its announcement (which holds off new locks) stands if the
    /// migrating process dies; always longer than `bound`.
    pub(in crate::state) announcement_lifetime: Duration,
}

impl MigrationWait {
    pub(in crate::state) const DEFAULT: Self = Self {
        bound: Duration::from_secs(30),
        poll_interval: Duration::from_millis(500),
        announcement_lifetime: Duration::from_secs(60),
    };
}

/// How statements reach one kind of database.
#[async_trait]
pub(in crate::state) trait SqlTransport: Send + Sync {
    /// The backend's name in messages: `Turso`, `D1`.
    const NAME: &'static str;

    /// How this backend spells blob and optional text parameters.
    const DIALECT: Dialect;

    /// Execute statements in one request, in order, without retrying.
    ///
    /// A backend may run them in one transaction; nothing here depends on
    /// a statement's effects surviving when a later one in the same request
    /// fails.
    async fn execute_once(&self, statements: &[Statement]) -> Attempted<Vec<ExecuteResult>>;

    /// Execute statements as one transaction in one request, without
    /// retrying: all of them commit, or none does.
    ///
    /// A statement the database rejects is reported as
    /// [`TransactionResult::Failed`], not as an error, so the caller can tell
    /// which failure it was.
    async fn transaction_once(&self, statements: &[Statement]) -> Attempted<TransactionResult>;

    /// The secret every message must be redacted of.
    fn secret(&self) -> Option<&str>;

    /// The failure a rejected statement is, given its message may only be
    /// quoted as `disclosure` allows.
    fn statement_failure(&self, error: &StatementError, disclosure: Disclosure) -> Failure;
}

/// A [`crate::state::StateStore`] over a SQLite database reached by `T`.
#[derive(Clone)]
pub(in crate::state) struct SqlStateStore<T> {
    pub(in crate::state) transport: T,
    pub(in crate::state) retry_policy: RetryPolicy,
    /// How a migration waits for the locks that block it.
    pub(in crate::state) migration_wait: MigrationWait,
}

impl<T: SqlTransport> SqlStateStore<T> {
    pub(in crate::state) const fn new(transport: T) -> Self {
        Self {
            transport,
            retry_policy: RetryPolicy::DEFAULT,
            migration_wait: MigrationWait::DEFAULT,
        }
    }

    /// Run `attempt` until it succeeds, fails permanently, or retries run out.
    pub(in crate::state) async fn retrying<Output, Attempt>(
        &self,
        mut attempt: impl FnMut() -> Attempt,
    ) -> Attempted<Output>
    where
        Attempt: Future<Output = Attempted<Output>>,
    {
        let mut retries = Retries::new(self.retry_policy);
        loop {
            let failure = match attempt().await {
                Ok(output) => return Ok(output),
                Err(failure) => failure,
            };
            let attempt_number = retries.attempts();
            if let Some(delay) = retries.after(&failure) {
                tracing::warn!(
                    attempt = attempt_number,
                    delay_milliseconds = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                    error = %self.redact(&failure.message),
                    "transient {} failure; retrying",
                    T::NAME
                );
                tokio::time::sleep(delay).await;
            } else if failure.is_transient() && attempt_number > 1 {
                return Err(Failure::new(
                    failure.kind,
                    format!(
                        "{} (gave up after {attempt_number} attempts)",
                        failure.message
                    ),
                ));
            } else {
                return Err(failure);
            }
        }
    }

    /// Execute statements with retries.
    pub(in crate::state) async fn pipeline(
        &self,
        statements: &[Statement],
    ) -> Result<Vec<ExecuteResult>> {
        self.retrying(move || self.transport.execute_once(statements))
            .await
            .map_err(|failure| self.error(&failure))
    }

    /// Execute one statement with retries.
    pub(in crate::state) async fn execute(&self, statement: Statement) -> Result<ExecuteResult> {
        self.pipeline(std::slice::from_ref(&statement))
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| InfrastructureError::state(format!("{} returned no result", T::NAME)))
    }

    /// Turn a failure into an error, never leaking the authentication token.
    pub(in crate::state) fn error(&self, failure: &Failure) -> InfrastructureError {
        InfrastructureError::state(self.redact(&failure.message))
    }

    pub(in crate::state) fn redact(&self, message: &str) -> String {
        match self.transport.secret() {
            Some(token) => message.replace(token, "<redacted>"),
            None => message.to_string(),
        }
    }

    /// The newest applied schema version; 0 for a database never migrated.
    /// Creates the schema table, so only the migration path calls it. Refuses
    /// first a database that holds tables of another layout.
    pub(in crate::state) async fn schema_version(&self) -> Result<i64> {
        Self::require_recorded_or_recognized(&self.cuenv_tables().await?)?;
        let results = self
            .pipeline(&[
                Statement::new(CREATE_SCHEMA_TABLE, Vec::new()),
                Statement::new(SELECT_SCHEMA_VERSION, Vec::new()),
            ])
            .await?;
        results
            .get(1)
            .and_then(|result| result.rows.first())
            .and_then(|row| row.first())
            .and_then(SqlValue::as_integer)
            .ok_or_else(|| {
                InfrastructureError::state(format!("{} returned no schema version", T::NAME))
            })
    }

    /// The tables whose names start like cuenv's, with one request.
    async fn cuenv_tables(&self) -> Result<Vec<String>> {
        Ok(self
            .execute(Statement::new(SELECT_CUENV_TABLES, Vec::new()))
            .await?
            .rows
            .iter()
            .filter_map(|row| row.first().and_then(SqlValue::as_text))
            .map(crate::error::strip_control_characters)
            .collect())
    }

    /// [`Self::require_recognized_layout`] unless the schema table is there.
    fn require_recorded_or_recognized(names: &[String]) -> Result<()> {
        if names.iter().any(|name| name == SCHEMA_TABLE) {
            Ok(())
        } else {
            Self::require_recognized_layout(names)
        }
    }

    /// Refuse a database that has no schema table of this cuenv but holds
    /// tables of another layout: those an unreleased development build wrote
    /// ([`InfrastructureError::StateUnreleasedLayout`]), or this cuenv's own
    /// table names without a record of the migration that created them
    /// ([`InfrastructureError::StateSchemaConflict`]). Neither is adopted and
    /// neither is ignored.
    fn require_recognized_layout(names: &[String]) -> Result<()> {
        match classify_layout(names) {
            Layout::Recognized => Ok(()),
            Layout::Unreleased(tables) => {
                Err(InfrastructureError::StateUnreleasedLayout { tables })
            }
            Layout::Unrecorded(tables) => Err(InfrastructureError::StateSchemaConflict {
                problem: format!(
                    "it holds tables with cuenv's names ({}) but no record of the migration \
                     that created them ({SCHEMA_TABLE}), so this cuenv did not create them; \
                     use another database or remove those tables",
                    tables.join(", ")
                ),
            }),
        }
    }

    /// The recorded schema version, read without creating or changing
    /// anything; 0 when cuenv never migrated the database.
    ///
    /// Fails closed on a schema newer than this build knows, so an older
    /// cuenv never reads or writes rows whose meaning may have changed, and
    /// on a database that holds tables of another layout.
    pub(in crate::state) async fn stored_version(&self) -> Result<i64> {
        let names = self.cuenv_tables().await?;
        if !names.iter().any(|name| name == SCHEMA_TABLE) {
            Self::require_recognized_layout(&names)?;
            return Ok(0);
        }
        let version = self
            .execute(Statement::new(SELECT_SCHEMA_VERSION, Vec::new()))
            .await?
            .rows
            .first()
            .and_then(|row| row.first())
            .and_then(SqlValue::as_integer)
            .ok_or_else(|| {
                InfrastructureError::state(format!("{} returned no schema version", T::NAME))
            })?;
        if version > LATEST_SCHEMA_VERSION {
            return Err(newer_schema(version, LATEST_SCHEMA_VERSION));
        }
        Ok(version)
    }

    /// Refuse unless the recorded schema is exactly the one this build
    /// writes: [`InfrastructureError::StateSchemaNewer`] for a newer one,
    /// a state error asking for a migration for an older or missing one.
    async fn require_current_schema(&self) -> Result<()> {
        let version = self.stored_version().await?;
        Self::require_schema_version(version)
    }

    fn require_schema_version(version: i64) -> Result<()> {
        if version == LATEST_SCHEMA_VERSION {
            Ok(())
        } else {
            Err(InfrastructureError::state(format!(
                "{} state schema is at version {version} but this cuenv writes version \
                 {LATEST_SCHEMA_VERSION}; migrate the state store before reading resources or taking the lock",
                T::NAME
            )))
        }
    }

    /// Read one record of the tenant, with retries.
    pub(in crate::state) async fn read_resource(
        &self,
        tenant: &TenantKey,
        address: &ResourceAddress,
    ) -> Result<Option<ManagedResource>> {
        let mut arguments = tenant_arguments(tenant);
        arguments.push(SqlValue::text(&address.resource_type));
        arguments.push(SqlValue::text(&address.name));
        self.execute(Statement::new(SELECT_RESOURCE, arguments))
            .await?
            .rows
            .first()
            .map(|row| row_to_resource(row))
            .transpose()
    }

    /// Read the tenant's last writer (the owner table's row), with retries.
    async fn read_writer(&self, tenant: &TenantKey) -> Result<Option<LastWriter>> {
        let result = self
            .execute(Statement::new(SELECT_OWNER, tenant_arguments(tenant)))
            .await?;
        Ok(result.rows.first().map(|row| {
            let field = |index: usize| {
                row.get(index)
                    .and_then(SqlValue::as_text)
                    .unwrap_or("unknown")
            };
            LastWriter {
                instance: ProjectInstance::from_stored(field(0)),
                recorded_at: crate::error::strip_control_characters(field(1)),
            }
        }))
    }

    /// Whether `lock` is still the tenant's lock.
    async fn holds(&self, tenant: &TenantKey, lock: &StateLock) -> Result<bool> {
        Ok(self.read_lock(tenant).await?.is_some_and(|information| {
            information.identifier() == Some(lock.lock_identifier.as_str())
        }))
    }

    /// Bring the database up to `migrations`, applying each newer step in
    /// its own transaction.
    pub(in crate::state) async fn migrate_to(&self, migrations: &[Migration]) -> Result<()> {
        let supported = migrations.last().map_or(0, |migration| migration.version);
        let current = self.schema_version().await?;
        if current > supported {
            return Err(newer_schema(current, supported));
        }
        for migration in migrations
            .iter()
            .filter(|migration| migration.version > current)
        {
            match self.apply_waiting(migration).await? {
                MigrationOutcome::Applied => {
                    tracing::info!(
                        version = migration.version,
                        "applied state schema migration"
                    );
                }
                MigrationOutcome::LockHeld => {
                    // Name the locks, so the one a dead run left behind can
                    // be found and released; the list is only a courtesy.
                    let locks = self.locks().await.unwrap_or_default();
                    return Err(InfrastructureError::StateMigrationBlocked {
                        version: migration.version,
                        locks,
                    });
                }
                MigrationOutcome::AlreadyApplied => {
                    // Another process applied this migration first; its
                    // transaction also recorded the version.
                    let recorded = self.schema_version().await?;
                    if recorded < migration.version {
                        return Err(InfrastructureError::StateSchemaConflict {
                            problem: format!(
                                "migration {} found its tables already present, but the \
                                 recorded schema version is {recorded}; the database holds \
                                 tables this cuenv did not create at this version",
                                migration.version
                            ),
                        });
                    }
                    tracing::debug!(
                        version = migration.version,
                        "state schema migration applied concurrently by another process"
                    );
                }
            }
        }
        Ok(())
    }

    /// Apply one migration, waiting a bounded time for the locks that block
    /// it. While it waits, its announcement keeps new locks from being taken
    /// ([`InfrastructureError::StateMigrationPending`]), so a steady stream of
    /// short runs cannot starve it; the announcement expires by itself should
    /// this process die.
    async fn apply_waiting(&self, migration: &Migration) -> Result<MigrationOutcome> {
        let first = self.apply_migration(migration).await?;
        let wait = self.migration_wait;
        if first != MigrationOutcome::LockHeld || wait.bound.is_zero() {
            return Ok(first);
        }
        self.announce_migration(migration.version, wait).await?;
        let deadline = tokio::time::Instant::now() + wait.bound;
        let outcome = loop {
            tokio::time::sleep(wait.poll_interval).await;
            match self.apply_migration(migration).await {
                Ok(MigrationOutcome::LockHeld) if tokio::time::Instant::now() < deadline => {}
                other => break other,
            }
        };
        if let Err(error) = self.withdraw_announcement(migration.version).await {
            tracing::warn!(%error, "could not withdraw the migration announcement; it expires by itself");
        }
        outcome
    }

    /// Announce that a migration to `version` waits for the locks to drain.
    pub(super) async fn announce_migration(&self, version: i64, wait: MigrationWait) -> Result<()> {
        let expires_at = unix_seconds_from_now(wait.announcement_lifetime);
        // One atomic statement on both transports: a Turso pipeline does not
        // make DELETE/INSERT atomic. A concurrent waiter may already have
        // announced this version, or completed it since we observed a lock.
        self.execute(Statement::new(
            format!(
                "INSERT INTO cuenv_infrastructure_pending_migration (version, expires_at) \
                 SELECT {version}, {expires_at} \
                 WHERE ({SELECT_SCHEMA_VERSION}) < {version} \
                 ON CONFLICT (version) DO UPDATE SET \
                 expires_at = MAX(expires_at, excluded.expires_at)"
            ),
            Vec::new(),
        ))
        .await
        .map(|_| ())
    }

    async fn withdraw_announcement(&self, version: i64) -> Result<()> {
        self.execute(Statement::new(
            "DELETE FROM cuenv_infrastructure_pending_migration WHERE version = ?",
            vec![SqlValue::integer(version)],
        ))
        .await
        .map(|_| ())
    }

    /// The version of the migration waiting to run, when one announced itself
    /// and has not expired.
    async fn pending_migration(&self) -> Result<Option<i64>> {
        Ok(self
            .execute(Statement::new(
                SELECT_PENDING_MIGRATION,
                vec![SqlValue::integer(unix_seconds_from_now(Duration::ZERO))],
            ))
            .await?
            .rows
            .first()
            .and_then(|row| row.first())
            .and_then(SqlValue::as_integer))
    }

    /// Apply one migration and record its version, atomically.
    ///
    /// A migration after the first first checks, inside the transaction,
    /// that no lock row exists ([`MigrationTransaction`]), and reports
    /// [`MigrationOutcome::LockHeld`] without changing anything otherwise.
    /// It returns [`MigrationOutcome::AlreadyApplied`] when another process
    /// applied the same migration concurrently.
    async fn apply_migration(&self, migration: &Migration) -> Result<MigrationOutcome> {
        let transaction = MigrationTransaction::of(migration);
        let transaction = &transaction;
        self.retrying(move || async move {
            let result = self
                .transport
                .transaction_once(&transaction.statements)
                .await?;
            migration_outcome(&result, transaction)
                .map_err(|error| self.transport.statement_failure(&error, Disclosure::Full))
        })
        .await
        .map_err(|failure| self.error(&failure))
    }

    /// Read the tenant's lock row, with retries.
    async fn read_lock(&self, tenant: &TenantKey) -> Result<Option<LockInformation>> {
        let result = self
            .execute(Statement::new(SELECT_LOCK, tenant_arguments(tenant)))
            .await?;
        Ok(result.rows.first().map(|row| {
            // Anyone with the token can write these; they are displayed.
            let field = |index: usize| {
                crate::error::strip_control_characters(
                    row.get(index)
                        .and_then(SqlValue::as_text)
                        .unwrap_or("unknown"),
                )
            };
            LockInformation {
                identity: LockIdentity::Ordinary {
                    identifier: field(0),
                },
                holder: field(1),
                acquired_at: field(2),
            }
        }))
    }

    // -----------------------------------------------------------------------
    // The state store operations; see `crate::state::StateStore`.
    // -----------------------------------------------------------------------

    pub(in crate::state) async fn migrate(&self) -> Result<()> {
        self.migrate_to(MIGRATIONS).await
    }

    pub(in crate::state) async fn list(&self, tenant: &TenantKey) -> Result<Vec<ManagedResource>> {
        let version = self.stored_version().await?;
        if version == 0 {
            // Never migrated: nothing has been recorded yet.
            return Ok(Vec::new());
        }
        // Never read a pre-sensitivity projection: a concurrent migration and
        // subsequent write could otherwise make sensitive state look public.
        Self::require_schema_version(version)?;
        let result = self
            .execute(Statement::new(SELECT_RESOURCES, tenant_arguments(tenant)))
            .await?;
        result.rows.iter().map(|row| row_to_resource(row)).collect()
    }

    pub(in crate::state) async fn put(
        &self,
        tenant: &TenantKey,
        lock: &StateLock,
        resource: &ManagedResource,
    ) -> Result<()> {
        // A conditional write gives retries an insertion identity and expected
        // version, so a lost response cannot advance the serial twice.
        let existing = self.read_resource(tenant, &resource.address).await?;
        let expected = RecordVersion::of(existing.as_ref());
        let mut desired = resource.clone();
        desired.generation = existing
            .as_ref()
            .map_or_else(uuid::Uuid::new_v4, |record| record.generation);
        self.put_if_unchanged(
            tenant,
            lock,
            &ConditionalPut {
                resource: &desired,
                expected,
            },
        )
        .await
    }

    pub(in crate::state) async fn put_if_unchanged(
        &self,
        tenant: &TenantKey,
        lock: &StateLock,
        put: &ConditionalPut<'_>,
    ) -> Result<()> {
        let resource = put.resource;
        let mut columns = RecordColumns::of(resource)?;
        if !resource.generation.is_nil() {
            columns.insertion_generation = resource.generation;
        }
        let statement = match put.expected {
            RecordVersion::Absent => {
                let mut arguments = columns.insert_arguments(tenant, resource);
                arguments.extend(lock_arguments(tenant, lock));
                Statement::carrying_state(
                    format!(
                        "{} WHERE {LOCK_HELD} ON CONFLICT ({RESOURCE_KEY}) DO NOTHING",
                        T::DIALECT.insert_resource()
                    ),
                    arguments,
                )
            }
            RecordVersion::Generation { generation, serial } => {
                let mut arguments = columns.update_arguments(resource);
                arguments.extend(tenant_arguments(tenant));
                arguments.push(SqlValue::text(&resource.address.resource_type));
                arguments.push(SqlValue::text(&resource.address.name));
                arguments.push(SqlValue::integer(serial));
                arguments.push(SqlValue::text(&generation.to_string()));
                arguments.extend(lock_arguments(tenant, lock));
                Statement::carrying_state(
                    format!(
                        "UPDATE cuenv_infrastructure_resources SET {} \
                         WHERE module_path = ? AND project = ? AND environment = ? \
                         AND resource_type = ? AND resource_name = ? AND serial = ? \
                         AND generation = ? AND serial < {MAXIMUM_SERIAL} AND {LOCK_HELD}",
                        T::DIALECT.update_assignments()
                    ),
                    arguments,
                )
            }
        };
        if self.execute(statement).await?.affected_row_count > 0 {
            return Ok(());
        }
        if !self.holds(tenant, lock).await? {
            return Err(lock_lost(tenant, lock));
        }
        let current = self.read_resource(tenant, &resource.address).await?;
        let found = RecordVersion::of(current.as_ref());
        // A retried attempt finds the write of an earlier attempt whose
        // response was lost: that is this write, already done.
        if current
            .as_ref()
            .is_some_and(|current| put.is_recorded(current))
        {
            return Ok(());
        }
        if found == put.expected
            && current
                .as_ref()
                .is_some_and(|current| current.serial >= MAXIMUM_SERIAL)
        {
            return Err(InfrastructureError::state(format!(
                "the state record {} has exhausted its safely representable serial",
                crate::error::strip_control_characters(&resource.address.to_string())
            )));
        }
        Err(InfrastructureError::StateChanged {
            address: resource.address.to_string(),
            expected: put.expected.to_string(),
            found: found.to_string(),
            file: None,
        })
    }

    pub(in crate::state) async fn delete(
        &self,
        tenant: &TenantKey,
        lock: &StateLock,
        address: &ResourceAddress,
    ) -> Result<()> {
        let mut arguments = tenant_arguments(tenant);
        arguments.push(SqlValue::text(&address.resource_type));
        arguments.push(SqlValue::text(&address.name));
        arguments.extend(lock_arguments(tenant, lock));
        let deleted = self
            .execute(Statement::new(
                format!(
                    "DELETE FROM cuenv_infrastructure_resources \
                     WHERE module_path = ? AND project = ? AND environment = ? \
                     AND resource_type = ? AND resource_name = ? AND {LOCK_HELD}"
                ),
                arguments,
            ))
            .await?;
        // Nothing deleted means the row was already gone (possibly by an
        // earlier attempt of this same call) or the lock was lost; only the
        // second is an error.
        if deleted.affected_row_count == 0 && !self.holds(tenant, lock).await? {
            return Err(lock_lost(tenant, lock));
        }
        Ok(())
    }

    pub(in crate::state) async fn acquire_lock(
        &self,
        tenant: &TenantKey,
        request: &LockRequest<'_>,
    ) -> Result<StateLock> {
        let lock = self.acquire_lock_row(tenant, request).await?;
        if let Some(instance) = request.instance
            && let Err(error) = self.record_writer(tenant, &lock, instance).await
        {
            // A lock whose last writer could not be recorded is released
            // again: the caller sees a failed acquisition, never a lock it
            // does not know it holds.
            if let Err(release) = self.unlock(tenant, &lock).await {
                return Err(InfrastructureError::state(format!(
                    "{error}; the state lock for {tenant} was acquired as {} and could not be \
                     released ({release}); release that lock by its identifier",
                    lock.lock_identifier
                )));
            }
            return Err(error);
        }
        Ok(lock)
    }

    /// Insert the lock row; see [`Self::acquire_lock`].
    async fn acquire_lock_row(
        &self,
        tenant: &TenantKey,
        request: &LockRequest<'_>,
    ) -> Result<StateLock> {
        request.lock.validate()?;
        let holder = request.holder;
        // Every write needs the lock, so this is where writes fail closed on
        // a schema this build has not migrated to.
        self.require_current_schema().await?;
        let lock_identifier = request.lock.lock_identifier.clone();
        let mut arguments = tenant_arguments(tenant);
        arguments.push(SqlValue::text(&lock_identifier));
        arguments.push(SqlValue::text(holder));
        arguments.push(SqlValue::text(&now()));
        arguments.push(SqlValue::integer(unix_seconds_from_now(Duration::ZERO)));
        // The lock row is inserted only while the schema is still the one
        // checked above, in the same statement. A migration (which refuses
        // while any lock row exists) that commits between the check and the
        // insert therefore cannot be followed by a lock, and writes, of a
        // client that does not know the new shape. A migration waiting for
        // the locks to drain announces itself, and no new lock is taken
        // until it is done.
        let insert = Statement::new(
            format!(
                "INSERT INTO cuenv_infrastructure_locks \
                 ({TENANT_KEY}, lock_identifier, holder, acquired_at) \
                 SELECT ?, ?, ?, ?, ?, ? \
                 WHERE ({SELECT_SCHEMA_VERSION}) = {LATEST_SCHEMA_VERSION} \
                 AND NOT EXISTS (SELECT 1 FROM cuenv_infrastructure_pending_migration \
                                 WHERE expires_at > ?) \
                 ON CONFLICT ({TENANT_KEY}) DO NOTHING"
            ),
            arguments,
        );
        let ours = |information: &LockInformation| {
            information.identifier() == Some(lock_identifier.as_str())
        };
        let acquired = || StateLock {
            lock_identifier: lock_identifier.clone(),
        };

        let mut retries = Retries::new(self.retry_policy);
        let mut changed_hands = 0;
        loop {
            match self
                .transport
                .execute_once(std::slice::from_ref(&insert))
                .await
            {
                Ok(results)
                    if results
                        .first()
                        .is_some_and(|result| result.affected_row_count == 1) =>
                {
                    return Ok(acquired());
                }
                Ok(_) => match self.read_lock(tenant).await? {
                    // An earlier attempt whose response was lost did commit.
                    Some(information) if ours(&information) => return Ok(acquired()),
                    Some(information) => {
                        return Err(locked(tenant, information));
                    }
                    // No lock row: either the schema moved under the insert's
                    // guard (refuse), a migration is waiting for the locks to
                    // drain (refuse, the caller runs again shortly), or the
                    // lock was released between the insert and the read
                    // (try again).
                    None => {
                        self.require_current_schema().await?;
                        if let Some(version) = self.pending_migration().await? {
                            return Err(InfrastructureError::StateMigrationPending { version });
                        }
                        if changed_hands < self.retry_policy.retries {
                            changed_hands += 1;
                            continue;
                        }
                        return Err(InfrastructureError::state(format!(
                            "could not acquire the state lock for {tenant}: it kept changing hands"
                        )));
                    }
                },
                Err(failure) if failure.is_transient() => {
                    let attempt_number = retries.attempts();
                    let retry = retries.after(&failure);
                    // The insert may have committed even though the response
                    // was lost; check before retrying or failing.
                    match (self.read_lock(tenant).await, retry) {
                        (Ok(Some(information)), _) if ours(&information) => return Ok(acquired()),
                        (Ok(Some(information)), _) => {
                            return Err(locked(tenant, information));
                        }
                        (Ok(None) | Err(_), Some(delay)) => {
                            tracing::warn!(
                                attempt = attempt_number,
                                error = %self.redact(&failure.message),
                                "transient {} failure acquiring the state lock; retrying",
                                T::NAME
                            );
                            tokio::time::sleep(delay).await;
                        }
                        (Ok(None), None) => return Err(self.error(&failure)),
                        (Err(read_error), None) => {
                            return Err(InfrastructureError::state(format!(
                                "{}; the state lock for {tenant} may have been acquired as \
                                 {lock_identifier} (checking failed: {read_error}); if so, \
                                 release that lock by its identifier",
                                self.redact(&failure.message)
                            )));
                        }
                    }
                }
                Err(failure) => return Err(self.error(&failure)),
            }
        }
    }

    pub(in crate::state) async fn unlock(
        &self,
        tenant: &TenantKey,
        lock: &StateLock,
    ) -> Result<bool> {
        self.delete_lock(Statement::new(
            "DELETE FROM cuenv_infrastructure_locks \
             WHERE module_path = ? AND project = ? AND environment = ? AND lock_identifier = ?",
            lock_arguments(tenant, lock),
        ))
        .await
    }

    /// Run a DELETE of one lock row: whether it removed the row.
    ///
    /// An attempt that fails in transit may still have committed. A retry
    /// of it then deletes nothing, and "nothing to delete" would claim the
    /// lock was already gone when this call removed it. So a DELETE that
    /// removes nothing after a transient failure is an error, never
    /// `Ok(false)`. A busy database ran nothing, so retries after
    /// [`FailureKind::Busy`] keep their answer. Checked by
    /// `specs/quint/sql_state_store.qnt` (`unlockReportsTruth`).
    async fn delete_lock(&self, statement: Statement) -> Result<bool> {
        let failed_in_transit = AtomicBool::new(false);
        let statements = [statement];
        let (failed_in_transit, statements) = (&failed_in_transit, &statements);
        let deleted = self
            .retrying(|| async move {
                let outcome = self.transport.execute_once(statements).await;
                if matches!(&outcome, Err(failure) if failure.kind == FailureKind::Transient) {
                    failed_in_transit.store(true, Ordering::Relaxed);
                }
                outcome
            })
            .await
            .map_err(|failure| self.error(&failure))?;
        let removed = deleted
            .first()
            .ok_or_else(|| InfrastructureError::state(format!("{} returned no result", T::NAME)))?
            .affected_row_count
            > 0;
        if !removed && failed_in_transit.load(Ordering::Relaxed) {
            return Err(InfrastructureError::state(format!(
                "the {} lock release could not be confirmed: an attempt failed in transit and \
                 may have released the lock before a retry found it gone",
                T::NAME
            )));
        }
        Ok(removed)
    }

    pub(in crate::state) async fn current_lock(
        &self,
        tenant: &TenantKey,
    ) -> Result<Option<LockInformation>> {
        if self.stored_version().await? == 0 {
            // Never migrated: nobody can have taken the lock.
            return Ok(None);
        }
        self.read_lock(tenant).await
    }

    pub(in crate::state) async fn locks(&self) -> Result<Vec<TenantLock>> {
        if self.stored_version().await? == 0 {
            // Never migrated: nobody can have taken a lock.
            return Ok(Vec::new());
        }
        let result = self
            .execute(Statement::new(SELECT_ALL_LOCKS, Vec::new()))
            .await?;
        Ok(result
            .rows
            .iter()
            .map(|row| row_to_tenant_lock(row))
            .collect())
    }

    pub(in crate::state) async fn environments(
        &self,
        module_path: &str,
        project: &str,
    ) -> Result<Vec<Option<String>>> {
        if self.stored_version().await? == 0 {
            return Ok(Vec::new());
        }
        let result = self
            .execute(Statement::new(
                SELECT_ENVIRONMENTS,
                [module_path, project]
                    .repeat(3)
                    .into_iter()
                    .map(SqlValue::text)
                    .collect(),
            ))
            .await?;
        result
            .rows
            .iter()
            .map(|row| {
                let environment = row.first().and_then(SqlValue::as_text).ok_or_else(|| {
                    InfrastructureError::state(
                        "the state database contains an unreadable environment identity",
                    )
                })?;
                if environment == NO_ENVIRONMENT {
                    return Ok(None);
                }
                TenantKey::with_environment(module_path, project, environment).map_err(|_| {
                    InfrastructureError::state(
                        "the state database contains an invalid environment identity",
                    )
                })?;
                Ok(Some(environment.to_string()))
            })
            .collect()
    }

    pub(in crate::state) async fn addresses(
        &self,
        tenant: &TenantKey,
    ) -> Result<Vec<ResourceAddress>> {
        if self.stored_version().await? == 0 {
            return Ok(Vec::new());
        }
        let result = self
            .execute(Statement::new(SELECT_ADDRESSES, tenant_arguments(tenant)))
            .await?;
        result
            .rows
            .iter()
            .map(|row| {
                let text = |index: usize| row.get(index).and_then(SqlValue::as_text);
                match (text(0), text(1)) {
                    (Some(resource_type), Some(name)) => {
                        Ok(ResourceAddress::new(resource_type, name))
                    }
                    _ => Err(InfrastructureError::UndecodableRecord {
                        address: UNREADABLE_ADDRESS.to_string(),
                        problem: "the resource_type or resource_name column is missing or not \
                                  text"
                            .to_string(),
                    }),
                }
            })
            .collect()
    }

    pub(in crate::state) async fn force_unlock(
        &self,
        tenant: &TenantKey,
        lock_identifier: &str,
    ) -> Result<bool> {
        if self.stored_version().await? == 0 {
            return Ok(false);
        }
        let mut arguments = tenant_arguments(tenant);
        arguments.push(SqlValue::text(lock_identifier));
        self.delete_lock(Statement::new(
            "DELETE FROM cuenv_infrastructure_locks \
             WHERE module_path = ? AND project = ? AND environment = ? \
             AND lock_identifier = ?",
            arguments,
        ))
        .await
    }

    pub(in crate::state) async fn last_writer(
        &self,
        tenant: &TenantKey,
    ) -> Result<Option<LastWriter>> {
        if self.stored_version().await? == 0 {
            // Never migrated: no writer can be recorded.
            return Ok(None);
        }
        self.read_writer(tenant).await
    }

    /// Record `instance` as the tenant's last writer, fenced by `lock`: a
    /// writer whose lock was taken away cannot record itself.
    pub(in crate::state) async fn record_writer(
        &self,
        tenant: &TenantKey,
        lock: &StateLock,
        instance: &ProjectInstance,
    ) -> Result<()> {
        let mut arguments = tenant_arguments(tenant);
        arguments.push(SqlValue::text(instance.as_str()));
        arguments.push(SqlValue::text(&now()));
        arguments.extend(lock_arguments(tenant, lock));
        let written = self
            .execute(Statement::new(
                format!(
                    "INSERT INTO cuenv_infrastructure_owners ({TENANT_KEY}, instance, claimed_at) \
                     SELECT ?, ?, ?, ?, ? WHERE {LOCK_HELD} ON CONFLICT ({TENANT_KEY}) \
                     DO UPDATE SET instance = excluded.instance, claimed_at = excluded.claimed_at"
                ),
                arguments,
            ))
            .await?;
        if written.affected_row_count == 0 && !self.holds(tenant, lock).await? {
            return Err(lock_lost(tenant, lock));
        }
        Ok(())
    }
}

/// Implement [`crate::state::StateStore`] for a store type whose `inner`
/// field is a [`SqlStateStore`], with its own recovery identity.
macro_rules! sql_state_store {
    ($store:ty) => {
        #[async_trait::async_trait]
        impl crate::state::StateStore for $store {
            fn recovery_identity(&self) -> Option<String> {
                Some(self.backend_identity())
            }

            fn legacy_migration_source(&self) -> Option<crate::state::LegacyMigrationSource> {
                self.legacy_source()
            }

            async fn read_legacy_migration_snapshot(
                &self,
                access: &crate::state::LegacyMigrationAccess<'_>,
            ) -> crate::error::Result<crate::state::LegacyMigrationSnapshotRead> {
                crate::state::sql::legacy_migration::snapshot(&self.inner, access).await
            }

            async fn check_legacy_migration_copy(
                &self,
                request: &crate::state::LegacyMigrationCopy<'_>,
            ) -> crate::error::Result<crate::state::MigrationMutation> {
                crate::state::sql::legacy_migration::check(&self.inner, request).await
            }

            async fn replace_legacy_migration_record(
                &self,
                request: &crate::state::LegacyMigrationRecordRequest<'_>,
            ) -> crate::error::Result<crate::state::MigrationMutation> {
                crate::state::sql::legacy_migration::replace(&self.inner, request).await
            }

            async fn delete_legacy_migration_record(
                &self,
                request: &crate::state::LegacyMigrationDeleteRequest<'_>,
            ) -> crate::error::Result<crate::state::MigrationMutation> {
                crate::state::sql::legacy_migration::delete(&self.inner, request).await
            }

            async fn set_legacy_migration_writer(
                &self,
                request: &crate::state::LegacyMigrationWriterRequest<'_>,
            ) -> crate::error::Result<crate::state::MigrationMutation> {
                crate::state::sql::legacy_migration::set_writer(&self.inner, request).await
            }

            #[tracing::instrument(skip_all)]
            async fn migrate(&self) -> crate::error::Result<()> {
                self.inner.migrate().await
            }

            #[tracing::instrument(skip_all, fields(tenant = %tenant))]
            async fn list(
                &self,
                tenant: &crate::tenant::TenantKey,
            ) -> crate::error::Result<Vec<crate::state::ManagedResource>> {
                self.inner.list(tenant).await
            }

            #[tracing::instrument(skip_all, fields(tenant = %tenant, address = %resource.address))]
            async fn put(
                &self,
                tenant: &crate::tenant::TenantKey,
                lock: &crate::state::StateLock,
                resource: &crate::state::ManagedResource,
            ) -> crate::error::Result<()> {
                self.inner.put(tenant, lock, resource).await
            }

            #[tracing::instrument(
                skip_all,
                fields(tenant = %tenant, address = %put.resource.address, expected = %put.expected)
            )]
            async fn put_if_unchanged(
                &self,
                tenant: &crate::tenant::TenantKey,
                lock: &crate::state::StateLock,
                put: &crate::state::ConditionalPut<'_>,
            ) -> crate::error::Result<()> {
                self.inner.put_if_unchanged(tenant, lock, put).await
            }

            #[tracing::instrument(skip_all, fields(tenant = %tenant, address = %address))]
            async fn delete(
                &self,
                tenant: &crate::tenant::TenantKey,
                lock: &crate::state::StateLock,
                address: &crate::state::ResourceAddress,
            ) -> crate::error::Result<()> {
                self.inner.delete(tenant, lock, address).await
            }

            #[tracing::instrument(
                skip_all,
                fields(
                    tenant = %tenant,
                    holder = %request.holder
                )
            )]
            async fn acquire_lock(
                &self,
                tenant: &crate::tenant::TenantKey,
                request: &crate::state::LockRequest<'_>,
            ) -> crate::error::Result<crate::state::StateLock> {
                self.inner.acquire_lock(tenant, request).await
            }

            #[tracing::instrument(skip_all, fields(tenant = %tenant))]
            async fn unlock(
                &self,
                tenant: &crate::tenant::TenantKey,
                lock: &crate::state::StateLock,
            ) -> crate::error::Result<bool> {
                self.inner.unlock(tenant, lock).await
            }

            #[tracing::instrument(skip_all, fields(tenant = %tenant))]
            async fn current_lock(
                &self,
                tenant: &crate::tenant::TenantKey,
            ) -> crate::error::Result<Option<crate::state::LockInformation>> {
                self.inner.current_lock(tenant).await
            }

            #[tracing::instrument(skip_all)]
            async fn locks(&self) -> crate::error::Result<Vec<crate::state::TenantLock>> {
                self.inner.locks().await
            }

            #[tracing::instrument(skip_all, fields(tenant = %tenant))]
            async fn addresses(
                &self,
                tenant: &crate::tenant::TenantKey,
            ) -> crate::error::Result<Vec<crate::state::ResourceAddress>> {
                self.inner.addresses(tenant).await
            }

            #[tracing::instrument(skip_all, fields(tenant = %tenant))]
            async fn force_unlock(
                &self,
                tenant: &crate::tenant::TenantKey,
                lock_identifier: &str,
            ) -> crate::error::Result<bool> {
                self.inner.force_unlock(tenant, lock_identifier).await
            }

            #[tracing::instrument(skip_all)]
            async fn environments(
                &self,
                module_path: &str,
                project: &str,
            ) -> crate::error::Result<Vec<Option<String>>> {
                self.inner.environments(module_path, project).await
            }

            #[tracing::instrument(skip_all, fields(tenant = %tenant))]
            async fn last_writer(
                &self,
                tenant: &crate::tenant::TenantKey,
            ) -> crate::error::Result<Option<crate::state::LastWriter>> {
                self.inner.last_writer(tenant).await
            }
        }
    };
}

pub(in crate::state) use sql_state_store;

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

/// The tenant's key columns: module, project, environment (empty without
/// `--env`).
pub(in crate::state) fn tenant_arguments(tenant: &TenantKey) -> Vec<SqlValue> {
    vec![
        SqlValue::text(tenant.module_path()),
        SqlValue::text(tenant.project()),
        SqlValue::text(tenant.environment().unwrap_or(NO_ENVIRONMENT)),
    ]
}

fn lock_arguments(tenant: &TenantKey, lock: &StateLock) -> Vec<SqlValue> {
    let mut arguments = tenant_arguments(tenant);
    arguments.push(SqlValue::text(&lock.lock_identifier));
    arguments
}

/// A record's serialized columns.
struct RecordColumns {
    resource_state_json: String,
    dependencies_json: String,
    sensitive_attributes: String,
    identity_json: Option<String>,
    timestamp: String,
    insertion_generation: uuid::Uuid,
}

impl RecordColumns {
    /// Serialize `resource`'s JSON columns. Errors name the column and the
    /// failure's category, never a value.
    fn of(resource: &ManagedResource) -> Result<Self> {
        if resource.schema_version.unsigned_abs() >= (1_u64 << 53) {
            return Err(InfrastructureError::state(
                "the resource schema version is not safely representable",
            ));
        }
        let failed = |column: &str, error: &serde_json::Error| {
            InfrastructureError::state(format!(
                "cannot serialize the {column} of {} ({})",
                resource.address,
                crate::error::json_error_category(error)
            ))
        };
        Ok(Self {
            resource_state_json: serde_json::to_string(&resource.state)
                .map_err(|error| failed("state", &error))?,
            dependencies_json: serde_json::to_string(&resource.dependencies)
                .map_err(|error| failed("dependencies", &error))?,
            sensitive_attributes: serde_json::to_string(&resource.sensitive_attributes)
                .map_err(|error| failed("sensitive_attributes", &error))?,
            identity_json: resource
                .identity
                .as_ref()
                .map(serde_json::to_string)
                .transpose()
                .map_err(|error| failed("identity", &error))?,
            timestamp: now(),
            insertion_generation: uuid::Uuid::new_v4(),
        })
    }

    /// Arguments of [`Dialect::insert_resource`].
    fn insert_arguments(&self, tenant: &TenantKey, resource: &ManagedResource) -> Vec<SqlValue> {
        let mut arguments = tenant_arguments(tenant);
        arguments.push(SqlValue::text(&resource.address.resource_type));
        arguments.push(SqlValue::text(&resource.address.name));
        arguments.extend(self.update_arguments(resource));
        arguments.push(SqlValue::text(&self.timestamp));
        arguments.push(SqlValue::text(&self.insertion_generation.to_string()));
        arguments
    }

    /// Provider through `sensitive_attributes`, then the update timestamp: the
    /// arguments of [`Dialect::update_assignments`].
    fn update_arguments(&self, resource: &ManagedResource) -> Vec<SqlValue> {
        vec![
            SqlValue::text(&resource.provider),
            SqlValue::text(&resource.provider_source),
            SqlValue::integer(resource.schema_version),
            SqlValue::text(&self.resource_state_json),
            SqlValue::blob(&resource.private),
            SqlValue::text(&self.dependencies_json),
            SqlValue::integer(i64::from(resource.tainted)),
            SqlValue::optional_text(self.identity_json.as_deref()),
            SqlValue::text(&self.sensitive_attributes),
            SqlValue::text(&self.timestamp),
        ]
    }
}

fn newer_schema(found: i64, supported: i64) -> InfrastructureError {
    InfrastructureError::StateSchemaNewer { found, supported }
}

fn locked(tenant: &TenantKey, information: LockInformation) -> InfrastructureError {
    InfrastructureError::Locked {
        tenant: tenant.to_string(),
        lock: information,
    }
}

fn lock_lost(tenant: &TenantKey, _lock: &StateLock) -> InfrastructureError {
    InfrastructureError::LockLost {
        tenant: tenant.to_string(),
    }
}

/// Decode one row of [`SELECT_ALL_LOCKS`]. The text is displayed, and anyone
/// with the token can write these rows, so control characters are removed.
fn row_to_tenant_lock(row: &[SqlValue]) -> TenantLock {
    let field = |index: usize| {
        crate::error::strip_control_characters(
            row.get(index)
                .and_then(SqlValue::as_text)
                .unwrap_or("unknown"),
        )
    };
    TenantLock {
        module_path: field(0),
        package: None,
        project: field(1),
        environment: Some(field(2)).filter(|environment| !environment.is_empty()),
        lock: LockInformation {
            identity: LockIdentity::Ordinary {
                identifier: field(3),
            },
            holder: field(4),
            acquired_at: field(5),
        },
    }
}

/// The current time plus `offset`, in whole seconds since the Unix epoch.
fn unix_seconds_from_now(offset: Duration) -> i64 {
    chrono::Utc::now()
        .timestamp()
        .saturating_add(i64::try_from(offset.as_secs()).unwrap_or(i64::MAX))
}

/// What the tables named like cuenv's say about who created them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::state) enum Layout {
    /// Nothing of an earlier or foreign layout.
    Recognized,
    /// Tables only an unreleased development build created.
    Unreleased(Vec<String>),
    /// This cuenv's own table names, without the record of its migrations.
    Unrecorded(Vec<String>),
}

/// Classify the tables of a database that has no migration record of this
/// cuenv (`names`: every table whose name starts with `cuenv_infrastructure`).
/// Tables of unreleased development builds are reported first: they explain
/// why this cuenv's own names may also be present.
pub(in crate::state) fn classify_layout(names: &[String]) -> Layout {
    let unreleased: Vec<String> = names
        .iter()
        .filter(|name| {
            UNRELEASED_LAYOUT_TABLES.contains(&name.as_str())
                || UNRELEASED_LAYOUT_PREFIXES
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
        })
        .cloned()
        .collect();
    if !unreleased.is_empty() {
        return Layout::Unreleased(unreleased);
    }
    let unrecorded: Vec<String> = names
        .iter()
        .filter(|name| DATA_TABLES.contains(&name.as_str()))
        .cloned()
        .collect();
    if unrecorded.is_empty() {
        Layout::Recognized
    } else {
        Layout::Unrecorded(unrecorded)
    }
}

/// Stands in for the address of a row whose address columns are unreadable.
const UNREADABLE_ADDRESS: &str = "(a record with an unreadable address)";

/// Decode one row of [`SELECT_RESOURCES`].
///
/// Every failure is [`InfrastructureError::UndecodableRecord`] naming the
/// address and the column, never a value: the state store answered, so this
/// is damaged or foreign content, not a connection problem.
pub(in crate::state) fn row_to_resource(row: &[SqlValue]) -> Result<ManagedResource> {
    let undecodable = |address: &str, problem: String| InfrastructureError::UndecodableRecord {
        address: crate::error::strip_control_characters(address),
        problem,
    };
    let column_text = |index: usize, name: &str| {
        row.get(index)
            .and_then(SqlValue::as_text)
            .map(str::to_string)
            .ok_or_else(|| format!("the {name} column is missing or not text"))
    };
    let address_text = match (
        column_text(0, "resource_type"),
        column_text(1, "resource_name"),
    ) {
        (Ok(resource_type), Ok(name)) => ResourceAddress::new(resource_type, name),
        (Err(problem), _) | (_, Err(problem)) => {
            return Err(undecodable(UNREADABLE_ADDRESS, problem));
        }
    };
    let address = address_text.to_string();
    let integer = |index: usize, name: &str| {
        row.get(index)
            .and_then(SqlValue::as_integer)
            .ok_or_else(|| {
                undecodable(
                    &address,
                    format!("the {name} column is missing or not a number"),
                )
            })
    };
    let text = |index: usize, name: &str| {
        column_text(index, name).map_err(|problem| undecodable(&address, problem))
    };
    // serde messages can quote the value they failed on: report the
    // column, the category and the position only.
    let corrupt = |column: &str, description: String| {
        undecodable(
            &address,
            format!("{column} is not valid JSON ({description})"),
        )
    };
    let resource_state_json = text(5, "resource_state_json")?;
    let dependencies_json = text(7, "dependencies_json")?;
    let lossless_value = |source: &str, column: &str| {
        let node = crate::lossless_json::parse(source)
            .map_err(|error| corrupt(column, error.describe()))?;
        crate::type_system::exact_json(&node).map_err(|_| {
            undecodable(
                &address,
                format!("{column} contains JSON that cannot be represented losslessly"),
            )
        })
    };
    let identity = match row.get(9) {
        Some(SqlValue::Null) => None,
        Some(SqlValue::Text(source)) => Some(lossless_value(source, "identity_json")?),
        _ => {
            return Err(undecodable(
                &address,
                "the identity_json column is missing or not text".to_string(),
            ));
        }
    };
    let generation = text(11, "generation")?;
    let sensitive_attributes = text(12, "sensitive_attributes")?;
    let tainted = match integer(8, "tainted")? {
        0 => false,
        1 => true,
        _ => {
            return Err(undecodable(
                &address,
                "the tainted column is not a boolean".to_string(),
            ));
        }
    };
    Ok(ManagedResource {
        provider: text(2, "provider")?,
        provider_source: text(3, "provider_source")?,
        schema_version: integer(4, "schema_version")?,
        state: lossless_value(&resource_state_json, "resource_state_json")?,
        private: row
            .get(6)
            .ok_or_else(|| undecodable(&address, "the private column is missing".to_string()))?
            .as_blob()
            .map_err(|()| undecodable(&address, "the private column is not a blob".to_string()))?
            .unwrap_or_default(),
        dependencies: serde_json::from_str(&dependencies_json).map_err(|error| {
            corrupt(
                "dependencies_json",
                crate::error::describe_json_error(&error),
            )
        })?,
        sensitive_attributes: serde_json::from_str(&sensitive_attributes).map_err(|error| {
            corrupt(
                "sensitive_attributes",
                crate::error::describe_json_error(&error),
            )
        })?,
        tainted,
        identity,
        serial: integer(10, "serial")?,
        generation: uuid::Uuid::parse_str(&generation)
            .ok()
            .filter(|generation| !generation.is_nil())
            .ok_or_else(|| {
                undecodable(
                    &address,
                    "the generation column is not an insertion identifier".to_string(),
                )
            })?,
        address: address_text,
    })
}

// ---------------------------------------------------------------------------
// Statements, values and results
// ---------------------------------------------------------------------------

/// A SQL value, as bound to a statement or read from a row.
///
/// Null is never bound as itself: only [`Self::Blob`] without bytes and
/// [`Self::OptionalText`] without text stand for it, and only in the
/// positions [`Dialect`] spells for them, so a backend that cannot bind null
/// (D1 binds text only) can encode both.
#[derive(Debug, Clone, PartialEq)]
pub(in crate::state) enum SqlValue {
    /// Read from a row; never bound.
    Null,
    Integer(i64),
    /// Read from a row; never bound.
    Float(f64),
    Text(String),
    /// Bytes; bound as null when there are none.
    Blob(Vec<u8>),
    /// Bound only, at [`Dialect::optional_text_parameter`]; null for none.
    OptionalText(Option<String>),
    /// A value the backend sent in a form it could not decode (a blob that
    /// is not valid base64, for example). Never bound.
    Unreadable,
}

impl SqlValue {
    pub(in crate::state) fn text(value: &str) -> Self {
        Self::Text(value.to_string())
    }

    /// Text, or null for none.
    pub(in crate::state) fn optional_text(value: Option<&str>) -> Self {
        Self::OptionalText(value.map(str::to_string))
    }

    pub(in crate::state) const fn integer(value: i64) -> Self {
        Self::Integer(value)
    }

    /// A blob, null for no bytes.
    pub(in crate::state) fn blob(bytes: &[u8]) -> Self {
        Self::Blob(bytes.to_vec())
    }

    pub(in crate::state) fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text(value) => Some(value),
            _ => None,
        }
    }

    pub(in crate::state) const fn as_integer(&self) -> Option<i64> {
        match self {
            Self::Integer(value) => Some(*value),
            _ => None,
        }
    }

    /// The bytes of a blob; `None` for SQL NULL and an error for other values.
    pub(in crate::state) fn as_blob(&self) -> std::result::Result<Option<Vec<u8>>, ()> {
        match self {
            Self::Blob(bytes) => Ok(Some(bytes.clone())),
            Self::Null => Ok(None),
            _ => Err(()),
        }
    }
}

#[derive(Debug)]
pub(in crate::state) struct Statement {
    pub(in crate::state) sql: String,
    pub(in crate::state) arguments: Vec<SqlValue>,
    /// What errors about this statement may quote.
    pub(in crate::state) disclosure: Disclosure,
}

impl Statement {
    pub(in crate::state) fn new(sql: impl Into<String>, arguments: Vec<SqlValue>) -> Self {
        Self {
            sql: sql.into(),
            arguments,
            disclosure: Disclosure::Full,
        }
    }

    /// A statement whose arguments include resource state: errors about it
    /// never quote the server's messages.
    pub(in crate::state) fn carrying_state(
        sql: impl Into<String>,
        arguments: Vec<SqlValue>,
    ) -> Self {
        Self {
            disclosure: Disclosure::CodeOnly,
            ..Self::new(sql, arguments)
        }
    }
}

/// The rows a statement returned and the rows it changed.
#[derive(Debug, Default, Clone, PartialEq)]
pub(in crate::state) struct ExecuteResult {
    pub(in crate::state) rows: Vec<Vec<SqlValue>>,
    pub(in crate::state) affected_row_count: u64,
}

/// A statement the database rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::state) struct StatementError {
    /// The database's message. Quoted only as the statement's
    /// [`Disclosure`] allows.
    pub(in crate::state) message: String,
    /// The database's error code, when it sent one.
    pub(in crate::state) code: Option<String>,
}

/// How [`SqlTransport::transaction_once`] ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::state) enum TransactionResult {
    /// Every statement ran and the transaction committed.
    Committed,
    /// A statement was rejected and nothing was committed.
    Failed {
        /// The rejected statement, when the backend says which it was.
        statement: Option<usize>,
        error: StatementError,
    },
}

/// How much of a failed request's response an error may quote.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(in crate::state) enum Disclosure {
    /// The request carried no resource state; messages may be quoted.
    #[default]
    Full,
    /// The request carried resource state, which the server may echo back:
    /// quote only the HTTP status and error code.
    CodeOnly,
}

impl Disclosure {
    pub(in crate::state) fn of(statements: &[Statement]) -> Self {
        if statements
            .iter()
            .all(|statement| statement.disclosure == Self::Full)
        {
            Self::Full
        } else {
            Self::CodeOnly
        }
    }
}

// ---------------------------------------------------------------------------
// Failure classification
// ---------------------------------------------------------------------------

pub(in crate::state) type Attempted<Output> = std::result::Result<Output, Failure>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::state) enum FailureKind {
    /// Worth retrying: the request may not have reached the database, or the
    /// database was briefly unavailable. The request may also have committed.
    Transient,
    /// Worth retrying for longer: the database answered that another writer
    /// holds its write lock, and did nothing.
    Busy,
    /// The database rejected a statement.
    Statement,
    /// Retrying cannot help.
    Permanent,
}

/// The longest a server's `Retry-After` is honoured before a retry.
const MAXIMUM_RETRY_AFTER: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub(in crate::state) struct Failure {
    pub(in crate::state) kind: FailureKind,
    pub(in crate::state) message: String,
    /// How long the server asked to wait before trying again.
    pub(in crate::state) retry_after: Option<Duration>,
}

impl Failure {
    pub(in crate::state) fn new(kind: FailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            retry_after: None,
        }
    }

    pub(in crate::state) fn permanent(message: impl Into<String>) -> Self {
        Self::new(FailureKind::Permanent, message)
    }

    /// The delay before retry number `retry`: the policy's, or longer when
    /// the server asked for longer (up to [`MAXIMUM_RETRY_AFTER`]).
    pub(in crate::state) fn delay(&self, policy: RetryPolicy, retry: u32) -> Duration {
        let backoff = policy.delay(retry);
        self.retry_after
            .map_or(backoff, |after| after.min(MAXIMUM_RETRY_AFTER).max(backoff))
    }

    pub(in crate::state) fn is_transient(&self) -> bool {
        matches!(self.kind, FailureKind::Transient | FailureKind::Busy)
    }
}

// ---------------------------------------------------------------------------
// Migrations
// ---------------------------------------------------------------------------

/// The identifier prefix of a migration fence.
///
/// `state migrate` leaves this lock on a migrated SQL tenant to fence off
/// older builds' writes; schema migrations ignore it, and `unlock` refuses it
/// without `--migration-fence`.
pub const MIGRATION_FENCE_PREFIX: &str = "migrated-";

/// What SQLite says when the fence's `abs` of the smallest integer overflows.
const FENCE_ERROR: &str = "integer overflow";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::state) enum MigrationOutcome {
    Applied,
    /// The migration changed nothing because a lock row exists.
    LockHeld,
    /// The migration failed because its tables or columns already exist:
    /// another process applied it concurrently.
    AlreadyApplied,
}

/// The statements of one migration's transaction: the lock fence of a
/// migration after the first, the migration's own statements, then the
/// version bookkeeping. The transport runs them as one transaction.
pub(in crate::state) struct MigrationTransaction {
    pub(in crate::state) statements: Vec<Statement>,
    /// The statement that fails while any lock row exists; `None` for the
    /// first migration, which creates the lock table.
    pub(in crate::state) fence_index: Option<usize>,
}

impl MigrationTransaction {
    pub(in crate::state) fn of(migration: &Migration) -> Self {
        let version = migration.version;
        let mut statements = Vec::new();
        let mut fence_index = None;
        if migration.version > INITIAL_SCHEMA_VERSION {
            // A run that holds a lock may be between two writes. Moving the
            // schema under it would land its next write in a shape it does
            // not know, so the migration refuses while any lock row exists.
            // The check is inside the transaction, which holds the database's
            // write lock (`BEGIN IMMEDIATE` on Turso; D1 runs one batch at a
            // time), so no run can take a lock after it and before the commit.
            //
            // SQLite has no statement that raises an error on a condition,
            // and a server like `sqld` rejects temporary tables, triggers
            // and `RAISE`. `abs` of the smallest integer is an "integer
            // overflow" error, though, and the argument is that integer
            // exactly when at least one lock row exists: the capped count
            // (0 or 1) is subtracted from -(2^63 - 1). The count keeps the
            // expression from being folded into a constant that would fail
            // whether or not a lock exists.
            // A migration fence (`state migrate` holds the source lock for
            // good, with an identifier starting `migrated-`) is not a run
            // between two writes, and the schema change keeps its row, so it
            // does not hold the upgrade back.
            // Only an unapplied migration needs the fence: another client
            // may have committed this version and acquired a current-schema
            // lock since our initial version read. Let the existing-object
            // check below report AlreadyApplied instead of announcing an
            // upgrade that has already finished.
            fence_index = Some(statements.len());
            statements.push(Statement::new(
                format!(
                    "SELECT abs(-9223372036854775807 - MIN(COUNT(*), 1)) \
                     FROM cuenv_infrastructure_locks \
                     WHERE lock_identifier NOT LIKE '{MIGRATION_FENCE_PREFIX}%' \
                     AND ({SELECT_SCHEMA_VERSION}) < {version}"
                ),
                Vec::new(),
            ));
        }
        statements.extend(
            migration
                .statements
                .iter()
                .map(|sql| Statement::new(*sql, Vec::new())),
        );
        // The recorded version only ever moves forward, even if a slower
        // migrator finishes an older step after a faster one. The version is
        // a literal: a transaction binds nothing (D1 refuses parameters in a
        // request of several statements).
        statements.extend([
            Statement::new(
                format!("DELETE FROM cuenv_infrastructure_migrations WHERE version < {version}"),
                Vec::new(),
            ),
            Statement::new(
                format!(
                    "INSERT INTO cuenv_infrastructure_migrations (version) SELECT {version} \
                     WHERE NOT EXISTS (SELECT 1 FROM cuenv_infrastructure_migrations \
                                       WHERE version >= {version})"
                ),
                Vec::new(),
            ),
            // Commit the shape, version and completed-announcement cleanup
            // together. A waiter that announces later sees the recorded
            // version and writes nothing; a newer migration stays pending.
            Statement::new(
                format!(
                    "DELETE FROM cuenv_infrastructure_pending_migration WHERE version <= {version}"
                ),
                Vec::new(),
            ),
        ]);
        Self {
            statements,
            fence_index,
        }
    }
}

/// What a migration's transaction result means. A rejected statement that is
/// not the fence, and not a migration another process applied first, is
/// returned as the error to report.
pub(in crate::state) fn migration_outcome(
    result: &TransactionResult,
    transaction: &MigrationTransaction,
) -> std::result::Result<MigrationOutcome, StatementError> {
    match result {
        TransactionResult::Committed => Ok(MigrationOutcome::Applied),
        TransactionResult::Failed { statement, error } => {
            // The fence fails with an integer overflow when a lock row
            // exists; any other failure of that statement (the lock table
            // missing, the database refusing it) is a failure of the
            // migration, not a held lock. A backend that does not say which
            // statement failed is matched by the message alone: no statement
            // of a migration but the fence does arithmetic that can overflow.
            let is_fence = transaction.fence_index.is_some()
                && statement.is_none_or(|statement| transaction.fence_index == Some(statement));
            if is_fence && error.message.contains(FENCE_ERROR) {
                return Ok(MigrationOutcome::LockHeld);
            }
            if error.message.contains("duplicate column name")
                || error.message.contains("already exists")
            {
                return Ok(MigrationOutcome::AlreadyApplied);
            }
            Err(error.clone())
        }
    }
}
