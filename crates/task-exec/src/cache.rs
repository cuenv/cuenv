//! Task-level caching glue between the executor, [`cuenv_cas`], and
//! [`cuenv_vcs`].
//!
//! This module is responsible for:
//!
//! 1. Building the [`cuenv_cas::Action`] envelope for a task: a deterministic
//!    summary of everything that affects the task's outputs.
//! 2. Querying the [`cuenv_cas::ActionCache`] for a previous result.
//! 3. Materializing cached outputs back into the workspace on a hit.
//! 4. Persisting outputs and metadata after a successful execution on a miss.

use super::command_ext::command_spec_in_sandbox;
use super::output_roots::OutputRoots;
use super::output_stamps::OutputStamps;
use super::sandbox::EffectiveSandbox;
use crate::{Sandbox, Task, TaskCacheMode, TaskCachePolicy};
use cuenv_cas::{
    Action, ActionCache, ActionResult, CacheSource, CanonicalMessage, Cas, Command, Digest,
    Directory, DirectoryNode, ExecutionMetadata, FileNode, OutputDirectory, OutputFile, Platform,
    SymlinkNode,
};
use cuenv_core::environment::{ActionEnvironment, Environment};
use cuenv_core::tasks::{Input, MappedInput};
use cuenv_core::{Error, Result};
use cuenv_events::CacheSkipReason;
use cuenv_vcs::{HashedInput, Uncovered, VcsHasher, WalkOptions, preserve_covered_links};
use globset::{Glob, GlobSetBuilder};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use walkdir::WalkDir;

/// A task that is eligible for caching, with everything the executor needs.
#[derive(Debug)]
pub struct EligibleAction {
    /// The action envelope: a deterministic summary of what affects outputs.
    pub action: Action,
    /// The key the action cache is consulted with.
    pub digest: Digest,
    /// The canonical `Command` referenced by `action.command_digest`.
    pub command: Command,
    /// Digest of `command` in the local CAS.
    pub command_digest: Digest,
    /// Whether the action's environment or task env contains any secret values.
    ///
    /// Secret-bearing tasks are kept local-only and never published to a shared
    /// remote cache.
    pub contains_secrets: bool,
    /// Every input file the action declares, already hashed, each carrying
    /// both where it lives on disk and where the action expects to see it.
    ///
    /// The executor needs the resolved set — not just its digest — to
    /// materialize an exec root, which is the whole point of hashing it here
    /// rather than twice.
    pub inputs: Vec<HashedInput>,
    /// Working directory inside the input root.
    pub working_directory: PathBuf,
}

/// Inputs and working directory needed for directory-isolated execution even
/// when cache reads/writes are disabled.
#[derive(Debug)]
pub struct ResolvedExecution {
    /// Verified input snapshot to materialize.
    pub inputs: Vec<HashedInput>,
    /// Working directory inside the execution root.
    pub working_directory: PathBuf,
}

/// Outcome of evaluating a task's cache eligibility.
#[derive(Debug)]
pub enum CacheOutcome {
    /// Task is eligible for caching.
    Eligible(Box<EligibleAction>),
    /// Task is not eligible; the [`CacheSkipReason`] explains why so renderers
    /// can surface the reason to the user.
    Skipped {
        /// Why result caching is unavailable.
        reason: CacheSkipReason,
        /// Input snapshot usable for directory isolation despite the skip.
        execution: Option<ResolvedExecution>,
    },
}

/// Bundle of caching infrastructure used by the task executor.
///
/// All three handles must point at the same logical store; the executor
/// does no cross-store reconciliation.
#[derive(Clone)]
pub struct TaskCacheConfig {
    /// Content-addressed blob store.
    pub cas: Arc<dyn Cas>,
    /// Action -> result lookup table.
    pub action_cache: Arc<dyn ActionCache>,
    /// Strategy for resolving and hashing input files.
    pub vcs_hasher: Arc<dyn VcsHasher>,
    /// Root path the shared [`VcsHasher`] resolves inputs against.
    pub vcs_hasher_root: PathBuf,
    /// Execution-semantics salt baked into every action digest. See
    /// [`cuenv_cas::ACTION_SEMANTICS_VERSION`]; bumping it invalidates every
    /// entry, so it tracks changes in what execution *means*, not releases.
    pub action_semantics_version: u32,
    /// Optional runtime identity properties folded into action identity.
    /// For Nix runtime this includes the locked runtime digest.
    pub runtime_identity_properties: BTreeMap<String, String>,
    /// Optional reason caching is disabled for this run.
    pub cache_disabled_reason: Option<String>,
    /// The runtime the tasks of this project run in. A task that declares a
    /// different one is not cached: the action key knows only this runtime's
    /// lock, so a result keyed with it would belong to another environment.
    pub project_runtime: Option<cuenv_core::manifest::Runtime>,
    /// Salt for fingerprinting secret-derived environment values into the
    /// action key, from `CUENV_SECRET_SALT`. Without it, a task whose
    /// environment holds a secret is not cacheable.
    pub secret_salt: Option<String>,
    /// Run-wide override of every task's declared cache mode, from
    /// `CUENV_CACHE`. `None` honours what each task declares.
    pub mode_override: Option<TaskCacheMode>,
    /// On-disk root of the local cache, which is also where per-action exec
    /// roots are materialized. Keeping them beside the store rather than in
    /// the workspace means an interrupted run leaves nothing in the user's
    /// checkout.
    pub cache_root: PathBuf,
    /// Optional post-run remote publisher.
    ///
    /// Ordinary CAS writes (`cas.put_bytes`, `cas.put_file`) stay local-only.
    /// When present, this publisher runs **only after** a strictly confined
    /// task exits 0, its descendants have been reaped, outputs have been
    /// projected, and the local cache entry has been recorded.
    pub publisher: Option<Arc<dyn cuenv_cas::ActionPublisher>>,
}

impl std::fmt::Debug for TaskCacheConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskCacheConfig")
            .field("vcs_hasher", &self.vcs_hasher.name())
            .field("vcs_hasher_root", &self.vcs_hasher_root)
            .field("action_semantics_version", &self.action_semantics_version)
            .field("has_publisher", &self.publisher.is_some())
            .field(
                "runtime_identity_properties",
                &self.runtime_identity_properties,
            )
            .field("cache_disabled_reason", &self.cache_disabled_reason)
            .finish_non_exhaustive()
    }
}

/// Returns the effective task cache policy, after any run-wide override.
///
/// An override can only ever narrow what a task does — it cannot cache a task
/// whose own policy is `never` — so `CUENV_CACHE=read-write` does not turn
/// caching on for tasks that never opted in.
#[must_use]
pub fn effective_policy(cache: &TaskCacheConfig, task: &Task) -> TaskCachePolicy {
    let mut policy = task.cache_policy();
    if let Some(override_mode) = cache.mode_override {
        // Each permission survives only if both the task and the override
        // grant it, so `CUENV_CACHE=write` on a task declared `read` records
        // nothing rather than writing entries the task forbade.
        let reads = policy.mode.allows_read() && override_mode.allows_read();
        let writes = policy.mode.allows_write() && override_mode.allows_write();
        policy.mode = match (reads, writes) {
            (true, true) => TaskCacheMode::ReadWrite,
            (true, false) => TaskCacheMode::Read,
            (false, true) => TaskCacheMode::Write,
            (false, false) => TaskCacheMode::Never,
        };
    }
    policy
}

/// Inputs to [`build_action`].
pub struct BuildActionInput<'input> {
    /// Task definition being hashed.
    pub task: &'input Task,
    /// Human-readable task name for diagnostics.
    pub task_name: &'input str,
    /// Environment resolver used by the executor.
    pub environment: &'input Environment,
    /// Cache infrastructure.
    pub cache: &'input TaskCacheConfig,
    /// Working directory the executor will actually use.
    pub workdir: &'input Path,
    /// Project root used for resolving task inputs.
    pub project_root: &'input Path,
    /// Root of the CUE module the task's project belongs to, which is what
    /// both sides of a [`MappedInput`] are relative to.
    pub module_root: &'input Path,
}

/// Build the [`Action`] envelope for a task and compute its digest.
///
/// Returns a [`CacheOutcome`] explaining either the resulting action +
/// digest (eligible) or the structured reason caching was skipped. The
/// caller is expected to surface the skip reason as a `CacheSkipped` event.
///
/// # Errors
///
/// Propagates failures from task command resolution and canonical encoding.
///
/// Input hashing failures degrade to a [`CacheOutcome::Skipped`] so cache
/// eligibility never changes whether the task itself is runnable.
pub async fn build_action(input: BuildActionInput<'_>) -> Result<CacheOutcome> {
    let default_sandbox = match input.task.sandbox() {
        Sandbox::None => EffectiveSandbox::None,
        Sandbox::Dir | Sandbox::Auto | Sandbox::Strict => EffectiveSandbox::Dir,
    };
    build_action_with_sandbox(input, &default_sandbox, &OutputRoots::default()).await
}

/// Build the [`Action`] envelope for a task under a specific resolved
/// [`EffectiveSandbox`] tier.
///
/// Preserves v4 keys for [`EffectiveSandbox::Dir`] and [`EffectiveSandbox::None`];
/// only records `cuenv.sandbox.policy` and `cuenv.network = "disabled"` when
/// strict OS confinement is actually enforced.
///
/// # Errors
///
/// Propagates failures from task command resolution and canonical encoding.
///
/// An input that names a directory a task of this run built, in `roots`, is
/// keyed by the digest that directory was stored under and is not walked.
pub async fn build_action_with_sandbox(
    input: BuildActionInput<'_>,
    effective_sandbox: &EffectiveSandbox,
    roots: &OutputRoots,
) -> Result<CacheOutcome> {
    let BuildActionInput {
        task,
        task_name,
        environment,
        cache,
        workdir,
        project_root,
        module_root,
    } = input;

    // A non-hermetic task reads and writes the live workspace and inherits
    // ambient host environment variables. The action key records neither, so
    // an entry written here would be keyed on a fraction of what produced it.
    if !task.is_hermetic() {
        tracing::debug!(
            task = %task_name,
            "skipping cache: task opted out of hermetic execution"
        );
        return Ok(skipped(CacheSkipReason::NonHermetic, None));
    }

    // Inputs and the working directory share one frame: paths relative to
    // the VCS workspace the hasher is rooted at. The exec root is then a
    // faithful slice of the repository, so a task defined in `lib/tasks`
    // that reads a declared input in `apps/web/src` finds it at the same
    // relative path it would in the checkout. Input declarations themselves
    // stay project-root-relative; only the internal frame is workspace-wide.
    let frame = ActionFrame::new(project_root, &cache.vcs_hasher_root);
    let Some(working_directory) = frame.relative(workdir) else {
        tracing::warn!(
            task = %task_name,
            workdir = %workdir.display(),
            workspace_root = %frame.root.display(),
            "skipping cache: working directory is outside the workspace"
        );
        return Ok(skipped(CacheSkipReason::UnportableWorkdir, None));
    };

    let mut patterns = Vec::with_capacity(task.inputs.len());
    let mut local_mappings = Vec::new();
    let mut built_directories = Vec::new();
    for input in &task.inputs {
        match input {
            Input::Path(path) => match built_directory(roots, project_root, path) {
                Some(directory) => built_directories.push(directory),
                None => patterns.push(path.clone()),
            },
            Input::Mapped(mapping) => local_mappings.push(mapping),
            // `Input::Task` is rewritten to the producer's declared output
            // paths during manifest expansion. One that survives to here is
            // a reference nothing could resolve, so there is no content to
            // hash and no honest key.
            Input::Task(_) => {
                tracing::debug!(
                    task = %task_name,
                    "skipping cache: task uses an unresolvable task-output input"
                );
                return Ok(skipped(CacheSkipReason::NonPathRef, None));
            }
            // A file reference is bound to the directory its anchor means
            // when a graph is built, and the executor refuses one that was
            // not. One that survives to here has no files to hash.
            Input::Files(_) => {
                tracing::debug!(
                    task = %task_name,
                    "skipping cache: task has a file reference no graph bound"
                );
                return Ok(skipped(CacheSkipReason::NonPathRef, None));
            }
        }
    }

    let input_context = InputResolutionContext {
        hasher: HasherRoot::of(cache),
        project_root,
        task_name,
    };
    let mut hashed = if patterns.is_empty() {
        Vec::new()
    } else {
        match resolve_hashed_inputs(input_context, &patterns).await? {
            ResolveOutcome::Resolved(h) => h,
            ResolveOutcome::Skipped(reason) => return Ok(skipped(reason, None)),
        }
    };
    hashed.extend(built_directories);

    // Path inputs are declared relative to the project and move to where the
    // project sits in the frame. A mapped input already names its place in
    // the frame, so it is resolved there and never prefixed again.
    let mut hashed = frame.place_project_inputs(hashed);
    let mapped_frame = MappedFrame {
        cache,
        module_root,
        task_name,
        roots,
    };
    for mapping in local_mappings {
        match mapped_frame.resolve(mapping).await? {
            ResolveOutcome::Resolved(mapped) => hashed.extend(mapped),
            ResolveOutcome::Skipped(reason) => return Ok(skipped(reason, None)),
        }
    }
    // Every input of the action is known now, so a link can be kept when
    // what it points at is one of them; see `cuenv_vcs::preserve_covered_links`.
    // A task staged into an execution root must have what a link points at,
    // or it gets a copy it never declared.
    let uncovered = if task.sandbox().uses_exec_root() {
        Uncovered::Refuse
    } else {
        Uncovered::Follow
    };
    let mut hashed = preserve_covered_links(hashed, uncovered).map_err(|link| {
        Error::configuration(format!(
            "Task '{task_name}': {link}; declare what it points at: the task that builds it \
             through `outputFiles`, a file of another project through `<pkg>.#Files`, or a file \
             of the module through `schema.#ModuleFiles & {{paths: [...]}}`"
        ))
    })?;
    let input_root_digest = match build_input_root_digest(&hashed) {
        Ok(digest) => digest,
        Err(InputRootError::Collision(path)) => {
            tracing::warn!(
                task = %task_name,
                path,
                "skipping cache: two inputs map to the same workspace path"
            );
            return Ok(skipped(CacheSkipReason::InputCollision { path }, None));
        }
        Err(InputRootError::Failed(error)) => return Err(error),
    };
    // Two declarations may name one file: a glob that covers what a task
    // output stages where it was produced, say. The input root holds it
    // once, and so does the snapshot an exec root is materialized from:
    // staging it a second time would write over a read-only copy.
    let mut staged = BTreeSet::new();
    hashed.retain(|input| staged.insert(input.relative_path.clone()));

    let execution = ResolvedExecution {
        inputs: hashed,
        working_directory: PathBuf::from(&working_directory),
    };

    if let Some(reason) = &cache.cache_disabled_reason {
        tracing::debug!(task = %task_name, reason, "skipping cache");
        return Ok(skipped(
            CacheSkipReason::Disabled {
                reason: Some(reason.clone()),
            },
            Some(execution),
        ));
    }

    if cuenv_core::runtime::task_runtime_override(task, cache.project_runtime.as_ref()).is_some() {
        tracing::debug!(task = %task_name, "skipping cache: the task has its own runtime");
        return Ok(skipped(
            CacheSkipReason::Disabled {
                reason: Some(
                    "the task declares a runtime of its own, which no lock entry covers"
                        .to_string(),
                ),
            },
            Some(execution),
        ));
    }

    let policy = effective_policy(cache, task);
    if !policy.mode.allows_read() && !policy.mode.allows_write() {
        tracing::debug!(task = %task_name, "skipping cache: task cache mode is never");
        return Ok(skipped(CacheSkipReason::NeverMode, Some(execution)));
    }
    if task.inputs.is_empty() {
        return Ok(skipped(CacheSkipReason::EmptyInputs, Some(execution)));
    }
    if execution.inputs.is_empty() {
        tracing::debug!(
            task = %task_name,
            "skipping cache: declared path inputs resolved to no files"
        );
        return Ok(skipped(CacheSkipReason::NoResolvedInputs, Some(execution)));
    }
    // The executor resolves a task's own `env` into `environment` before the
    // key is built, so the key covers the values the process receives
    // (secrets as salted fingerprints). A caller that did not, or a host
    // passthrough the host does not set, leaves a name the key cannot see:
    // skip rather than key on a fraction of the environment.
    let unresolved = task
        .env
        .keys()
        .filter(|name| !environment.contains(name))
        .count();
    if unresolved > 0 {
        tracing::debug!(
            task = %task_name,
            unresolved,
            "skipping cache: task-level environment entries were not resolved into the action environment"
        );
        return Ok(skipped(CacheSkipReason::RuntimeEnv, Some(execution)));
    }

    let environment_variables = match environment
        .action_environment(task.env_passthrough(), cache.secret_salt.as_deref())
    {
        ActionEnvironment::Ready(environment_variables) => environment_variables,
        ActionEnvironment::SecretsWithoutSalt { names } => {
            tracing::debug!(
                task = %task_name,
                secrets = ?names,
                "skipping cache: secret-derived environment values and no CUENV_SECRET_SALT"
            );
            return Ok(skipped(
                CacheSkipReason::SecretsWithoutCacheSalt,
                Some(execution),
            ));
        }
    };
    let contains_secrets = !environment.secret_names().is_empty();

    let command_spec = command_spec_in_sandbox(task, environment, effective_sandbox)?;
    let mut arguments = Vec::with_capacity(1 + command_spec.args.len());
    arguments.push(command_spec.program);
    arguments.extend(command_spec.args);

    let command = Command {
        arguments,
        environment_variables,
        output_files: task.outputs.clone(),
        output_directories: Vec::new(),
        working_directory: working_directory.clone(),
    };
    let cache_writer = TaskCacheWriter { cache, task_name };
    let Some(command_digest) = cache_writer.store_message(&command, "command").await else {
        return Ok(store_unwritable(execution));
    };

    let mut platform_properties = BTreeMap::new();
    platform_properties.insert("os".to_string(), std::env::consts::OS.to_string());
    platform_properties.insert("arch".to_string(), std::env::consts::ARCH.to_string());
    platform_properties.insert(
        "cuenv.sandbox".to_string(),
        effective_sandbox.key_value().to_string(),
    );
    if let Some(proof) = effective_sandbox.strict_proof() {
        platform_properties.insert(
            "cuenv.sandbox.policy".to_string(),
            proof.policy_digest.clone(),
        );
        if proof.network_enforced {
            platform_properties.insert("cuenv.network".to_string(), "disabled".to_string());
        }
    }
    if let Some(timeout) = task.timeout.as_deref() {
        // A cached success produced with a long timeout must not bypass a
        // shorter timeout configured later. REAPI models timeout on Action;
        // until the internal Action DTO carries that field, include the
        // normalized declaration in the action platform identity.
        platform_properties.insert("cuenv.timeout".to_string(), timeout.trim().to_string());
    }
    for (key, value) in &cache.runtime_identity_properties {
        platform_properties.insert(key.clone(), value.clone());
    }

    let action = Action {
        command_digest: command_digest.clone(),
        input_root_digest,
        platform: Platform {
            properties: platform_properties,
        },
        action_semantics_version: cache.action_semantics_version,
    };
    let Some(digest) = cache_writer.store_message(&action, "action").await else {
        return Ok(store_unwritable(execution));
    };

    Ok(CacheOutcome::Eligible(Box::new(EligibleAction {
        action,
        digest,
        command,
        command_digest,
        contains_secrets,
        inputs: execution.inputs,
        working_directory: execution.working_directory,
    })))
}

/// Store a message in the CAS and return its digest, or `None` if the store
/// would not take it.
///
/// The digest is what the cache is keyed on; storing the message it was
/// computed from is what makes a key explicable afterwards. Without the blob,
/// a miss can only be reported ("these digests differ"), never explained
/// ("this environment variable changed").
///
/// A store that cannot be written — read-only, full, wrong permissions —
/// disables caching for the task rather than failing it. Cache eligibility
/// must never decide whether a user's command runs.
struct TaskCacheWriter<'cache> {
    cache: &'cache TaskCacheConfig,
    task_name: &'cache str,
}

impl TaskCacheWriter<'_> {
    async fn store_message(
        &self,
        message: &(impl CanonicalMessage + Sync),
        kind: &str,
    ) -> Option<Digest> {
        let bytes = match cuenv_cas::canonical_bytes(message) {
            Ok(bytes) => bytes,
            Err(error) => {
                tracing::warn!(task = %self.task_name, kind, %error, "skipping cache: canonical encode failed");
                return None;
            }
        };
        match self.cache.cas.put_bytes(&bytes).await {
            Ok(digest) => Some(digest),
            Err(error) => {
                tracing::warn!(task = %self.task_name, kind, %error, "skipping cache: cannot write to the blob store");
                None
            }
        }
    }
}

/// The skip reported when the blob store will not accept a write.
fn store_unwritable(execution: ResolvedExecution) -> CacheOutcome {
    skipped(
        CacheSkipReason::Disabled {
            reason: Some("cache store is not writable".to_string()),
        },
        Some(execution),
    )
}

fn skipped(reason: CacheSkipReason, execution: Option<ResolvedExecution>) -> CacheOutcome {
    CacheOutcome::Skipped { reason, execution }
}

/// Internal outcome from input resolution, distinguishing skip reasons.
enum ResolveOutcome {
    Resolved(Vec<HashedInput>),
    Skipped(CacheSkipReason),
}

/// A file hasher and the directory it resolves patterns against.
#[derive(Clone, Copy)]
pub(crate) struct HasherRoot<'hasher> {
    pub(crate) hasher: &'hasher dyn VcsHasher,
    pub(crate) root: &'hasher Path,
}

impl<'cache> HasherRoot<'cache> {
    /// The hasher the task cache uses.
    pub(crate) fn of(cache: &'cache TaskCacheConfig) -> Self {
        Self {
            hasher: cache.vcs_hasher.as_ref(),
            root: &cache.vcs_hasher_root,
        }
    }
}

#[derive(Clone, Copy)]
struct InputResolutionContext<'input> {
    hasher: HasherRoot<'input>,
    project_root: &'input Path,
    task_name: &'input str,
}

/// Which files a task's path inputs name.
pub(crate) struct InputPaths<'input> {
    pub(crate) task_name: &'input str,
    pub(crate) patterns: &'input [String],
    pub(crate) project_root: &'input Path,
}

/// The files the path `patterns` of a task resolve to, relative to the
/// project, sorted. The resolution is the one the action key and the staging
/// of an execution root use.
///
/// # Errors
///
/// Returns an error when the inputs cannot be resolved: unlike the action
/// key, which then skips caching, a caller that needs the files cannot go on.
pub(crate) async fn resolve_input_paths(
    request: InputPaths<'_>,
    hasher: HasherRoot<'_>,
) -> Result<Vec<PathBuf>> {
    let InputPaths {
        task_name,
        patterns,
        project_root,
    } = request;
    let context = InputResolutionContext {
        hasher,
        project_root,
        task_name,
    };
    match resolve_hashed_inputs(context, patterns).await? {
        ResolveOutcome::Resolved(inputs) => {
            let mut files: Vec<PathBuf> = inputs
                .into_iter()
                .map(|input| input.relative_path)
                .collect();
            files.sort();
            files.dedup();
            Ok(files)
        }
        ResolveOutcome::Skipped(reason) => Err(Error::configuration(format!(
            "task '{task_name}': its inputs cannot be resolved ({reason})"
        ))),
    }
}

async fn resolve_hashed_inputs(
    context: InputResolutionContext<'_>,
    patterns: &[String],
) -> Result<ResolveOutcome> {
    let InputResolutionContext {
        hasher,
        project_root,
        task_name,
    } = context;
    let prefixed_patterns =
        match prefix_patterns_for_hasher_root(patterns, project_root, hasher.root) {
            Ok(prefixed_patterns) => prefixed_patterns,
            Err(error) => {
                tracing::warn!(
                    task = %task_name,
                    project_root = %project_root.display(),
                    hasher_root = %hasher.root.display(),
                    error = %error,
                    "skipping cache: cannot map task inputs to cache hasher root"
                );
                return Ok(ResolveOutcome::Skipped(CacheSkipReason::HasherRootMismatch));
            }
        };

    let hashed = match hasher
        .hasher
        .resolve_and_hash_with(&prefixed_patterns, WalkOptions::preserving_links())
        .await
    {
        Ok(hashed) => hashed,
        Err(error) => {
            tracing::warn!(
                task = %task_name,
                error = %error,
                "skipping cache: input hashing failed"
            );
            return Ok(ResolveOutcome::Skipped(CacheSkipReason::HashFailed {
                reason: error.to_string(),
            }));
        }
    };

    let rebased = match rebase_hashed_inputs_for_project_root(hashed, project_root, hasher.root) {
        Ok(rebased) => rebased,
        Err(error) => {
            tracing::warn!(
                task = %task_name,
                project_root = %project_root.display(),
                hasher_root = %hasher.root.display(),
                error = %error,
                "skipping cache: hashed inputs escaped task project root"
            );
            return Ok(ResolveOutcome::Skipped(CacheSkipReason::HasherRootMismatch));
        }
    };

    Ok(ResolveOutcome::Resolved(rebased))
}

/// An input that is exactly a directory a task of this run built, as an input
/// named by the digest the directory was stored under.
///
/// Anything else, a glob or a path inside such a directory included, is
/// walked as usual. The result's paths are relative to the project, like those
/// of a walked input.
fn built_directory(
    roots: &OutputRoots,
    project_root: &Path,
    declared: &str,
) -> Option<HashedInput> {
    if looks_like_glob(declared) {
        return None;
    }
    let relative: PathBuf = Path::new(declared.trim())
        .components()
        .filter(|component| !matches!(component, Component::CurDir))
        .collect();
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return None;
    }
    let absolute = project_root.join(&relative);
    let root = roots.get(&absolute)?;
    Some(HashedInput {
        relative_path: relative,
        absolute_path: absolute,
        sha256: root.hash.clone(),
        size: root.size_bytes,
        is_executable: false,
        link_target: None,
        tree: Some(root),
    })
}

/// Resolves [`MappedInput`]s, whose paths are relative to the CUE module
/// root, in the frame of the action: relative to the hasher root.
struct MappedFrame<'mapped> {
    cache: &'mapped TaskCacheConfig,
    /// Root of the CUE module of the project that owns the task.
    module_root: &'mapped Path,
    task_name: &'mapped str,
    /// The directories tasks of this run built.
    roots: &'mapped OutputRoots,
}

impl MappedFrame<'_> {
    /// A mapped input that is exactly the output a task of this run declared
    /// and left only directories for, named by the digests they were stored
    /// under rather than walked.
    fn built_directories(&self, source: &Path) -> Option<Vec<HashedInput>> {
        let declared = self
            .roots
            .declared(&self.cache.vcs_hasher_root.join(source))?;
        declared
            .into_iter()
            .map(|built| {
                let relative = built
                    .path
                    .strip_prefix(&self.cache.vcs_hasher_root)
                    .ok()?
                    .to_path_buf();
                Some(HashedInput {
                    relative_path: relative,
                    absolute_path: built.path,
                    sha256: built.root.hash.clone(),
                    size: built.root.size_bytes,
                    is_executable: false,
                    link_target: None,
                    tree: Some(built.root),
                })
            })
            .collect()
    }

    /// Hash the files `mapping` names and place them at its destination.
    ///
    /// `source` bounds where its matches live; everything below its literal
    /// prefix is reproduced under `destination`, so a directory keeps its
    /// structure. Both are rebased by where the module root lies under the
    /// hasher root, which is the VCS workspace when there is one. A module
    /// the hasher cannot see, or a path that leaves the hasher root, has no
    /// place in the frame: the input is reported as unresolvable and never
    /// dropped.
    ///
    /// The path of a file reference (one with an `anchor`) is resolved in
    /// the real directories of the repository only, must select at least
    /// one file, and every file it selects must lie beneath its anchor. A
    /// graph checked all of that when it bound the reference; a file
    /// reference that no longer holds is an error, not a cache skip,
    /// because the files the task reads are not the ones it declared.
    async fn resolve(&self, mapping: &MappedInput) -> Result<ResolveOutcome> {
        let hasher_root = &self.cache.vcs_hasher_root;
        let placed = self
            .module_root
            .strip_prefix(hasher_root)
            .ok()
            .and_then(|module| {
                Some((
                    frame_path(&module.join(&mapping.source))?,
                    frame_path(&module.join(&mapping.destination))?,
                    match &mapping.anchor {
                        Some(anchor) => Some(frame_path(&module.join(anchor))?),
                        None => None,
                    },
                ))
            });
        let Some((source, destination, anchor)) = placed else {
            tracing::warn!(
                task = %self.task_name,
                source = mapping.source,
                destination = mapping.destination,
                module_root = %self.module_root.display(),
                hasher_root = %hasher_root.display(),
                "skipping cache: a mapped input lies outside the cache hasher root"
            );
            return Ok(ResolveOutcome::Skipped(CacheSkipReason::HasherRootMismatch));
        };

        let pattern = path_to_forward_slashes(&source);
        if anchor.is_none()
            && !mapping.relocates()
            && let Some(built) = self.built_directories(&source)
        {
            return Ok(ResolveOutcome::Resolved(built));
        }
        let walk = if anchor.is_some() {
            WalkOptions::real_directories()
        } else {
            WalkOptions::preserving_links()
        };
        let hashed = match self
            .cache
            .vcs_hasher
            .resolve_and_hash_with(std::slice::from_ref(&pattern), walk)
            .await
        {
            Ok(hashed) => hashed,
            Err(error) if anchor.is_some() => {
                return Err(Error::configuration(format!(
                    "Task '{}' cannot read the file reference path '{pattern}': {error}",
                    self.task_name
                )));
            }
            Err(error) => {
                tracing::warn!(
                    task = %self.task_name,
                    error = %error,
                    "skipping cache: input hashing failed"
                );
                return Ok(ResolveOutcome::Skipped(CacheSkipReason::HashFailed {
                    reason: error.to_string(),
                }));
            }
        };
        if let Some(anchor) = &anchor {
            check_anchored_files(AnchoredFiles {
                task_name: self.task_name,
                pattern: &pattern,
                anchor,
                hashed: &hashed,
            })?;
        }

        let base = literal_prefix(&path_to_forward_slashes(&source));
        Ok(ResolveOutcome::Resolved(
            hashed
                .into_iter()
                .map(|input| {
                    let below_base = input
                        .relative_path
                        .strip_prefix(&base)
                        .unwrap_or(input.relative_path.as_path());
                    let relative_path = if below_base.as_os_str().is_empty() {
                        destination.clone()
                    } else {
                        destination.join(below_base)
                    };
                    HashedInput {
                        relative_path,
                        ..input
                    }
                })
                .collect(),
        ))
    }
}

/// The files one path of a file reference resolved to.
#[derive(Clone, Copy)]
struct AnchoredFiles<'files> {
    task_name: &'files str,
    /// The path, in the frame of the action.
    pattern: &'files str,
    /// The anchor's directory, in the frame of the action.
    anchor: &'files Path,
    hashed: &'files [HashedInput],
}

/// Every path of a file reference selects at least one file, and every
/// file it selects lies beneath its anchor: a glob can expand to an escape
/// no pattern check sees (`{..,x}/y`).
fn check_anchored_files(files: AnchoredFiles<'_>) -> Result<()> {
    let AnchoredFiles {
        task_name,
        pattern,
        anchor,
        hashed,
    } = files;
    if hashed.is_empty() {
        return Err(Error::configuration(format!(
            "Task '{task_name}' reads '{pattern}' through a file reference, and it matches no \
             file: fix or remove the path"
        )));
    }
    let escaped = hashed.iter().find(|input| {
        !input.relative_path.starts_with(anchor)
            || input
                .relative_path
                .components()
                .any(|component| !matches!(component, Component::Normal(_)))
    });
    if let Some(escaped) = escaped {
        return Err(Error::configuration(format!(
            "Task '{task_name}' reads '{pattern}' through a file reference, which resolves to \
             '{}' outside '{}'",
            escaped.relative_path.display(),
            anchor.display()
        )));
    }
    Ok(())
}

/// A path in the frame of an action, without `.` and `..`; `None` when it
/// is absolute or leaves the frame.
fn frame_path(path: &Path) -> Option<PathBuf> {
    path.components()
        .try_fold(PathBuf::new(), |mut normalized, component| {
            match component {
                Component::CurDir => {}
                Component::Normal(part) => normalized.push(part),
                Component::ParentDir => {
                    if !normalized.pop() {
                        return None;
                    }
                }
                Component::RootDir | Component::Prefix(_) => return None,
            }
            Some(normalized)
        })
}

/// Query the action cache for a previous result.
///
/// Anything wrong with what the store holds — an unreadable store, an entry
/// naming outputs the task does not declare, blobs that are missing or cannot
/// be checked — is a miss, not a failure. The entry may have come from a
/// shared cache, and one bad entry there must not stop every consumer from
/// running the task.
///
/// # Errors
///
/// Returns an error only when the task's own `cache.maxAge` cannot be parsed.
pub async fn lookup(
    cache: &TaskCacheConfig,
    action_digest: &Digest,
    task: &Task,
) -> Result<Option<ActionResult>> {
    Ok(lookup_with_source(cache, action_digest, task)
        .await?
        .map(|(result, _)| result))
}

/// Look up a viable result and the cache tier that supplied it.
///
/// # Errors
/// Returns an error if the cache policy cannot be evaluated.
pub async fn lookup_with_source(
    cache: &TaskCacheConfig,
    action_digest: &Digest,
    task: &Task,
) -> Result<Option<(ActionResult, CacheSource)>> {
    let policy = effective_policy(cache, task);
    if !policy.mode.allows_read() {
        return Ok(None);
    }

    let (result, source) = match cache.action_cache.lookup_with_source(action_digest).await {
        Ok(Some(result)) => result,
        Ok(None) => return Ok(None),
        Err(error) => {
            tracing::warn!(action = %action_digest, %error, "action cache lookup failed; treating as a miss");
            return Ok(None);
        }
    };

    if result.exit_code != 0 {
        tracing::warn!(
            action = %action_digest,
            exit_code = result.exit_code,
            "ignoring invalid cached result with non-zero exit code"
        );
        return Ok(None);
    }

    if is_expired(&result, policy.max_age.as_deref())? {
        tracing::debug!(
            action = %action_digest,
            max_age = ?policy.max_age,
            "cache entry expired"
        );
        return Ok(None);
    }

    if let Err(error) = validate_cached_result(task, &result) {
        tracing::warn!(action = %action_digest, %error, "ignoring invalid cached result");
        return Ok(None);
    }

    // An output directory that can be named by its root digest is checked
    // only as far as the blobs that name it. Whether every file under it is
    // there is found out when it is restored or staged, and a hit that cannot
    // be restored is run instead, as always. Walking it here would cost a
    // store lookup per file on every run, to protect a restore that the usual
    // run never makes.
    let named_by_root = result
        .output_directories
        .iter()
        .all(|directory| directory.root_directory_digest.is_some());
    let integrity = if named_by_root {
        cuenv_cas::missing_top_level_blobs(cache.cas.as_ref(), &result).await
    } else {
        cuenv_cas::missing_blobs(cache.cas.as_ref(), &result).await
    };
    let missing = match integrity {
        Ok(missing) => missing,
        Err(error) => {
            tracing::warn!(
                action = %action_digest,
                %error,
                "could not verify cached result blobs; treating as a miss"
            );
            return Ok(None);
        }
    };
    if !missing.is_empty() {
        tracing::warn!(
            action = %action_digest,
            missing = ?missing,
            "ignoring action cache result with missing blobs"
        );
        return Ok(None);
    }

    // A result from outside this machine names each output directory by its
    // tree and by its root digest. Agreement is checked before the result is
    // used or kept: otherwise the workspace and the consumers of the output
    // could be given different contents. One tree blob is read per directory.
    if source == CacheSource::Remote {
        match cuenv_cas::inconsistent_roots(cache.cas.as_ref(), &result).await {
            Ok(inconsistent) if inconsistent.is_empty() => {}
            Ok(inconsistent) => {
                tracing::warn!(
                    action = %action_digest,
                    directories = ?inconsistent,
                    "ignoring action cache result whose tree and root digest disagree"
                );
                return Ok(None);
            }
            Err(error) => {
                tracing::warn!(
                    action = %action_digest,
                    %error,
                    "could not check cached result trees; treating as a miss"
                );
                return Ok(None);
            }
        }
    }

    Ok(Some((result, source)))
}

fn validate_cached_result(task: &Task, result: &ActionResult) -> Result<()> {
    let mut paths = BTreeSet::new();
    let output_paths = result
        .output_files
        .iter()
        .map(|output| output.path.as_str())
        .chain(
            result
                .output_directories
                .iter()
                .map(|output| output.path.as_str()),
        );
    for path in output_paths {
        let relative = safe_output_path(path)?;
        if paths.iter().any(|existing: &PathBuf| {
            existing.starts_with(&relative) || relative.starts_with(existing)
        }) {
            return Err(cuenv_core::Error::configuration(format!(
                "cached result contains overlapping output path '{}'",
                relative.display()
            )));
        }
        paths.insert(relative.clone());
        if !task
            .outputs
            .iter()
            .any(|declaration| output_declaration_matches(declaration, &relative))
        {
            return Err(cuenv_core::Error::configuration(format!(
                "cached result contains undeclared output '{}'",
                relative.display()
            )));
        }
    }
    Ok(())
}

fn output_declaration_matches(declaration: &str, relative: &Path) -> bool {
    let declaration = declaration.trim();
    if declaration.is_empty() {
        return false;
    }
    if looks_like_glob(declaration) {
        return Glob::new(declaration).is_ok_and(|glob| glob.compile_matcher().is_match(relative));
    }
    let declared = Path::new(declaration);
    relative == declared || relative.starts_with(declared)
}

/// Materialize a cache hit's outputs into `workdir`.
///
/// Returns `(stdout, stderr, exit_code)` reconstructed from the CAS so the
/// caller can build a `TaskResult` without having executed the task.
///
/// # Errors
///
/// Propagates any error from the [`Cas`] when fetching blobs or restoring
/// output permissions.
pub async fn materialize_hit(
    cache: &TaskCacheConfig,
    input: MaterializeOutputs<'_>,
) -> Result<(String, String, i32)> {
    let result = input.result;
    let stdout = if let Some(digest) = &result.stdout_digest {
        let bytes = cache
            .cas
            .get(digest)
            .await
            .map_err(|e| cuenv_core::Error::configuration(format!("cas get stdout: {e}")))?;
        String::from_utf8_lossy(&bytes).into_owned()
    } else {
        String::new()
    };

    let stderr = if let Some(digest) = &result.stderr_digest {
        let bytes = cache
            .cas
            .get(digest)
            .await
            .map_err(|e| cuenv_core::Error::configuration(format!("cas get stderr: {e}")))?;
        String::from_utf8_lossy(&bytes).into_owned()
    } else {
        String::new()
    };

    // No workspace path is touched until every stream and output blob has
    // been fetched and verified into staging.
    materialize_outputs(cache, input).await?;

    Ok((stdout, stderr, result.exit_code))
}

/// Cache output data and its destination workspace.
#[derive(Clone, Copy)]
pub struct MaterializeOutputs<'output> {
    /// Workspace into which cached files are restored.
    pub workdir: &'output Path,
    /// Task whose declared outputs constrain restoration.
    pub task: &'output Task,
    /// Verified result to materialize.
    pub result: &'output ActionResult,
}

/// Restore a cache hit's output files, staging them first.
///
/// Every blob is fetched and digest-verified into a staging directory inside
/// `workdir` before anything replaces a real file. A missing or corrupt blob
/// therefore aborts before the workspace is touched, instead of leaving half
/// the outputs from the cached run and half from whatever was there before.
///
/// Full atomicity would need a directory swap, which is not available when
/// outputs land in a tree that holds unrelated files. What this does
/// guarantee is that the fallible work — fetching, verifying, setting modes —
/// happens entirely in staging, and the commit phase is renames within one
/// filesystem.
async fn materialize_outputs(cache: &TaskCacheConfig, input: MaterializeOutputs<'_>) -> Result<()> {
    let MaterializeOutputs {
        workdir,
        task,
        result,
    } = input;
    if result.output_files.is_empty()
        && result.output_directories.is_empty()
        && task.outputs.is_empty()
    {
        return Ok(());
    }

    let ledger = super::output_ledger::OutputLedger::new(&cache.cache_root);
    let mut existing = owned_outputs(&ledger, workdir, task)?;
    let staging = super::exec_root::ScratchDir::create(workdir)?;
    let mut resolved =
        Vec::with_capacity(result.output_files.len() + result.output_directories.len());

    // A directory already in place and stamped as written from this very tree
    // is left alone: restoring it would write every file of it again, to leave
    // what is there exactly as it is.
    let stamps = OutputStamps::new(&cache.cache_root);
    let mut in_place = Vec::new();
    for output_directory in &result.output_directories {
        let relative = safe_output_path(&output_directory.path)?;
        if stamps.is_current(&workdir.join(&relative), &output_directory.tree_digest) {
            tracing::debug!(
                output = %relative.display(),
                "output directory is already what the cache holds; not restoring it"
            );
            in_place.push(relative);
        }
    }
    existing.retain(|path| !in_place.iter().any(|kept| path.starts_with(kept)));

    for output_file in &result.output_files {
        let relative = safe_output_path(&output_file.path)?;
        let staged_path = staging.path().join(&relative);
        create_parent_dir(&staged_path)?;
        cache
            .cas
            .get_to_file(&output_file.digest, &staged_path)
            .await
            .map_err(|e| cuenv_core::Error::configuration(format!("cas get output: {e}")))?;
        set_executable_if_needed(&staged_path, output_file)?;
        secure_workspace_destination(workdir, &relative)?;
        resolved.push(relative);
    }

    for output_directory in &result.output_directories {
        let relative = safe_output_path(&output_directory.path)?;
        if in_place.contains(&relative) {
            continue;
        }
        let staged_path = staging.path().join(&relative);
        create_parent_dir(&staged_path)?;
        cuenv_cas::TreeStore::new(cache.cas.as_ref(), output_links(&relative))
            .materialize_output(&output_directory.tree_digest, &staged_path)
            .await
            .map_err(|e| {
                cuenv_core::Error::configuration(format!("cas get output directory: {e}"))
            })?;
        secure_workspace_destination(workdir, &relative)?;
        resolved.push(relative);
    }

    super::exec_root::commit_staged_outputs(
        staging.path(),
        workdir,
        super::exec_root::OutputPaths {
            resolved: &resolved,
            existing: &existing,
            cache_root: &cache.cache_root,
        },
    )?;
    for output_directory in &result.output_directories {
        stamps.record(
            &workdir.join(safe_output_path(&output_directory.path)?),
            &output_directory.tree_digest,
        );
    }
    resolved.extend(in_place);
    ledger.record(workdir, &task.outputs, &resolved);
    Ok(())
}

/// The links an output directory may hold.
///
/// A link may point anywhere inside the working directory, and nowhere else:
/// the output's own path says how many directories lie between it and the
/// working directory's root. A workspace member's `node_modules` links to a
/// sibling package, which lies two levels up.
fn output_links(output: &Path) -> cuenv_cas::LinkPolicy {
    cuenv_cas::LinkPolicy::within_ancestors(output.components().count())
}

/// Reject a cached output path that would escape the working directory.
///
/// Output paths come out of the action cache, which in a shared-cache
/// deployment means they come from whoever last wrote the entry. A path like
/// `../../.ssh/authorized_keys` must never be joined onto the workspace root.
fn safe_output_path(path: &str) -> Result<PathBuf> {
    let reject = || {
        cuenv_core::Error::configuration(format!(
            "refusing to materialize cached output '{path}': \
             output paths must be relative and stay inside the working directory"
        ))
    };

    let mut normalized = PathBuf::new();
    for component in Path::new(path).components() {
        match component {
            // `.` carries no meaning once the path is rebuilt component-wise.
            Component::CurDir => {}
            Component::Normal(part) => normalized.push(part),
            // `..`, `/` and Windows prefixes all escape the working directory.
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(reject());
            }
        }
    }

    if normalized.as_os_str().is_empty() {
        return Err(reject());
    }
    Ok(normalized)
}

fn create_parent_dir(path: &Path) -> Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    std::fs::create_dir_all(parent).map_err(|e| {
        cuenv_core::Error::configuration(format!("create output parent {}: {e}", parent.display()))
    })
}

fn secure_workspace_destination(workdir: &Path, relative: &Path) -> Result<PathBuf> {
    let metadata = std::fs::symlink_metadata(workdir).map_err(|error| {
        cuenv_core::Error::configuration(format!(
            "inspect cached-output workdir '{}': {error}",
            workdir.display()
        ))
    })?;
    if metadata.file_type().is_symlink() {
        return Err(cuenv_core::Error::configuration(format!(
            "refusing to install cached output into symlink workdir '{}'",
            workdir.display()
        )));
    }
    let destination = workdir.join(relative);
    let mut current = workdir.to_path_buf();
    let mut components = relative.components().peekable();
    while let Some(component) = components.next() {
        let Component::Normal(name) = component else {
            continue;
        };
        current.push(name);
        if components.peek().is_none() {
            break;
        }
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(cuenv_core::Error::configuration(format!(
                    "refusing to install cached output through symlink parent '{}'",
                    current.display()
                )));
            }
            Ok(metadata) if !metadata.is_dir() => break,
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => {
                return Err(cuenv_core::Error::configuration(format!(
                    "inspect cached output parent '{}': {error}",
                    current.display()
                )));
            }
        }
    }
    Ok(destination)
}

/// Persist a successful execution to the cache.
///
/// Failures are best-effort: callers should ignore the result so a cache-write
/// hiccup never fails the user's task.
///
/// # Errors
///
/// Returns an error if the [`Cas`] or [`ActionCache`] persistence fails.
pub async fn record(input: RecordInput<'_>) -> Result<()> {
    let resolved_outputs = collect_outputs(input.workdir, &input.task.outputs)?;
    record_resolved(input, &resolved_outputs).await.map(|_| ())
}

/// Persist a successful execution using an already-resolved output set.
///
/// The executor uses this after projecting the same set back to the
/// workspace, ensuring first-run and cache-hit output semantics agree.
/// Returns `Ok(Some(result))` when an `ActionResult` was persisted locally,
/// or `Ok(None)` when `exit_code != 0`.
///
/// # Errors
///
/// Returns an error if an output cannot be inspected, has a non-UTF-8 path,
/// or cannot be stored in the [`Cas`], or if the captured streams or the
/// [`ActionCache`] entry cannot be written.
pub async fn record_resolved(
    input: RecordInput<'_>,
    resolved_outputs: &[PathBuf],
) -> Result<Option<ActionResult>> {
    let RecordInput {
        cache,
        action_digest,
        workdir,
        task: _,
        stdout,
        stderr,
        exit_code,
        duration_ms,
    } = input;

    if exit_code != 0 {
        tracing::debug!(exit_code, "skipping cache write for non-zero exit code");
        return Ok(None);
    }

    let mut output_files = Vec::new();
    let mut output_directories = Vec::new();
    for relative_path in resolved_outputs {
        let absolute_path = workdir.join(relative_path);
        let metadata = std::fs::symlink_metadata(&absolute_path).map_err(|e| {
            cuenv_core::Error::configuration(format!(
                "inspect output {}: {e}",
                absolute_path.display()
            ))
        })?;
        if metadata.is_dir() {
            let built = cuenv_cas::TreeStore::new(cache.cas.as_ref(), output_links(relative_path))
                .build_output(&absolute_path)
                .await
                .map_err(|e| {
                    cuenv_core::Error::configuration(format!(
                        "cas put output directory {}: {e}",
                        absolute_path.display()
                    ))
                })?;
            output_directories.push(OutputDirectory {
                path: utf8_forward_slashes(relative_path)?,
                tree_digest: built.tree_digest,
                root_directory_digest: Some(built.root_directory_digest),
            });
        } else {
            let digest =
                cache.cas.put_file(&absolute_path).await.map_err(|e| {
                    cuenv_core::Error::configuration(format!("cas put output: {e}"))
                })?;
            output_files.push(OutputFile {
                path: utf8_forward_slashes(relative_path)?,
                digest,
                is_executable: is_executable(&absolute_path)?,
            });
        }
    }

    let redacted_stdout = cuenv_events::redact(stdout);
    let redacted_stderr = cuenv_events::redact(stderr);
    let stdout_digest = cache
        .cas
        .put_bytes(redacted_stdout.as_bytes())
        .await
        .map_err(|e| cuenv_core::Error::configuration(format!("cas put stdout: {e}")))?;
    let stderr_digest = cache
        .cas
        .put_bytes(redacted_stderr.as_bytes())
        .await
        .map_err(|e| cuenv_core::Error::configuration(format!("cas put stderr: {e}")))?;

    let result = ActionResult {
        output_files,
        output_directories,
        exit_code,
        stdout_digest: Some(stdout_digest),
        stderr_digest: Some(stderr_digest),
        execution_metadata: ExecutionMetadata {
            worker: "local".to_string(),
            duration_ms,
            created_at: chrono::Utc::now(),
        },
    };
    cache
        .action_cache
        .update(action_digest, &result)
        .await
        .map_err(|e| cuenv_core::Error::configuration(format!("action cache update: {e}")))?;
    Ok(Some(result))
}

fn is_expired(result: &ActionResult, max_age: Option<&str>) -> Result<bool> {
    let Some(spec) = max_age else {
        return Ok(false);
    };
    let max_age_duration = parse_max_age(spec)?;
    let Some(max_age_duration) = max_age_duration else {
        return Ok(false);
    };

    let now = chrono::Utc::now();
    let age = now.signed_duration_since(result.execution_metadata.created_at);
    if age < chrono::Duration::zero() {
        return Ok(true);
    }

    let age = age
        .to_std()
        .map_err(|e| cuenv_core::Error::configuration(format!("invalid cache age: {e}")))?;
    Ok(age > max_age_duration)
}

fn parse_max_age(spec: &str) -> Result<Option<Duration>> {
    let raw = spec.trim();
    if raw.is_empty() {
        return Err(cuenv_core::Error::configuration(
            "cache.maxAge must not be empty".to_string(),
        ));
    }
    if raw.eq_ignore_ascii_case("infinite")
        || raw.eq_ignore_ascii_case("inf")
        || raw.eq_ignore_ascii_case("never")
    {
        return Ok(None);
    }

    let digits_len = raw.bytes().take_while(|byte| byte.is_ascii_digit()).count();
    if digits_len == 0 || digits_len == raw.len() {
        return Err(cuenv_core::Error::configuration(format!(
            "invalid cache.maxAge '{raw}': expected <int><unit> (e.g. 30m, 1h)"
        )));
    }

    let quantity: u64 = raw[..digits_len].parse().map_err(|e| {
        cuenv_core::Error::configuration(format!("invalid cache.maxAge '{raw}': {e}"))
    })?;
    let unit = raw[digits_len..].trim().to_ascii_lowercase();

    let duration = match unit.as_str() {
        "ms" => Duration::from_millis(quantity),
        "s" => Duration::from_secs(quantity),
        "m" => Duration::from_secs(multiply_checked(quantity, 60, raw)?),
        "h" => Duration::from_secs(multiply_checked(quantity, 60 * 60, raw)?),
        "d" => Duration::from_secs(multiply_checked(quantity, 24 * 60 * 60, raw)?),
        _ => {
            return Err(cuenv_core::Error::configuration(format!(
                "invalid cache.maxAge unit in '{raw}': use ms|s|m|h|d|infinite"
            )));
        }
    };

    Ok(Some(duration))
}

fn multiply_checked(quantity: u64, factor: u64, raw: &str) -> Result<u64> {
    quantity.checked_mul(factor).ok_or_else(|| {
        cuenv_core::Error::configuration(format!("cache.maxAge '{raw}' is too large to represent"))
    })
}

#[derive(Default)]
struct InputDirectoryBuilder {
    files: BTreeMap<String, FileNode>,
    directories: BTreeMap<String, Self>,
    symlinks: BTreeMap<String, SymlinkNode>,
    /// Directories named by the digest of a directory already in the store,
    /// such as another task's output, which this builder never opens.
    stored: BTreeMap<String, Digest>,
}

/// Why an input root could not be built.
enum InputRootError {
    /// Two inputs claimed the same workspace path, named here.
    Collision(String),
    /// Anything else, propagated to the caller.
    Failed(cuenv_core::Error),
}

impl InputDirectoryBuilder {
    fn insert(&mut self, input: &HashedInput) -> std::result::Result<(), InputRootError> {
        let relative_path = &input.relative_path;
        let mut components = relative_path.components().peekable();
        let mut current = self;

        while let Some(component) = components.next() {
            let Component::Normal(name) = component else {
                return Err(InputRootError::Failed(cuenv_core::Error::configuration(
                    format!("invalid hashed input path '{}'", relative_path.display()),
                )));
            };

            let name = name.to_str().ok_or_else(|| {
                InputRootError::Failed(cuenv_core::Error::configuration(format!(
                    "REAPI input paths must be UTF-8: '{}'",
                    relative_path.display()
                )))
            })?;
            if components.peek().is_some() {
                if current.files.contains_key(name)
                    || current.symlinks.contains_key(name)
                    || current.stored.contains_key(name)
                {
                    return Err(InputRootError::Collision(path_to_forward_slashes(
                        relative_path,
                    )));
                }
                current = current.directories.entry(name.to_string()).or_default();
            } else if let Some(root) = &input.tree {
                let digest = Digest {
                    hash: root.hash.clone(),
                    size_bytes: root.size_bytes,
                };
                let claimed = match current.stored.get(name) {
                    Some(existing) => *existing != digest,
                    None => {
                        current.files.contains_key(name)
                            || current.symlinks.contains_key(name)
                            || current.directories.contains_key(name)
                    }
                };
                if claimed {
                    return Err(InputRootError::Collision(path_to_forward_slashes(
                        relative_path,
                    )));
                }
                current.stored.insert(name.to_string(), digest);
            } else if let Some(target) = &input.link_target {
                let link = SymlinkNode {
                    name: name.to_string(),
                    target: target.clone(),
                };
                // The same link declared twice is one input; a link cannot
                // share its name with a file or a directory.
                let claimed = match current.symlinks.get(name) {
                    Some(existing) => *existing != link,
                    None => {
                        current.files.contains_key(name)
                            || current.directories.contains_key(name)
                            || current.stored.contains_key(name)
                    }
                };
                if claimed {
                    return Err(InputRootError::Collision(path_to_forward_slashes(
                        relative_path,
                    )));
                }
                current.symlinks.insert(name.to_string(), link);
            } else {
                let file = FileNode {
                    name: name.to_string(),
                    digest: Digest {
                        hash: input.sha256.clone(),
                        size_bytes: input.size,
                    },
                    is_executable: input.is_executable,
                };
                // The same file declared twice (same place, bytes and mode)
                // is one input: a glob may cover what a task output stages
                // where it was produced. Anything else that claims the path
                // is ambiguous, and a file cannot also own a directory
                // prefix.
                let claimed = match current.files.get(name) {
                    Some(existing) => *existing != file,
                    None => {
                        current.directories.contains_key(name)
                            || current.symlinks.contains_key(name)
                            || current.stored.contains_key(name)
                    }
                };
                if claimed {
                    return Err(InputRootError::Collision(path_to_forward_slashes(
                        relative_path,
                    )));
                }
                current.files.insert(name.to_string(), file);
            }
        }

        Ok(())
    }

    /// The directory, its digest, and (when `messages` is given) every
    /// directory below it and then itself, as the messages the digests name.
    fn into_directory(
        self,
        mut messages: Option<&mut Vec<Directory>>,
    ) -> std::result::Result<(Directory, Digest), InputRootError> {
        let mut directories = Vec::with_capacity(self.directories.len() + self.stored.len());
        for (name, child) in self.directories {
            let (_, child_digest) = child.into_directory(messages.as_deref_mut())?;
            directories.push(DirectoryNode {
                name,
                digest: child_digest,
            });
        }
        directories.extend(
            self.stored
                .into_iter()
                .map(|(name, digest)| DirectoryNode { name, digest }),
        );
        directories.sort_by(|a, b| a.name.cmp(&b.name));

        let directory = Directory {
            files: self.files.into_values().collect(),
            directories,
            symlinks: self.symlinks.into_values().collect(),
        };
        let digest = cuenv_cas::digest_of(&directory).map_err(|e| {
            InputRootError::Failed(cuenv_core::Error::configuration(format!(
                "input root digest: {e}"
            )))
        })?;
        if let Some(messages) = messages {
            messages.push(directory.clone());
        }
        Ok((directory, digest))
    }
}

fn build_input_root_digest(hashed: &[HashedInput]) -> std::result::Result<Digest, InputRootError> {
    let mut builder = InputDirectoryBuilder::default();
    for input in hashed {
        builder.insert(input)?;
    }
    let (_, digest) = builder.into_directory(None)?;
    Ok(digest)
}

/// Keep what explains an action's input root: the directory messages its
/// digests name. The root digest alone says that two inputs differ; the
/// messages say where. They hold names, modes and digests, never file
/// contents.
///
/// Called when a result is recorded, so a hit pays nothing for it. A root
/// that does not come out as `expected` is not stored: it would explain a
/// different action.
pub(crate) async fn store_input_directories(
    cache: &TaskCacheConfig,
    inputs: &[HashedInput],
    expected: &Digest,
) {
    let mut builder = InputDirectoryBuilder::default();
    for input in inputs {
        if builder.insert(input).is_err() {
            return;
        }
    }
    let mut messages = Vec::new();
    match builder.into_directory(Some(&mut messages)) {
        Ok((_, root)) if &root == expected => {}
        _ => return,
    }
    for directory in &messages {
        match cuenv_cas::canonical_bytes(directory) {
            Ok(bytes) => {
                if let Err(error) = cache.cas.put_bytes(&bytes).await {
                    tracing::debug!(%error, "could not keep an input directory for inspection");
                    return;
                }
            }
            Err(error) => {
                tracing::debug!(%error, "could not encode an input directory for inspection");
                return;
            }
        }
    }
}

fn prefix_patterns_for_hasher_root(
    patterns: &[String],
    project_root: &Path,
    hasher_root: &Path,
) -> Result<Vec<String>> {
    let prefix = project_root.strip_prefix(hasher_root).map_err(|e| {
        cuenv_core::Error::configuration(format!(
            "project root '{}' is not under cache hasher root '{}': {e}",
            project_root.display(),
            hasher_root.display()
        ))
    })?;

    if prefix.as_os_str().is_empty() {
        return Ok(patterns.to_vec());
    }

    patterns
        .iter()
        .map(|pattern| {
            // A blank pattern means the project directory, as `.` does.
            utf8_forward_slashes(&prefix.join(pattern.trim()))
        })
        .collect()
}

fn rebase_hashed_inputs_for_project_root(
    hashed: Vec<HashedInput>,
    project_root: &Path,
    hasher_root: &Path,
) -> Result<Vec<HashedInput>> {
    let prefix = project_root.strip_prefix(hasher_root).map_err(|e| {
        cuenv_core::Error::configuration(format!(
            "project root '{}' is not under cache hasher root '{}': {e}",
            project_root.display(),
            hasher_root.display()
        ))
    })?;

    if prefix.as_os_str().is_empty() {
        return Ok(hashed);
    }

    hashed
        .into_iter()
        .map(|input| {
            let relative_path = input.relative_path.strip_prefix(prefix).map_err(|e| {
                cuenv_core::Error::configuration(format!(
                    "hashed input '{}' is not under task project root '{}': {e}",
                    input.relative_path.display(),
                    project_root.display()
                ))
            })?;

            Ok(HashedInput {
                relative_path: relative_path.to_path_buf(),
                ..input
            })
        })
        .collect()
}

/// The directory an action's paths are relative to.
///
/// It is the hasher's workspace root when the project lies inside it, and
/// the project root otherwise. In the latter case a task with inputs cannot
/// be hashed anyway, so the frame only has to place its working directory.
struct ActionFrame<'action> {
    root: &'action Path,
    /// Where the project sits inside `root`; empty when they coincide.
    project_prefix: &'action Path,
}

impl<'action> ActionFrame<'action> {
    fn new(project_root: &'action Path, hasher_root: &'action Path) -> Self {
        match project_root.strip_prefix(hasher_root) {
            Ok(project_prefix) => Self {
                root: hasher_root,
                project_prefix,
            },
            Err(_) => Self {
                root: project_root,
                project_prefix: Path::new(""),
            },
        }
    }

    /// Express `path` relative to the frame root, with forward slashes.
    ///
    /// Returns `None` when it lies outside the workspace. Falling back to the
    /// absolute path would bake `/home/<user>/…` into the action key and
    /// guarantee no other machine could reproduce it; declining to cache is
    /// the honest outcome.
    fn relative(&self, path: &Path) -> Option<String> {
        path.strip_prefix(self.root)
            .ok()
            .and_then(|relative| relative.to_str().map(|value| value.replace('\\', "/")))
    }

    /// Move project-relative inputs to where the project sits in the frame.
    fn place_project_inputs(&self, inputs: Vec<HashedInput>) -> Vec<HashedInput> {
        if self.project_prefix.as_os_str().is_empty() {
            return inputs;
        }
        inputs
            .into_iter()
            .map(|input| HashedInput {
                relative_path: self.project_prefix.join(&input.relative_path),
                ..input
            })
            .collect()
    }
}

/// The paths in `workdir` that a task's output declarations match and that the
/// task may remove when it no longer produces them.
///
/// A path named outright (`dist/app.js`) is the task's by declaration. A path
/// that only matches a pattern (`dist/*.js`) is the task's only if the output
/// ledger shows that the task wrote it and nobody changed it since: a file the
/// task never produced is somebody else's, however well it matches.
pub(crate) fn owned_outputs(
    ledger: &super::output_ledger::OutputLedger,
    workdir: &Path,
    task: &Task,
) -> Result<Vec<PathBuf>> {
    let matched = collect_outputs(workdir, &task.outputs)?;
    let named: Vec<PathBuf> = task
        .outputs
        .iter()
        .map(|pattern| pattern.trim())
        .filter(|pattern| !pattern.is_empty() && !looks_like_glob(pattern))
        .map(safe_output_path)
        .collect::<Result<_>>()?;
    let (by_name, by_pattern): (Vec<PathBuf>, Vec<PathBuf>) = matched
        .into_iter()
        .partition(|relative| named.contains(relative));
    let mut owned = by_name;
    owned.extend(ledger.unchanged_among(workdir, &task.outputs, &by_pattern));
    owned.sort();
    Ok(owned)
}

pub(crate) fn collect_outputs(workdir: &Path, patterns: &[String]) -> Result<Vec<PathBuf>> {
    if patterns.is_empty() {
        return Ok(Vec::new());
    }

    let mut builder = GlobSetBuilder::new();
    let mut effective_globs = Vec::with_capacity(patterns.len());
    let mut resolved = Vec::new();
    for pattern in patterns {
        let trimmed = pattern.trim();
        if trimmed.is_empty() {
            continue;
        }
        validate_output_pattern(trimmed)?;

        if !looks_like_glob(trimmed) {
            let relative = safe_output_path(trimmed)?;
            reject_output_symlink_ancestors(workdir, &relative)?;
            let absolute = workdir.join(&relative);
            match std::fs::symlink_metadata(&absolute) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    return Err(cuenv_core::Error::configuration(format!(
                        "declared output '{}' is a symlink; output symlinks are not supported",
                        relative.display()
                    )));
                }
                Ok(metadata) if metadata.is_file() || metadata.is_dir() => {
                    resolved.push(relative);
                }
                Ok(_) => {
                    return Err(cuenv_core::Error::configuration(format!(
                        "declared output '{}' is not a regular file or directory",
                        relative.display()
                    )));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(cuenv_core::Error::configuration(format!(
                        "inspect output '{}': {error}",
                        absolute.display()
                    )));
                }
            }
            continue;
        }

        let glob = Glob::new(trimmed).map_err(|e| {
            cuenv_core::Error::configuration(format!("invalid output glob '{trimmed}': {e}"))
        })?;
        builder.add(glob);
        effective_globs.push(trimmed.to_string());
    }

    if !effective_globs.is_empty() {
        let globset = builder.build().map_err(|e| {
            cuenv_core::Error::configuration(format!("failed to build output globset: {e}"))
        })?;

        for root in output_walk_roots(workdir, &effective_globs) {
            // A declared output that the task did not produce is ordinary.
            if !root.exists() {
                continue;
            }
            let relative_root = root.strip_prefix(workdir).map_err(|error| {
                cuenv_core::Error::configuration(format!(
                    "output walk root '{}' is outside workdir '{}': {error}",
                    root.display(),
                    workdir.display()
                ))
            })?;
            reject_output_symlink_ancestors(workdir, relative_root)?;

            let mut walker = WalkDir::new(&root)
                .follow_links(false)
                .into_iter()
                .filter_entry(|entry| !cuenv_vcs::is_scratch_dir(entry.path()));

            while let Some(entry) = walker.next() {
                let entry = entry.map_err(|e| {
                    cuenv_core::Error::configuration(format!(
                        "walk output tree {}: {e}",
                        root.display()
                    ))
                })?;
                let file_type = entry.file_type();
                if !file_type.is_symlink() && !file_type.is_file() && !file_type.is_dir() {
                    continue;
                }

                let relative = entry.path().strip_prefix(workdir).map_err(|e| {
                    cuenv_core::Error::configuration(format!(
                        "output path '{}' not under workdir '{}': {e}",
                        entry.path().display(),
                        workdir.display()
                    ))
                })?;
                let selected = !relative.as_os_str().is_empty() && globset.is_match(relative);
                if file_type.is_symlink() {
                    // A link is an output only inside a selected directory,
                    // where the directory's tree holds it. Selecting a link
                    // itself has no meaning.
                    if selected {
                        return Err(cuenv_core::Error::configuration(format!(
                            "output glob selects the symbolic link '{}'; name the directory \
                             that holds it instead",
                            entry.path().display()
                        )));
                    }
                    continue;
                }
                if selected {
                    resolved.push(relative.to_path_buf());
                    if file_type.is_dir() {
                        // The directory's tree holds what is below it, links
                        // included, so there is nothing to walk.
                        walker.skip_current_dir();
                    }
                }
            }
        }
    }

    resolved.sort();
    resolved.dedup();

    // If a directory itself is selected, its descendants are represented by
    // that directory's REAPI Tree and must not also appear as output files.
    let mut collapsed: Vec<PathBuf> = Vec::with_capacity(resolved.len());
    for path in resolved {
        if collapsed
            .iter()
            .any(|parent| path.starts_with(parent) && workdir.join(parent).is_dir())
        {
            continue;
        }
        collapsed.push(path);
    }
    Ok(collapsed)
}

fn validate_output_pattern(pattern: &str) -> Result<()> {
    if Path::new(pattern).components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) {
        return Err(cuenv_core::Error::configuration(format!(
            "output pattern must stay inside the task working directory: {pattern}"
        )));
    }
    Ok(())
}

fn reject_output_symlink_ancestors(workdir: &Path, relative: &Path) -> Result<()> {
    let workdir_metadata = std::fs::symlink_metadata(workdir).map_err(|error| {
        cuenv_core::Error::configuration(format!(
            "inspect output workdir '{}': {error}",
            workdir.display()
        ))
    })?;
    if workdir_metadata.file_type().is_symlink() {
        return Err(cuenv_core::Error::configuration(format!(
            "output workdir may not be a symlink: '{}'",
            workdir.display()
        )));
    }

    let mut current = workdir.to_path_buf();
    for component in relative.components() {
        let Component::Normal(name) = component else {
            continue;
        };
        current.push(name);
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(cuenv_core::Error::configuration(format!(
                    "output path traverses symlink '{}'",
                    current.display()
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(cuenv_core::Error::configuration(format!(
                    "inspect output path '{}': {error}",
                    current.display()
                )));
            }
        }
    }
    Ok(())
}

/// Whether a pattern is a glob, as every reader of patterns decides it.
fn looks_like_glob(pattern: &str) -> bool {
    cuenv_vcs::pattern::is_glob(pattern)
}

/// The leading literal path a pattern's matches are guaranteed to live under.
///
/// `dist/**/*.js` yields `dist`; `dist/app.js` yields itself; `**/*.js`
/// yields an empty path, meaning the pattern is unbounded.
fn literal_prefix(pattern: &str) -> PathBuf {
    PathBuf::from(cuenv_vcs::pattern::literal_prefix(pattern))
}

/// The directories that have to be walked to satisfy `patterns`.
///
/// A glob's literal prefix bounds where its matches can live, so a task
/// declaring `target/release/app` has no reason to walk `node_modules`.
/// Walking the whole working directory instead — which is what this used to
/// do — costs a full tree traversal on every recorded task, which is exactly
/// the cost a cache is supposed to avoid.
///
/// Roots that contain one another are collapsed so no subtree is walked
/// twice, and a pattern whose first segment is already a wildcard forces the
/// whole working directory, because nothing narrower is correct.
fn output_walk_roots(workdir: &Path, patterns: &[String]) -> Vec<PathBuf> {
    let mut bases: Vec<PathBuf> = Vec::with_capacity(patterns.len());
    for pattern in patterns {
        let base = literal_prefix(pattern);
        if base.as_os_str().is_empty() {
            // Unbounded: the whole working directory is in scope, and no
            // other root can narrow that.
            return vec![workdir.to_path_buf()];
        }
        bases.push(base);
    }

    // Sorting puts a parent immediately before its descendants, so a single
    // pass collapses them.
    bases.sort();
    bases.dedup();
    let mut roots: Vec<PathBuf> = Vec::with_capacity(bases.len());
    for base in bases {
        if roots.last().is_some_and(|kept| base.starts_with(kept)) {
            continue;
        }
        roots.push(base);
    }

    roots.into_iter().map(|base| workdir.join(base)).collect()
}

fn path_to_forward_slashes(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn utf8_forward_slashes(path: &Path) -> Result<String> {
    path.to_str()
        .map(|value| value.replace('\\', "/"))
        .ok_or_else(|| {
            cuenv_core::Error::configuration(format!(
                "REAPI paths must be UTF-8: '{}'",
                path.display()
            ))
        })
}

#[cfg(unix)]
fn is_executable(path: &Path) -> Result<bool> {
    use std::os::unix::fs::PermissionsExt;

    let metadata = std::fs::metadata(path).map_err(|e| {
        cuenv_core::Error::configuration(format!("metadata {}: {e}", path.display()))
    })?;
    Ok(metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(_path: &Path) -> Result<bool> {
    Ok(false)
}

#[cfg(unix)]
fn set_executable_if_needed(path: &Path, output: &OutputFile) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    if !output.is_executable {
        return Ok(());
    }

    let mut permissions = std::fs::metadata(path)
        .map_err(|e| cuenv_core::Error::configuration(format!("metadata {}: {e}", path.display())))?
        .permissions();
    permissions.set_mode(permissions.mode() | 0o111);
    std::fs::set_permissions(path, permissions).map_err(|e| {
        cuenv_core::Error::configuration(format!("set permissions {}: {e}", path.display()))
    })?;
    Ok(())
}

#[cfg(not(unix))]
fn set_executable_if_needed(_path: &Path, _output: &OutputFile) -> Result<()> {
    Ok(())
}

/// Inputs to [`record`] grouped to keep call sites self-documenting.
#[derive(Clone, Copy)]
pub struct RecordInput<'record> {
    /// Cache configuration.
    pub cache: &'record TaskCacheConfig,
    /// Action digest the result is keyed under.
    pub action_digest: &'record Digest,
    /// Working directory the task ran in.
    pub workdir: &'record Path,
    /// The task definition.
    pub task: &'record Task,
    /// Captured stdout.
    pub stdout: &'record str,
    /// Captured stderr.
    pub stderr: &'record str,
    /// Process exit code.
    pub exit_code: i32,
    /// Wall-clock duration in milliseconds.
    pub duration_ms: u128,
}

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "cache_properties.rs"]
mod properties;
