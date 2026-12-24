//! Event type definitions for structured cuenv events.
//!
//! This module defines the core event types that flow through the cuenv event system.
//! Events are categorized by domain (Task, CI, Command, etc.) and include rich metadata.

use std::borrow::Cow;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// A structured cuenv event with full metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CuenvEvent {
    /// Unique event identifier.
    pub id: Uuid,
    /// Correlation ID for request tracing across operations.
    pub correlation_id: Uuid,
    /// When the event occurred.
    pub timestamp: DateTime<Utc>,
    /// Source information for the event.
    pub source: EventSource,
    /// The event category and data.
    pub category: EventCategory,
}

impl CuenvEvent {
    /// Create a new event with the given category.
    #[must_use]
    pub fn new(correlation_id: Uuid, source: EventSource, category: EventCategory) -> Self {
        Self {
            id: Uuid::new_v4(),
            correlation_id,
            timestamp: Utc::now(),
            source,
            category,
        }
    }

    /// This event with every registered secret replaced by the redaction
    /// placeholder, in every text its category carries.
    ///
    /// Renderers and subscribers call this before they show an event, so
    /// content that was built after (or without) the tracing layer's own
    /// redaction, such as the text of [`OutputEvent`]s, never carries a
    /// secret out. Only the category is rewritten, and it is rewritten by
    /// type, field by field: the identifiers and the timestamp stay as they
    /// were, and no secret, whatever it equals (`data`, `type`, `content`),
    /// can change a variant, rename a key or withhold the event. When no
    /// secret is registered the event is borrowed unchanged.
    #[must_use]
    pub fn redacted(&self) -> Cow<'_, Self> {
        if !crate::redaction::has_secrets() {
            return Cow::Borrowed(self);
        }
        let mut category = self.category.clone();
        category.redact_in_place();
        Cow::Owned(Self {
            id: self.id,
            correlation_id: self.correlation_id,
            timestamp: self.timestamp,
            source: self.source.clone(),
            category,
        })
    }
}

/// Source information for an event.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventSource {
    /// The tracing target (e.g., "`cuenv::task`", "`cuenv::ci`").
    pub target: String,
    /// Source file path, if available.
    pub file: Option<String>,
    /// Source line number, if available.
    pub line: Option<u32>,
}

impl EventSource {
    /// Create a new event source with just a target.
    #[must_use]
    pub fn new(target: impl Into<String>) -> Self {
        Self {
            target: target.into(),
            file: None,
            line: None,
        }
    }

    /// Create a new event source with file and line information.
    #[must_use]
    pub fn with_location(target: impl Into<String>, file: impl Into<String>, line: u32) -> Self {
        Self {
            target: target.into(),
            file: Some(file.into()),
            line: Some(line),
        }
    }
}

/// Event categories organized by domain.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum EventCategory {
    /// Task execution lifecycle events.
    Task(TaskEvent),
    /// Service lifecycle events.
    Service(ServiceEvent),
    /// CI pipeline events.
    Ci(CiEvent),
    /// Command lifecycle events.
    Command(CommandEvent),
    /// User interaction events.
    Interactive(InteractiveEvent),
    /// System/supervisor events.
    System(SystemEvent),
    /// Remote and local cache lifecycle events.
    Cache(CacheEvent),
    /// Generic output events (for migration and compatibility).
    Output(OutputEvent),
    /// Long-running preparation work, such as runtime activation.
    Activity(ActivityEvent),
}

/// Task execution lifecycle events.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", content = "data")]
pub enum TaskEvent {
    /// Task execution started.
    Started {
        /// Task name (fully qualified, e.g. `group.child`).
        name: String,
        /// Command being executed.
        command: String,
        /// Whether this is a hermetic execution.
        hermetic: bool,
        /// Parent group prefix, if this task runs inside a group.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_group: Option<String>,
        /// Kind of node — distinguishes leaf tasks from groups/sequences.
        #[serde(default)]
        task_kind: TaskKind,
    },
    /// Task cache hit - using cached result.
    CacheHit {
        /// Task name.
        name: String,
        /// Cache key that matched.
        cache_key: String,
        /// Parent group prefix, if applicable.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_group: Option<String>,
    },
    /// Task cache miss - will execute.
    CacheMiss {
        /// Task name.
        name: String,
        /// Parent group prefix, if applicable.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_group: Option<String>,
    },
    /// Task was not eligible for caching.
    CacheSkipped {
        /// Task name.
        name: String,
        /// Parent group prefix, if applicable.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_group: Option<String>,
        /// Why caching was skipped for this task.
        reason: CacheSkipReason,
    },
    /// Task is queued — graph picked it but parallelism cap blocks immediate start.
    Queued {
        /// Task name.
        name: String,
        /// Parent group prefix, if applicable.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_group: Option<String>,
        /// Position in the ready queue (zero-based).
        queue_position: usize,
    },
    /// Task is waiting for a lock another task or process holds.
    ///
    /// Emitted once, when the lock is first found taken. The task starts when
    /// the holder lets go.
    Waiting {
        /// Task name.
        name: String,
        /// Parent group prefix, if applicable.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_group: Option<String>,
        /// Name of the lock.
        lock: String,
        /// Who holds the lock, when the holder recorded itself.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        holder: Option<LockHolder>,
    },
    /// Task is being skipped (e.g. dependency failed under continue-on-error).
    Skipped {
        /// Task name.
        name: String,
        /// Parent group prefix, if applicable.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_group: Option<String>,
        /// Why the task is skipped.
        reason: SkipReason,
    },
    /// Task is being retried.
    Retrying {
        /// Task name.
        name: String,
        /// Parent group prefix, if applicable.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_group: Option<String>,
        /// Attempt number (1-based).
        attempt: u32,
        /// Maximum attempts allowed.
        max_attempts: u32,
    },
    /// Task produced output.
    Output {
        /// Task name.
        name: String,
        /// Output stream.
        stream: Stream,
        /// Output content.
        content: String,
        /// Parent group prefix, if applicable.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_group: Option<String>,
    },
    /// Task execution completed.
    Completed {
        /// Task name.
        name: String,
        /// Whether the task succeeded.
        success: bool,
        /// Exit code, if available.
        exit_code: Option<i32>,
        /// Duration in milliseconds.
        duration_ms: u64,
        /// Parent group prefix, if applicable.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_group: Option<String>,
    },
    /// Task group execution started.
    GroupStarted {
        /// Group name/prefix.
        name: String,
        /// Whether tasks run sequentially.
        sequential: bool,
        /// Number of tasks in the group.
        task_count: usize,
        /// Parent group prefix when groups nest.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_group: Option<String>,
        /// Concurrency cap for the group, if set.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_concurrency: Option<u32>,
    },
    /// Task group execution completed.
    GroupCompleted {
        /// Group name/prefix.
        name: String,
        /// Whether all tasks succeeded.
        success: bool,
        /// Duration in milliseconds.
        duration_ms: u64,
        /// Parent group prefix when groups nest.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_group: Option<String>,
        /// Number of children that succeeded.
        #[serde(default)]
        succeeded: usize,
        /// Number of children that failed.
        #[serde(default)]
        failed: usize,
        /// Number of children that were skipped.
        #[serde(default)]
        skipped: usize,
    },
}

/// The task that holds a lock, as it recorded itself in the lock file.
///
/// Advisory: the lock is the operating-system lock, and this is only what
/// the holder wrote after taking it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockHolder {
    /// Name of the task that holds the lock.
    pub task: String,
    /// Process id of the cuenv that runs it.
    pub pid: u32,
}

impl std::fmt::Display for LockHolder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "task '{}' (pid {})", self.task, self.pid)
    }
}

/// What a renderer says while a task waits for a lock.
#[must_use]
pub fn lock_wait_message(lock: &str, holder: Option<&LockHolder>) -> String {
    holder.map_or_else(
        || format!("waiting for lock '{lock}'"),
        |holder| format!("waiting for lock '{lock}', held by {holder}"),
    )
}

/// Discriminator for the kind of node a task event refers to.
///
/// Leaf tasks default to [`TaskKind::Task`]. Group / sequence containers carry
/// their own group-level events but child task events keep `TaskKind::Task`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum TaskKind {
    /// A leaf task (default).
    #[default]
    Task,
    /// A parallel group of children.
    Group,
    /// A sequential list of children.
    Sequence,
}

/// Why a task was not eligible for the action cache.
///
/// Renderers surface this so users understand why a task ran instead of
/// being served from cache.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CacheSkipReason {
    /// Task declared no `inputs` to hash.
    EmptyInputs,
    /// Inputs included a non-path reference (project/task ref).
    NonPathRef,
    /// Inputs hashed to zero files after resolution.
    NoResolvedInputs,
    /// Task-level env vars were not resolved into the action environment.
    RuntimeEnv,
    /// Cache was explicitly disabled for this task.
    Disabled {
        /// Optional human-readable reason from the cache config.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Task cache mode is `never`.
    NeverMode,
    /// Inputs could not be mapped onto the cache hasher root.
    HasherRootMismatch,
    /// Input hashing itself failed.
    HashFailed {
        /// Error returned by the input hasher.
        reason: String,
    },
    /// Task opted out of hermetic execution (`hermetic: false`).
    ///
    /// A non-hermetic task reads and writes the live workspace and receives
    /// ambient host environment variables, none of which the action key
    /// records. Caching it would key a result on a fraction of what produced
    /// it.
    NonHermetic,
    /// The task's working directory could not be expressed relative to the
    /// project or module root, so the key would embed a host-specific
    /// absolute path.
    UnportableWorkdir,
    /// The environment holds secret-derived values but no `CUENV_SECRET_SALT`
    /// is configured.
    ///
    /// A secret's value cannot go into the key — the key is stored in the
    /// content-addressed store and a remote cache would ship it off the
    /// machine — and it cannot be omitted either, because two different
    /// credentials would then key identically. Without a salt there is no
    /// third option, so the task is not cached.
    SecretsWithoutCacheSalt,
    /// A cross-project input names a project the CUE module does not contain.
    ///
    /// The reference cannot be resolved to a directory, so there is nothing to
    /// hash and no honest key to compute.
    UnknownProject {
        /// The unresolvable project name or path, as written.
        project: String,
    },
    /// Two inputs would occupy the same path in the task's workspace.
    ///
    /// A cross-project mapping's `to` landing on a local input — or on another
    /// mapping's `to` — means the task would see one file where two were
    /// declared. Which one wins is an ordering accident, so the key would be
    /// ambiguous.
    InputCollision {
        /// The contested workspace-relative path.
        path: String,
    },
}

impl std::fmt::Display for CacheSkipReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyInputs => write!(f, "empty inputs"),
            Self::NonPathRef => write!(f, "non-path input"),
            Self::NoResolvedInputs => write!(f, "no resolved inputs"),
            Self::RuntimeEnv => write!(f, "runtime env"),
            Self::Disabled { reason: Some(r) } => write!(f, "disabled: {r}"),
            Self::Disabled { reason: None } => write!(f, "disabled"),
            Self::NeverMode => write!(f, "cache mode never"),
            Self::HasherRootMismatch => write!(f, "hasher root mismatch"),
            Self::HashFailed { reason } => write!(f, "hashing failed: {reason}"),
            Self::NonHermetic => write!(f, "task is not hermetic"),
            Self::UnportableWorkdir => write!(f, "working directory is not portable"),
            Self::SecretsWithoutCacheSalt => {
                write!(f, "secrets in environment and CUENV_SECRET_SALT is unset")
            }
            Self::UnknownProject { project } => {
                write!(f, "unknown project reference '{project}'")
            }
            Self::InputCollision { path } => {
                write!(f, "two inputs map to the same workspace path '{path}'")
            }
        }
    }
}

/// Why a task was skipped at execution time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum SkipReason {
    /// A required dependency failed (under continue-on-error mode).
    DependencyFailed {
        /// Name of the failing dependency.
        dep: String,
    },
    /// Task was explicitly disabled.
    ManuallyDisabled,
    /// The task takes the files a run changed as arguments, and none of its
    /// inputs changed.
    NoChangedFiles,
}

impl std::fmt::Display for SkipReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DependencyFailed { dep } => write!(f, "dependency failed: {dep}"),
            Self::ManuallyDisabled => write!(f, "manually disabled"),
            Self::NoChangedFiles => write!(f, "no changed files"),
        }
    }
}

/// Service lifecycle events.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", content = "data")]
pub enum ServiceEvent {
    /// Service is pending — deps not yet ready.
    Pending {
        /// Service name.
        name: String,
    },
    /// Service is starting — spawned, awaiting readiness probe.
    Starting {
        /// Service name.
        name: String,
        /// Command being executed.
        command: String,
    },
    /// Service produced output.
    Output {
        /// Service name.
        name: String,
        /// Output stream.
        stream: Stream,
        /// Output content (single line).
        line: String,
    },
    /// Service is ready — probe satisfied.
    Ready {
        /// Service name.
        name: String,
        /// Time in ms from `Starting` to `Ready`.
        after_ms: u64,
    },
    /// Service readiness timed out.
    ReadyTimeout {
        /// Service name.
        name: String,
        /// Time in ms before timeout.
        after_ms: u64,
    },
    /// Service is restarting.
    Restarting {
        /// Service name.
        name: String,
        /// Reason for the restart.
        reason: RestartReason,
        /// Restart attempt number.
        attempt: u32,
    },
    /// Service is stopping.
    Stopping {
        /// Service name.
        name: String,
    },
    /// Service has stopped.
    Stopped {
        /// Service name.
        name: String,
        /// Process exit code, if available.
        exit_code: Option<i32>,
    },
    /// Service has failed.
    Failed {
        /// Service name.
        name: String,
        /// Error description.
        error: String,
    },
    /// File watcher detected changes for a service.
    Watch {
        /// Service name.
        name: String,
        /// Paths that changed.
        changed: Vec<String>,
    },
}

/// Reason a service is being restarted.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub enum RestartReason {
    /// Service process crashed (non-zero exit).
    Crashed,
    /// File watcher triggered restart.
    WatchTriggered,
    /// Manual restart via `cuenv restart`.
    Manual,
}

/// CI pipeline events.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", content = "data")]
pub enum CiEvent {
    /// CI context detected.
    ContextDetected {
        /// CI provider name.
        provider: String,
        /// Event type (push, `pull_request`, etc.).
        event_type: String,
        /// Git ref name.
        ref_name: String,
    },
    /// Changed files found.
    ChangedFilesFound {
        /// Number of changed files.
        count: usize,
    },
    /// Projects discovered.
    ProjectsDiscovered {
        /// Number of projects found.
        count: usize,
    },
    /// Project skipped (no affected tasks).
    ProjectSkipped {
        /// Project path.
        path: String,
        /// Reason for skipping.
        reason: String,
    },
    /// Task executing within CI.
    TaskExecuting {
        /// Project path.
        project: String,
        /// Task name.
        task: String,
    },
    /// Task result within CI.
    TaskResult {
        /// Project path.
        project: String,
        /// Task name.
        task: String,
        /// Whether the task succeeded.
        success: bool,
        /// Error message, if failed.
        error: Option<String>,
    },
    /// CI report generated.
    ReportGenerated {
        /// Report file path.
        path: String,
    },
    /// The task graph a project's pipeline is about to run, before any of
    /// it runs: every task, those of other projects it depends on included,
    /// and what each waits for.
    PipelinePlanned {
        /// Project path.
        project: String,
        /// Pipeline name.
        pipeline: String,
        /// Every task of the graph, dependencies before their dependents.
        tasks: Vec<PlannedTask>,
    },
    /// What a project's pipeline reads, whatever this run selects of it.
    PipelineReads {
        /// Project path.
        project: String,
        /// Pipeline name.
        pipeline: String,
        /// What it reads.
        manifest: PipelineManifest,
    },
    /// A project's pipeline finished.
    PipelineFinished {
        /// Project path.
        project: String,
        /// Pipeline name.
        pipeline: String,
        /// Whether every task succeeded.
        success: bool,
        /// Duration in milliseconds.
        duration_ms: u64,
    },
    /// The CI run is over: nothing more follows.
    RunFinished {
        /// Whether every pipeline of the run succeeded.
        success: bool,
    },
}

/// One task of a [`CiEvent::PipelinePlanned`] graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedTask {
    /// Task name, as task events name it.
    pub name: String,
    /// The tasks it waits for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
    /// Whether the pipeline names it, rather than reaching it as a dependency.
    #[serde(default)]
    pub selected: bool,
}

/// What a pipeline reads, at one commit.
///
/// A later commit affects no task of the pipeline if `always_runs` is not
/// set, no file that differs from this commit is under one of `paths`, and no
/// `.cue` file differs in one of `cue_directories`. Every path is relative to
/// the root of the checkout, with `/` between its segments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipelineManifest {
    /// The version of this description. A reader that does not know it must
    /// not rely on the rest.
    pub format: u32,
    /// The cuenv version that wrote it.
    pub cuenv_version: String,
    /// Why no comparison can show the pipeline to be unaffected, if none can.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub always_runs: Option<String>,
    /// Files, and directories with everything beneath them, which end in
    /// `/**` (`**` for the whole checkout).
    pub paths: Vec<String>,
    /// The directories CUE was looked for in, not what is beneath them; empty
    /// for the root of the checkout.
    pub cue_directories: Vec<String>,
}

/// Command lifecycle events.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", content = "data")]
pub enum CommandEvent {
    /// Command started.
    Started {
        /// Command name.
        command: String,
        /// Command arguments.
        args: Vec<String>,
    },
    /// Command progress update.
    Progress {
        /// Command name.
        command: String,
        /// Progress percentage (0.0 to 1.0).
        progress: f32,
        /// Progress message.
        message: String,
    },
    /// Command completed.
    Completed {
        /// Command name.
        command: String,
        /// Whether the command succeeded.
        success: bool,
        /// Duration in milliseconds.
        duration_ms: u64,
    },
}

/// User interaction events.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", content = "data")]
pub enum InteractiveEvent {
    /// Prompt requested from user.
    PromptRequested {
        /// Unique prompt identifier.
        prompt_id: String,
        /// The prompt message.
        message: String,
        /// Available options.
        options: Vec<String>,
    },
    /// Prompt resolved with user response.
    PromptResolved {
        /// Prompt identifier.
        prompt_id: String,
        /// User's response.
        response: String,
    },
    /// Wait/progress indicator.
    WaitProgress {
        /// What we're waiting for.
        target: String,
        /// Elapsed seconds.
        elapsed_secs: u64,
    },
}

/// System/supervisor events.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", content = "data")]
#[non_exhaustive]
pub enum SystemEvent {
    /// Supervisor log message.
    SupervisorLog {
        /// Log tag/category.
        tag: String,
        /// Log message.
        message: String,
    },
    /// System shutdown.
    Shutdown,
    /// Broadcast bus lagged — `skipped` events were dropped between
    /// this consumer's last successful `recv` and now. Emitted by
    /// [`crate::bus::EventReceiver`] so downstream consumers
    /// (recorders, renderers) can surface a gap indicator instead of
    /// silently dropping the events.
    EventGap {
        /// Number of events skipped by the broadcast channel.
        skipped: u64,
    },
}

/// Generic output events for migration and compatibility.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", content = "data")]
pub enum OutputEvent {
    /// Standard output.
    Stdout {
        /// Content to output.
        content: String,
    },
    /// Standard error.
    Stderr {
        /// Content to output.
        content: String,
    },
}

/// Remote and local cache lifecycle events.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "event", content = "data")]
#[non_exhaustive]
pub enum CacheEvent {
    /// Successfully connected to a remote cache server.
    RemoteConnected {
        /// Configured endpoint URL (never contains credentials).
        endpoint: String,
        /// Transport protocol (`"grpc"` or `"http"`).
        protocol: String,
        /// REAPI instance name (empty when unset).
        instance: String,
        /// Whether remote uploads are permitted for eligible tasks.
        upload_enabled: bool,
    },
    /// Remote cache was unreachable or incompatible; continuing with local cache only.
    RemoteDegraded {
        /// Configured endpoint URL.
        endpoint: String,
        /// Human-readable reason for degradation.
        reason: String,
    },
    /// Remote upload was skipped for a task even though upload was configured.
    RemoteUploadSkipped {
        /// Task name whose result remained local-only.
        task: String,
        /// Reason the result was not published remotely.
        reason: String,
    },
    /// Verified task result was published to the remote cache.
    RemoteUploaded {
        /// Task name whose result was published.
        task: String,
        /// Published action digest (`<sha256>/<size>`).
        digest: String,
    },
    /// Remote cache publication failed after local recording succeeded.
    RemoteUploadFailed {
        /// Task name whose remote upload failed.
        task: String,
        /// Redacted error message.
        error: String,
    },
}

/// Long-running preparation work that is not a task, such as activating a
/// Nix runtime or downloading tools.
///
/// Activities are only announced once they outlast a short delay, so fast or
/// cached work stays silent.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "event", content = "data")]
pub enum ActivityEvent {
    /// The activity has been running long enough to be worth showing.
    Started {
        /// Identifier shared by every event of this activity.
        id: String,
        /// What cuenv is doing, for example `Activating Nix flake runtime (.)`.
        message: String,
    },
    /// The latest thing the activity reported, such as the derivation that
    /// Nix is building.
    Progress {
        /// Identifier shared by every event of this activity.
        id: String,
        /// The latest progress line.
        detail: String,
    },
    /// The activity finished.
    Completed {
        /// Identifier shared by every event of this activity.
        id: String,
        /// The message the activity started with.
        message: String,
        /// Whether the activity succeeded.
        outcome: ActivityOutcome,
        /// Duration in milliseconds since the activity began.
        duration_ms: u64,
    },
}

/// How an activity ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityOutcome {
    /// The activity succeeded.
    Succeeded,
    /// The activity failed.
    Failed,
}

/// Output stream identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Stream {
    /// Standard output.
    Stdout,
    /// Standard error.
    Stderr,
}

#[cfg(test)]
#[path = "event_tests.rs"]
mod tests;
