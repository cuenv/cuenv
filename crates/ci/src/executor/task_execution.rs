//! CI task DAG execution and per-task IR runner setup.

#[cfg(test)]
use super::projects::CiModule;
use super::projects::{CiProjects, HookEnvironment, HookProject};
use super::task_output::TaskOutput;

use super::{ExecutorError, tools};
use crate::affected;
use crate::affected::ChangedInputs;
use crate::ir::CachePolicy;
use crate::provider::ChangedFiles;
use crate::report::{PipelineStatus, TaskReport, TaskStatus};
use cuenv_core::environment::{EnvValue, Environment, ScopeSelection};
use cuenv_core::manifest::Project;
use cuenv_core::tasks::{Task, TaskCacheMode};

use cuenv_task_exec::cache::TaskCacheConfig;
use cuenv_task_exec::cache_setup::{
    CacheRemote, TaskCacheContext, build_task_cache, resolve_runtime_cache_identity,
};
use cuenv_task_exec::graph_walk::{WalkCallbacks, WalkOutcome, WalkPolicy};
use cuenv_task_exec::{
    ChangeScope, ExecutorConfig, ExternalCachePolicy, ProjectExecution, RootProject, ScopeProject,
    TaskExecutor, TaskIndex, TaskScope,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::OnceCell;

#[derive(Clone, Copy)]
pub(super) struct PipelineTasksRequest<'request> {
    pub(super) project_path: &'request Path,
    pub(super) project_display: &'request str,
    pub(super) config: &'request Project,
    pub(super) task_names: &'request [String],
    pub(super) environment: Option<&'request str>,
    /// What the run found when it compared with its base.
    pub(super) changes: &'request ChangedFiles,
    pub(super) task_index: &'request TaskIndex,
    pub(super) cache_policy_override: Option<CachePolicy>,
    pub(super) hook_env: &'request HookEnvironment,
    pub(super) withheld_env: &'request BTreeSet<String>,
    pub(super) continue_on_error: bool,
    pub(super) max_parallel: usize,
    /// The project's tasks and the tasks of the projects they depend on.
    pub(super) scope: &'request Arc<TaskScope>,
    /// Every project of the module, for the dependencies outside this one.
    pub(super) projects: &'request Arc<CiProjects>,
    /// The projects in scope by directory, whose hooks a project may inherit.
    pub(super) project_configs: &'request Arc<HashMap<PathBuf, Project>>,
}

/// What a pipeline's task scope is built from.
#[derive(Clone, Copy)]
pub(super) struct PipelineScope<'scope> {
    pub(super) project_path: &'scope Path,
    pub(super) config: &'scope Project,
    pub(super) task_index: &'scope TaskIndex,
    /// The pipeline tasks about to run.
    pub(super) task_names: &'scope [String],
    pub(super) projects: &'scope CiProjects,
}

/// The tasks a pipeline can reach: the project's own, and those of every
/// project the tasks about to run depend on, in or out of `--path`.
///
/// A project that cannot be loaded does not fail here. The pipeline task
/// that depends on it fails, with the reason, when its graph is built.
pub(super) fn pipeline_scope(pipeline: PipelineScope<'_>) -> TaskScope {
    let PipelineScope {
        project_path,
        config,
        task_index,
        task_names,
        projects,
    } = pipeline;
    let mut scope = TaskScope::new(RootProject {
        project: ScopeProject {
            root: project_path.to_path_buf(),
            module_root: projects.module_root().to_path_buf(),
            manifest: Arc::new(config.clone()),
        },
        tasks: task_index.to_tasks(),
        output_ref_deps: Vec::new(),
    });
    let selected: Vec<&str> = task_names
        .iter()
        .filter_map(|name| task_index.resolve(name).ok())
        .map(|entry| entry.name.as_str())
        .collect();
    scope.reach(selected, projects);
    scope
}

pub(super) struct PipelineTaskResults {
    pub(super) reports: Vec<TaskReport>,
    pub(super) status: PipelineStatus,
    pub(super) errors: Vec<(String, cuenv_core::Error)>,
    pub(super) captures: HashMap<String, HashMap<String, String>>,
}

impl PipelineTaskResults {
    fn new() -> Self {
        Self {
            reports: Vec::new(),
            status: PipelineStatus::Success,
            errors: Vec::new(),
            captures: HashMap::new(),
        }
    }

    fn record(&mut self, project_display: &str, task_name: &str, outcome: PipelineTaskOutcome) {
        if !outcome.captures.is_empty() {
            self.captures
                .insert(task_name.to_string(), outcome.captures.clone());
        }

        if let Some(error) = outcome.error {
            self.status = PipelineStatus::Failed;
            self.errors.push((project_display.to_string(), error));
        }

        self.reports.push(outcome.report);
    }
}

struct PipelineTaskOutcome {
    report: TaskReport,
    captures: HashMap<String, String>,
    error: Option<cuenv_core::Error>,
}

type ProjectCache = OnceCell<Option<TaskCacheConfig>>;

struct PipelineCaches {
    own: ProjectCache,
    dependencies: HashMap<String, ProjectCache>,
    withheld_env: BTreeSet<String>,
}

pub(super) async fn execute_pipeline_tasks(
    request: PipelineTasksRequest<'_>,
) -> PipelineTaskResults {
    let caches = Arc::new(PipelineCaches {
        withheld_env: request.withheld_env.clone(),
        own: OnceCell::new(),
        dependencies: request
            .scope
            .external_projects()
            .map(|(key, _)| (key.to_string(), OnceCell::new()))
            .collect(),
    });
    let mut results = PipelineTaskResults::new();
    for task_name in request.task_names {
        let outcome = execute_pipeline_task(PipelineTaskRequest {
            task_name,
            pipeline: request,
            caches: &caches,
        })
        .await;
        results.record(request.project_display, task_name, outcome);
    }
    results
}

#[derive(Clone, Copy)]
struct PipelineTaskRequest<'request> {
    task_name: &'request str,
    pipeline: PipelineTasksRequest<'request>,
    caches: &'request Arc<PipelineCaches>,
}

async fn execute_pipeline_task(request: PipelineTaskRequest<'_>) -> PipelineTaskOutcome {
    let PipelineTaskRequest {
        task_name,
        pipeline,
        ..
    } = request;
    // Changed files are relative to the root of the checkout, so the project
    // is placed there before its inputs are compared with them.
    let inputs_matched = affected::CheckoutFrame::around(pipeline.project_path)
        .place(pipeline.project_path)
        .map_or_default(|project_root| {
            affected::matched_inputs_for_task(
                task_name,
                pipeline.config,
                ChangedInputs {
                    files: pipeline.changes.files(),
                    project_root: &project_root,
                    anchors: pipeline.projects.as_ref(),
                },
            )
        });
    let outputs = task_outputs(pipeline.task_index, task_name);

    cuenv_events::emit_ci_task_executing!(pipeline.project_display, task_name);
    let task_start = std::time::Instant::now();

    let result = execute_task_with_deps(request).await;

    let duration_ms = u64::try_from(task_start.elapsed().as_millis()).unwrap_or(0);
    match result {
        Ok(output) => task_outcome_from_output(TaskOutputOutcomeRequest {
            task_name,
            project_display: pipeline.project_display,
            task_index: pipeline.task_index,
            output,
            inputs_matched,
            outputs,
            duration_ms,
        }),
        Err(error) => {
            tracing::error!(error = %error, task = task_name, "Task execution error");
            cuenv_events::emit_ci_task_result!(pipeline.project_display, task_name, false);
            PipelineTaskOutcome {
                report: TaskReport {
                    name: task_name.to_string(),
                    status: TaskStatus::Failed,
                    duration_ms,
                    exit_code: None,
                    cache_key: None,
                    inputs_matched,
                    outputs,
                    captures: HashMap::new(),
                },
                captures: HashMap::new(),
                error: Some(error.into()),
            }
        }
    }
}

struct TaskOutputOutcomeRequest<'request> {
    task_name: &'request str,
    project_display: &'request str,
    task_index: &'request TaskIndex,
    output: TaskOutput,
    inputs_matched: Vec<String>,
    outputs: Vec<String>,
    duration_ms: u64,
}

fn task_outcome_from_output(request: TaskOutputOutcomeRequest<'_>) -> PipelineTaskOutcome {
    let TaskOutputOutcomeRequest {
        task_name,
        project_display,
        task_index,
        output,
        inputs_matched,
        outputs,
        duration_ms,
    } = request;
    let captures = task_captures(task_index, task_name, &output);

    if output.success {
        cuenv_events::emit_ci_task_result!(project_display, task_name, true);
        return PipelineTaskOutcome {
            report: TaskReport {
                name: task_name.to_string(),
                status: TaskStatus::Success,
                duration_ms,
                exit_code: Some(output.exit_code),
                cache_key: Some(task_cache_key(&output)),
                inputs_matched,
                outputs,
                captures: captures.clone(),
            },
            captures,
            error: None,
        };
    }

    cuenv_events::emit_ci_task_result!(project_display, task_name, false);
    let error = cuenv_core::Error::task_failed(
        task_name,
        output.exit_code,
        cuenv_core::tasks::TaskFailureOutput {
            stdout: &output.stdout,
            stderr: &output.stderr,
        },
    );
    PipelineTaskOutcome {
        report: TaskReport {
            name: task_name.to_string(),
            status: TaskStatus::Failed,
            duration_ms,
            exit_code: Some(output.exit_code),
            cache_key: None,
            inputs_matched,
            outputs,
            captures: captures.clone(),
        },
        captures,
        error: Some(error),
    }
}

fn task_outputs(task_index: &TaskIndex, task_name: &str) -> Vec<String> {
    task_index
        .resolve(task_name)
        .ok()
        .and_then(|indexed| indexed.node.as_task())
        .map_or_default(|task| task.outputs.clone())
}

fn task_captures(
    task_index: &TaskIndex,
    task_name: &str,
    output: &TaskOutput,
) -> HashMap<String, String> {
    task_index
        .resolve(task_name)
        .ok()
        .and_then(|indexed| indexed.node.as_task())
        .filter(|task| !task.captures.is_empty())
        .map_or_default(|task| {
            cuenv_task_exec::captures::resolve_captures(
                &task.captures,
                &output.stdout,
                &output.stderr,
            )
        })
}

fn task_cache_key(output: &TaskOutput) -> String {
    if output.from_cache {
        format!("cached:{}", output.task_id)
    } else {
        output.task_id.clone()
    }
}

async fn execute_task_with_deps(
    request: PipelineTaskRequest<'_>,
) -> std::result::Result<TaskOutput, ExecutorError> {
    let PipelineTaskRequest {
        task_name,
        pipeline,
        caches,
    } = request;
    let compilation = |error: cuenv_core::Error| ExecutorError::Compilation(error.to_string());

    let entry = pipeline
        .task_index
        .resolve(task_name)
        .map_err(compilation)?;
    let canonical_name = entry.name.clone();

    // The graph follows dependencies into other projects. A task there runs
    // in its own project, not in this one.
    let graph = pipeline
        .scope
        .graph([canonical_name.as_str()])
        .map_err(compilation)?;

    let parallel_groups = graph.parallel_groups().map_err(compilation)?;

    tracing::info!(
        task = task_name,
        canonical = %canonical_name,
        continue_on_error = pipeline.continue_on_error,
        execution_order = ?parallel_groups
            .iter()
            .map(|g| g.iter().map(|n| n.name.clone()).collect::<Vec<_>>())
            .collect::<Vec<_>>(),
        "Resolved task dependencies"
    );
    drop(parallel_groups);

    let run = Arc::new(PipelineRun {
        project_root: pipeline.project_path.to_path_buf(),
        hook_env: Arc::clone(pipeline.hook_env),
        scope: Arc::clone(pipeline.scope),
        caches: Arc::clone(caches),
        projects: Arc::clone(pipeline.projects),
        project_configs: Arc::clone(pipeline.project_configs),
        cache_policy_override: pipeline.cache_policy_override,
        environment: pipeline.environment.map(str::to_string),
        changes: pipeline.changes.clone(),
    });

    let policy = task_walk_policy(WalkPolicy {
        max_parallel: pipeline.max_parallel,
        continue_on_error: pipeline.continue_on_error,
    });
    let summary = cuenv_task_exec::graph_walk::walk_parallel_graph(
        graph.inner(),
        policy,
        WalkCallbacks {
            prepare_node: cuenv_task_exec::graph_walk::passthrough_prepare::<_, _, ExecutorError>,
            run_node: {
                let run = Arc::clone(&run);
                move |node: cuenv_task_graph::GraphNode<Task>| {
                    let run = Arc::clone(&run);
                    async move {
                        let continue_on_error = node.task.continue_on_error;
                        run.execute(&node).await.map(|output| PipelineOutcome {
                            output,
                            continue_on_error,
                        })
                    }
                }
            },
            from_join_error: |err: tokio::task::JoinError| {
                ExecutorError::Compilation(format!("CI orchestrator panic: {err}"))
            },
        },
    )
    .await?;

    if summary.interrupted {
        return Err(ExecutorError::Interrupted);
    }
    // The first failure, which a failing cleanup after it does not replace.
    let first_failure = summary
        .outcomes
        .iter()
        .find(|(_, outcome)| !outcome.output.success)
        .map(|(_, outcome)| outcome.output.clone());
    let mut outputs: HashMap<String, TaskOutput> = summary
        .outcomes
        .into_iter()
        .map(|(name, outcome)| (name, outcome.output))
        .collect();

    if let Some(failed) = first_failure {
        return Ok(failed);
    }

    match outputs.remove(&canonical_name) {
        Some(output) => Ok(output),
        // A group has no node of its own: its members ran, and every one of
        // them succeeded, so the group did.
        None => group_output(&canonical_name, outputs.into_values()),
    }
}

/// The result of a group task, from the results of the members that ran.
///
/// A group, or a sequence's wrapper, is not a node of the graph, so nothing
/// reports under its own name. It succeeds when its members all did; a failed
/// member was returned before this is reached. A group with no member to run
/// is an error, as an empty plan is.
fn group_output(
    name: &str,
    members: impl IntoIterator<Item = TaskOutput>,
) -> std::result::Result<TaskOutput, ExecutorError> {
    let mut members = members.into_iter().peekable();
    if members.peek().is_none() {
        return Err(ExecutorError::Compilation("No tasks to execute".into()));
    }
    let mut output = TaskOutput {
        task_id: name.to_string(),
        exit_code: 0,
        stdout: String::new(),
        stderr: String::new(),
        success: true,
        from_cache: true,
        duration_ms: 0,
        captures: HashMap::new(),
    };
    for member in members {
        output.from_cache &= member.from_cache;
        output.duration_ms = output.duration_ms.max(member.duration_ms);
    }
    Ok(output)
}

/// What one task of a pipeline's graph came to, and whether the run goes on
/// past its failure.
#[derive(Clone)]
struct PipelineOutcome {
    output: TaskOutput,
    continue_on_error: bool,
}

impl WalkOutcome for PipelineOutcome {
    fn is_success(&self) -> bool {
        self.output.success
    }

    fn continue_on_error(&self) -> bool {
        self.continue_on_error
    }
}

/// What the tasks of one pipeline task's graph run with.
struct PipelineRun {
    /// Directory of the project the pipeline belongs to.
    project_root: PathBuf,
    /// The environment that project's hooks provide.
    hook_env: HookEnvironment,
    scope: Arc<TaskScope>,
    caches: Arc<PipelineCaches>,
    projects: Arc<CiProjects>,
    project_configs: Arc<HashMap<PathBuf, Project>>,
    cache_policy_override: Option<CachePolicy>,
    /// The environment the run selects. It applies to every project; one
    /// that does not define it uses its base variables.
    environment: Option<String>,
    /// What the run found when it compared with its base.
    changes: ChangedFiles,
}

impl PipelineRun {
    /// Run one node of the graph in the project that owns it.
    async fn execute(
        &self,
        node: &cuenv_task_graph::GraphNode<Task>,
    ) -> std::result::Result<TaskOutput, ExecutorError> {
        let owner = self.scope.owner(&node.name).ok_or_else(|| {
            ExecutorError::Compilation(format!(
                "Task '{}' belongs to a project this run has not loaded",
                node.name
            ))
        })?;
        // A task of another project receives what its own hooks and `env`
        // provide, built the first time one of its tasks runs.
        let (project_root, hook_env) = match owner.key {
            None => (self.project_root.as_path(), Arc::clone(&self.hook_env)),
            Some(_) => (
                owner.project.root.as_path(),
                self.projects
                    .hook_environment(HookProject {
                        root: &owner.project.root,
                        config: &owner.project.manifest,
                        ancestor_configs: &self.project_configs,
                        withheld_env: &self.caches.withheld_env,
                    })
                    .await
                    .map_err(|error| ExecutorError::Compilation(error.to_string()))?,
            ),
        };
        let cache = match owner.key {
            None => &self.caches.own,
            Some(key) => self.caches.dependencies.get(key).ok_or_else(|| {
                ExecutorError::Compilation(format!(
                    "CI dependency project '{key}' has no cache slot"
                ))
            })?,
        };
        execute_ci_task(CiTaskRequest {
            config: &owner.project.manifest,
            task_name: &node.name,
            task: &node.task,
            project_root,
            cache_policy_override: self.cache_policy_override,
            environment: self.environment.as_deref(),
            hook_env: &hook_env,
            staging: Staging {
                project_root: &owner.project.root,
                module_root: &owner.project.module_root,
                workspace_root: self.projects.workspace_root(),
                project_key: owner.key,
                cache,
                withheld_env: &self.caches.withheld_env,
                changes: &self.changes,
            },
        })
        .await
    }
}

fn task_walk_policy(policy: WalkPolicy) -> WalkPolicy {
    WalkPolicy {
        max_parallel: policy.max_parallel.max(1),
        ..policy
    }
}

/// The environment a CI run selects: `environment`, else `CUENV_ENVIRONMENT`.
fn selected_environment(environment: Option<&str>) -> Option<String> {
    environment
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .or_else(|| {
            std::env::var("CUENV_ENVIRONMENT")
                .ok()
                .filter(|name| !name.is_empty())
        })
}

/// A pipeline whose tasks are about to run.
#[derive(Clone, Copy)]
pub(super) struct PlannedPipeline<'plan> {
    pub(super) project_path: &'plan Path,
    pub(super) config: &'plan Project,
    /// The pipeline tasks about to run.
    pub(super) task_names: &'plan [String],
    pub(super) projects: &'plan CiProjects,
}

/// Every value the tasks of a planned pipeline could see: those of the
/// pipeline's own project, and those of each project its tasks depend on,
/// whose tasks run with their own project's environment.
pub(super) fn pipeline_env_values(
    plan: PlannedPipeline<'_>,
) -> Vec<cuenv_core::environment::EnvValue> {
    let PlannedPipeline {
        project_path,
        config,
        task_names,
        projects,
    } = plan;
    let mut values = project_env_values_in_any_context(config, Some(task_names));
    // A project whose tasks cannot be indexed fails when its pipeline runs.
    if let Ok(task_index) = TaskIndex::build(&config.tasks) {
        let scope = pipeline_scope(PipelineScope {
            project_path,
            config,
            task_index: &task_index,
            task_names,
            projects,
        });
        for (_, project) in scope.external_projects() {
            values.extend(project_env_values_in_any_context(&project.manifest, None));
        }
    }
    values
}

/// Every value the tasks of a project pull into their own `env`, whichever
/// environment or context turns out to select it. Used to log in to secret
/// providers before any task runs. Two keys of one scoped value may hold
/// secrets of different providers, so every key counts.
fn project_env_values_in_any_context(
    config: &Project,
    tasks: Option<&[String]>,
) -> Vec<cuenv_core::environment::EnvValue> {
    let pulled = |task: &Task| {
        task.env
            .values()
            .filter_map(|value| serde_json::from_value::<EnvValue>(value.clone()).ok())
            .flat_map(|value| match value {
                EnvValue::Scoped(scoped) => scoped.values().cloned().map(EnvValue::from).collect(),
                other => vec![other],
            })
            .collect::<Vec<_>>()
    };
    match tasks {
        Some(names) => names
            .iter()
            .filter_map(|name| cuenv_core::pulls::find_task(config, name))
            .flat_map(pulled)
            .collect(),
        None => cuenv_core::pulls::leaf_tasks(config)
            .into_iter()
            .flat_map(|(_, task)| pulled(task))
            .collect(),
    }
}

/// Where a task that maps inputs is staged.
#[derive(Clone, Copy)]
struct Staging<'staging> {
    /// The task's project directory, in the canonical spelling that inputs
    /// are hashed in.
    project_root: &'staging Path,
    /// Root of the CUE module of the task's project.
    module_root: &'staging Path,
    /// The directory inputs are hashed below.
    workspace_root: &'staging Path,
    /// What the task's project is qualified with; `None` for the project
    /// the pipeline belongs to.
    project_key: Option<&'staging str>,
    cache: &'staging ProjectCache,
    withheld_env: &'staging BTreeSet<String>,
    /// What the run found when it compared with its base.
    changes: &'staging ChangedFiles,
}

struct CiTaskRequest<'request> {
    /// The project that owns the task.
    config: &'request Project,
    /// The task's name in the graph, qualified when it is another project's.
    task_name: &'request str,
    task: &'request Task,
    project_root: &'request Path,
    cache_policy_override: Option<CachePolicy>,
    environment: Option<&'request str>,
    hook_env: &'request BTreeMap<String, String>,
    staging: Staging<'request>,
}

async fn execute_ci_task(
    request: CiTaskRequest<'_>,
) -> std::result::Result<TaskOutput, ExecutorError> {
    let CiTaskRequest {
        config,
        task_name,
        task,
        project_root,
        cache_policy_override,
        environment,
        hook_env,
        staging,
    } = request;
    let start = std::time::Instant::now();

    let env_name = selected_environment(environment);

    // A runtime the task declares for itself replaces the project's, tools
    // included.
    let own_runtime = cuenv_core::runtime::task_runtime_override(task, config.runtime.as_ref());
    let runtime_env = match own_runtime {
        Some(runtime) => {
            cuenv_core::runtime::resolve_task_runtime_environment(
                project_root,
                runtime,
                staging.withheld_env,
            )
            .await
        }
        None => {
            cuenv_core::runtime::resolve_runtime_environment_withheld(
                project_root,
                config.runtime.as_ref(),
                staging.withheld_env,
            )
            .await
        }
    }
    .map_err(|e| ExecutorError::Compilation(e.to_string()))?;
    if !runtime_env.is_empty() {
        tracing::info!(
            vars = runtime_env.len(),
            "Resolved runtime environment for CI task execution"
        );
    }

    let activation_steps = if own_runtime.is_some() {
        Vec::new()
    } else {
        tools::ensure_tools_downloaded(project_root, staging.withheld_env).await?;
        tools::resolve_tool_activation_steps(project_root)?
    };
    if !activation_steps.is_empty() {
        tracing::debug!(
            steps = activation_steps.len(),
            "Applying configured tool activation operations for CI task execution"
        );
    }

    // A scoped value the task pulls is selected with the selected environment
    // and the contexts active for a task.
    let scope = cuenv_core::context::scope_for(cuenv_core::context::ScopeRequest {
        definitions: &config.contexts,
        environment: env_name.as_deref(),
        consumer: cuenv_core::context::Consumer::Task,
        directory: project_root,
    })
    .map_err(|e| ExecutorError::Compilation(e.to_string()))?;

    let mut env: BTreeMap<String, String> = hook_env.clone();
    env.extend(runtime_env);
    // Every CI task runs through `TaskExecutor`, as it does under `cuenv task`,
    // so timeouts, retries, process-group cleanup, hermetic environments and
    // the cache behave the same way in both. A task whose cache mode is
    // `never` simply runs without a cache.
    tools::apply_tool_activation_steps(&mut env, &activation_steps);
    let output = execute_staged(StagedTask {
        task_name,
        task,
        env,
        cache_mode: effective_ci_cache_mode(task, cache_policy_override),
        scope,
        config,
        staging,
    })
    .await?;

    let duration = start.elapsed();
    let duration_ms = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);

    Ok(TaskOutput {
        task_id: task_name.to_string(),
        exit_code: output.exit_code,
        stdout: output.stdout,
        stderr: output.stderr,
        success: output.success,
        from_cache: output.from_cache,
        duration_ms,
        captures: HashMap::new(),
    })
}

fn ir_cache_policy_to_task_mode(policy: CachePolicy) -> TaskCacheMode {
    match policy {
        CachePolicy::Disabled => TaskCacheMode::Never,
        CachePolicy::Readonly => TaskCacheMode::Read,
        CachePolicy::Writeonly => TaskCacheMode::Write,
        CachePolicy::Normal => TaskCacheMode::ReadWrite,
    }
}

fn effective_ci_cache_mode(task: &Task, override_policy: Option<CachePolicy>) -> TaskCacheMode {
    let mode = task.cache_policy().mode;
    override_policy.map_or(mode, |policy| {
        intersect_cache_modes(mode, ir_cache_policy_to_task_mode(policy))
    })
}

fn intersect_cache_modes(left: TaskCacheMode, right: TaskCacheMode) -> TaskCacheMode {
    let reads = left.allows_read() && right.allows_read();
    let writes = left.allows_write() && right.allows_write();
    match (reads, writes) {
        (true, true) => TaskCacheMode::ReadWrite,
        (true, false) => TaskCacheMode::Read,
        (false, true) => TaskCacheMode::Write,
        (false, false) => TaskCacheMode::Never,
    }
}

/// What the run changed, for a task that takes the changed files as arguments;
/// nothing is read for one that does not.
///
/// A run without a base compared nothing, so such an argument lists every
/// input the filter matches, as it does for `cuenv task` without `--affected`.
fn change_scope(task: &Task, project_root: &Path, changes: &ChangedFiles) -> ChangeScope {
    if !cuenv_task_exec::has_changed_files(&task.args) {
        return ChangeScope::Unknown;
    }
    match changes {
        ChangedFiles::Compared(files) => ChangeScope::compared(
            affected::CheckoutFrame::around(project_root).root(),
            files.iter().cloned(),
        ),
        ChangedFiles::NoBase(_) => ChangeScope::Unknown,
    }
}

struct StagedTask<'staged> {
    task_name: &'staged str,
    task: &'staged Task,
    /// The environment the task would run with in the checkout.
    env: BTreeMap<String, String>,
    /// Cache permissions after applying the CI policy.
    cache_mode: TaskCacheMode,
    /// What scoped values the task pulls are selected with.
    scope: ScopeSelection,
    config: &'staged Project,
    staging: Staging<'staged>,
}

/// Run a task through [`TaskExecutor`] with full sandbox, caching, and secret
/// provenance parity with `cuenv task`.
async fn execute_staged(staged: StagedTask<'_>) -> std::result::Result<TaskOutput, ExecutorError> {
    let StagedTask {
        task_name,
        task,
        env,
        cache_mode,
        scope,
        config,
        staging,
    } = staged;
    let mut environment = Environment::new();
    environment.set_scope(scope);
    for (name, value) in env {
        environment.set(name, value);
    }
    environment.withhold(staging.withheld_env.iter().cloned());

    let mut cache = if matches!(cache_mode, TaskCacheMode::Never) {
        None
    } else {
        staging
            .cache
            .get_or_init(|| async {
                let remote = if staging.project_key.is_some() {
                    CacheRemote::LocalOnly
                } else {
                    CacheRemote::Configured(config.cache.as_ref())
                };
                build_task_cache(
                    TaskCacheContext {
                        project_root: staging.project_root,
                        hasher_root: staging.workspace_root,
                        runtime_identity: resolve_runtime_cache_identity(
                            staging.module_root,
                            staging.project_root,
                            config.runtime.as_ref(),
                        ),
                    },
                    remote,
                )
                .await
            })
            .await
            .clone()
    };
    if let Some(cache) = &mut cache {
        cache.mode_override = Some(intersect_cache_modes(
            cache_mode,
            cache.mode_override.unwrap_or(TaskCacheMode::ReadWrite),
        ));
    }
    let execution = ProjectExecution {
        project_root: staging.project_root.to_path_buf(),
        cue_module_root: Some(staging.module_root.to_path_buf()),
        cache: cache.clone(),
        cache_policy: ExternalCachePolicy::LocalOnly,
    };
    let executor = TaskExecutor::new(ExecutorConfig {
        capture_output: cuenv_core::OutputCapture::Capture,
        max_parallel: 1,
        continue_on_error: false,
        environment,
        task_environments: None,
        working_dir: None,
        project_root: execution.project_root.clone(),
        cue_module_root: execution.cue_module_root.clone(),
        cache,
        sandbox_hasher_root: Some(staging.workspace_root.to_path_buf()),
        changed_files: change_scope(task, staging.project_root, staging.changes),
        external_projects: staging
            .project_key
            .map(|key| (key.to_string(), execution))
            .into_iter()
            .collect(),
    });
    let result = executor
        .execute_task(task_name, task)
        .await
        .map_err(|error| ExecutorError::Compilation(error.to_string()))?;

    Ok(TaskOutput {
        task_id: task_name.to_string(),
        exit_code: result.exit_code.unwrap_or(-1),
        stdout: result.stdout,
        stderr: result.stderr,
        success: result.success,
        from_cache: result.from_cache,
        duration_ms: 0,
        captures: HashMap::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cuenv_core::tasks::Input;

    /// A member of a group that ran.
    fn executed_member(id: &str, duration_ms: u64) -> TaskOutput {
        TaskOutput {
            task_id: id.to_string(),
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
            success: true,
            from_cache: false,
            duration_ms,
            captures: HashMap::new(),
        }
    }

    /// A member of a group that was restored from the cache.
    fn cached_member(id: &str, duration_ms: u64) -> TaskOutput {
        TaskOutput {
            from_cache: true,
            ..executed_member(id, duration_ms)
        }
    }

    #[test]
    fn a_group_succeeds_under_its_own_name_when_its_members_did() -> Result<(), ExecutorError> {
        let output = group_output(
            "checks",
            [
                cached_member("checks.fmt", 40),
                executed_member("checks.deny", 90),
            ],
        )?;
        assert_eq!(output.task_id, "checks");
        assert!(output.success);
        assert_eq!(output.exit_code, 0);
        assert!(
            !output.from_cache,
            "one member ran, so the group was not restored whole"
        );
        assert_eq!(output.duration_ms, 90);
        Ok(())
    }

    #[test]
    fn a_group_is_restored_from_cache_only_when_every_member_was() -> Result<(), ExecutorError> {
        let output = group_output(
            "checks",
            [
                cached_member("checks.fmt", 1),
                cached_member("checks.deny", 2),
            ],
        )?;
        assert!(output.from_cache);
        Ok(())
    }

    #[test]
    fn a_group_without_members_has_nothing_to_execute() {
        assert!(matches!(
            group_output("checks", std::iter::empty()),
            Err(ExecutorError::Compilation(message)) if message == "No tasks to execute"
        ));
    }

    /// Run one task of `project` in `directory`, as a node of a graph would.
    async fn run_in_project(
        project: &Project,
        directory: &Path,
        name: &str,
    ) -> std::result::Result<TaskOutput, ExecutorError> {
        let task = project.tasks[name].as_task().expect("a task");
        execute_ci_task(CiTaskRequest {
            config: project,
            task_name: name,
            task,
            project_root: directory,
            cache_policy_override: None,
            environment: None,
            hook_env: &BTreeMap::new(),
            staging: Staging {
                project_root: directory,
                module_root: directory,
                workspace_root: directory,
                project_key: None,
                cache: &OnceCell::new(),
                withheld_env: &BTreeSet::new(),
                changes: &ChangedFiles::Compared(Vec::new()),
            },
        })
        .await
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn ci_restores_an_action_from_the_configured_remote_cache()
    -> Result<(), Box<dyn std::error::Error>> {
        let project_dir = tempfile::tempdir()?;
        let cache_dir = tempfile::tempdir()?;
        let artifact = b"restored from remote";
        let seeded = cache_child(project_dir.path(), cache_dir.path())?
            .env("CUENV_TEST_CI_CACHE_SEED", "1")
            .env("CUENV_CACHE", "write")
            .env("CUENV_REMOTE_CACHE", "")
            .output()
            .await?;
        assert!(
            seeded.status.success(),
            "{}",
            String::from_utf8_lossy(&seeded.stdout)
        );
        let bucket = only_entry(&cache_dir.path().join("ac/sha256"))?;
        let entry = only_entry(&bucket.path())?;
        let action_hash = format!(
            "{}{}",
            bucket.file_name().to_string_lossy(),
            entry.file_name().to_string_lossy()
        );
        let action = std::fs::read(entry.path())?;
        // Keep the cache-root path stable, since it can also host the fallback HOME.
        std::fs::remove_dir_all(cache_dir.path())?;
        std::fs::create_dir(cache_dir.path())?;
        std::fs::remove_file(project_dir.path().join("out"))?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let (capture, mut requests) = tokio::sync::mpsc::unbounded_channel();
        let server = tokio::spawn(serve_action(
            listener,
            (action_hash.clone(), action, capture),
            artifact,
        ));
        let output = cache_child(project_dir.path(), cache_dir.path())?
            .env("CUENV_CACHE", "read")
            .env("CUENV_REMOTE_CACHE", endpoint)
            .env("CUENV_REMOTE_CACHE_PROTOCOL", "http")
            .env("CUENV_REMOTE_CACHE_INSTANCE", "ci-regression")
            .env("CUENV_REMOTE_CACHE_UPLOAD", "false")
            .output()
            .await?;
        server.abort();
        let requests: Vec<_> = std::iter::from_fn(|| requests.try_recv().ok()).collect();
        assert!(
            output.status.success(),
            "expected action {action_hash}, requests {requests:?}\n{}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert_eq!(std::fs::read(project_dir.path().join("out"))?, artifact);
        Ok(())
    }

    #[cfg(unix)]
    fn cache_child(project: &Path, cache: &Path) -> std::io::Result<tokio::process::Command> {
        let mut child = tokio::process::Command::new(std::env::current_exe()?);
        child
            .args([
                "--exact",
                "executor::task_execution::tests::ci_remote_cache_subprocess",
            ])
            .env("CUENV_TEST_CI_CACHE_PROJECT", project)
            .env_remove("CUENV_TEST_CI_CACHE_SEED")
            .env("CUENV_CACHE_DIR", cache);
        Ok(child)
    }

    #[cfg(unix)]
    fn only_entry(dir: &Path) -> std::io::Result<std::fs::DirEntry> {
        let mut entries = std::fs::read_dir(dir)?;
        let entry = entries
            .next()
            .ok_or_else(|| std::io::Error::other("missing cache entry"))??;
        assert!(
            entries.next().is_none(),
            "expected only one action cache entry"
        );
        Ok(entry)
    }

    #[cfg(unix)]
    async fn serve_action(
        listener: tokio::net::TcpListener,
        action: (String, Vec<u8>, tokio::sync::mpsc::UnboundedSender<String>),
        artifact: &[u8],
    ) -> std::io::Result<()> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let ac_request = format!("GET /ci-regression/ac/{} ", action.0);
        let cas_path = format!(
            "/ci-regression/cas/{}",
            cuenv_cas::Digest::of_bytes(artifact).hash
        );
        let empty_path = format!(
            "/ci-regression/cas/{}",
            cuenv_cas::Digest::of_bytes(b"").hash
        );
        while let Ok((mut stream, _)) = listener.accept().await {
            let request = {
                let mut reader = BufReader::new(&mut stream);
                let mut request = String::new();
                reader.read_line(&mut request).await?;
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).await? == 0 || header == "\r\n" {
                        break;
                    }
                }
                request
            };
            let _ = action.2.send(request.trim().to_string());
            let body = if request.starts_with(&ac_request) {
                Some(action.1.as_slice())
            } else if request.starts_with(&format!("GET {cas_path} ")) {
                Some(artifact)
            } else if request.starts_with(&format!("HEAD {cas_path} "))
                || request.starts_with(&format!("HEAD {empty_path} "))
                || request.starts_with(&format!("GET {empty_path} "))
            {
                Some(&[][..])
            } else {
                None
            };
            let (status, body) = body.map_or(("404 Not Found", &[][..]), |bytes| ("200 OK", bytes));
            let header = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(header.as_bytes()).await?;
            stream.write_all(body).await?;
        }
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn ci_remote_cache_subprocess() -> Result<(), Box<dyn std::error::Error>> {
        let Some(directory) = std::env::var_os("CUENV_TEST_CI_CACHE_PROJECT") else {
            return Ok(());
        };
        let directory = PathBuf::from(directory);
        std::fs::write(directory.join("in"), "input")?;
        let project = project_with_task(
            "build",
            serde_json::json!({
                "command": "sh",
                "args": ["-c", "printf 'restored from remote' > out"],
                "inputs": ["in"],
                "outputs": ["out"],
                "cache": {"mode": "read-write"}
            }),
        );
        if std::env::var_os("CUENV_TEST_CI_CACHE_SEED").is_some() {
            let cache = build_task_cache(
                TaskCacheContext {
                    project_root: &directory,
                    hasher_root: &directory,
                    runtime_identity: cuenv_task_exec::cache_setup::RuntimeCacheIdentity::default(),
                },
                CacheRemote::LocalOnly,
            )
            .await
            .ok_or_else(|| std::io::Error::other("failed to create seed cache"))?;
            let executor = TaskExecutor::new(ExecutorConfig {
                project_root: directory.clone(),
                cue_module_root: Some(directory),
                cache: Some(cache),
                ..ExecutorConfig::default()
            });
            let task = project.tasks["build"].as_task().expect("a task");
            let result = executor.execute_task("build", task).await?;
            assert!(result.success && !result.from_cache, "{result:?}");
            return Ok(());
        }
        let result = run_in_project(&project, &directory, "build").await?;
        assert!(
            result.success && result.from_cache,
            "expected remote hit: {result:?}"
        );
        Ok(())
    }

    fn project_with_task(name: &str, task: serde_json::Value) -> Project {
        let task: Task = serde_json::from_value(task).expect("task");
        let mut project = Project::new("test");
        project.tasks.insert(
            name.to_string(),
            cuenv_core::tasks::TaskNode::Task(Box::new(task)),
        );
        project
    }

    #[tokio::test]
    async fn explicit_directory_sandbox_is_used_with_cache_disabled()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        std::fs::write(directory.path().join("undeclared"), "workspace only")?;
        let project = project_with_task(
            "build",
            serde_json::json!({
                "command": "sh",
                "args": ["-c", "test ! -e undeclared && printf isolated > out"],
                "outputs": ["out"],
                "cache": {"mode": "never"},
                "hermetic": {"sandbox": "dir"}
            }),
        );
        let result = run_in_project(&project, directory.path(), "build").await?;
        assert!(result.success, "{result:?}");
        assert_eq!(std::fs::read(directory.path().join("out"))?, b"isolated");
        Ok(())
    }

    #[tokio::test]
    async fn a_task_level_secret_reaches_the_task() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let project = project_with_task(
            "probe",
            serde_json::json!({
                "command": "sh",
                "args": ["-c", "test \"$TOKEN\" = hello && test \"$PLAIN\" = yes"],
                "hermetic": false,
                "env": {
                    "TOKEN": {"resolver": "exec", "command": "echo", "args": ["hello"]},
                    "PLAIN": "yes",
                },
            }),
        );

        let output = run_in_project(&project, directory.path(), "probe")
            .await
            .expect("task runs");

        assert!(output.success, "{}", output.stderr);
    }

    #[tokio::test]
    async fn a_task_that_maps_an_input_reads_it_where_the_mapping_puts_it() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let root = directory.path().canonicalize().expect("canonical");
        std::fs::create_dir_all(root.join("built")).expect("directory");
        std::fs::write(root.join("built/one.md"), "one\n").expect("file");
        let mut project = project_with_task(
            "consume",
            serde_json::json!({
                "command": "sh",
                "args": ["-c", r#"IFS= read -r line < vendor/one.md && printf '%s\n' "$line" > seen.md"#],
                "outputs": ["seen.md"],
            }),
        );
        if let Some(cuenv_core::tasks::TaskNode::Task(task)) = project.tasks.get_mut("consume") {
            task.inputs = vec![Input::Mapped(cuenv_core::tasks::MappedInput {
                source: "built/one.md".to_string(),
                destination: "vendor/one.md".to_string(),
                producer_task: Some("produce".to_string()),
                anchor: None,
            })];
        }

        let output = run_in_project(&project, &root, "consume")
            .await
            .expect("task runs");

        assert!(output.success, "{}", output.stderr);
        assert_eq!(
            std::fs::read_to_string(root.join("seen.md")).expect("the declared output"),
            "one\n"
        );
        assert!(
            !root.join("vendor").exists(),
            "the mapped file is staged in an execution root, not in the checkout"
        );
    }

    #[tokio::test]
    async fn a_mapping_no_execution_root_can_honour_is_an_error() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let root = directory.path().canonicalize().expect("canonical");
        std::fs::create_dir_all(root.join("built")).expect("directory");
        std::fs::write(root.join("built/one.md"), "one\n").expect("file");
        let mut project = project_with_task(
            "consume",
            serde_json::json!({
                "command": "sh",
                "args": ["-c", "true"],
                "hermetic": {"sandbox": "none"},
            }),
        );
        if let Some(cuenv_core::tasks::TaskNode::Task(task)) = project.tasks.get_mut("consume") {
            task.inputs = vec![Input::Mapped(cuenv_core::tasks::MappedInput {
                source: "built/one.md".to_string(),
                destination: "vendor/one.md".to_string(),
                producer_task: Some("produce".to_string()),
                anchor: None,
            })];
        }

        let error = run_in_project(&project, &root, "consume")
            .await
            .expect_err("nothing would stage the mapping");

        assert!(
            error.to_string().contains("nothing is staged"),
            "unexpected error: {error}"
        );
    }

    #[tokio::test]
    async fn a_task_is_given_the_files_the_run_changed_that_it_declares() {
        let directory = tempfile::tempdir().expect("temporary directory");
        for name in ["a.ts", "b.ts", "c.md"] {
            std::fs::write(directory.path().join(name), name).expect("write input");
        }
        let lint = cuenv_core::tasks::ChangedFilesArg {
            filter: vec!["*.ts".to_string()],
        };
        let project = project_with_task(
            "lint",
            serde_json::json!({
                "command": "echo",
                "args": [lint.to_placeholder()],
                "inputs": ["*.ts", "*.md"],
                "hermetic": false,
            }),
        );
        let task = project.tasks["lint"].as_task().expect("a task");
        let run = |changes: ChangedFiles| {
            let (project, directory) = (&project, directory.path());
            async move {
                execute_ci_task(CiTaskRequest {
                    config: project,
                    task_name: "lint",
                    task,
                    project_root: directory,
                    cache_policy_override: None,
                    environment: None,
                    hook_env: &BTreeMap::new(),
                    staging: Staging {
                        project_root: directory,
                        module_root: directory,
                        workspace_root: directory,
                        project_key: None,
                        cache: &OnceCell::new(),
                        withheld_env: &BTreeSet::new(),
                        changes: &changes,
                    },
                })
                .await
                .expect("task runs")
            }
        };

        let compared = run(ChangedFiles::Compared(vec![
            PathBuf::from("b.ts"),
            PathBuf::from("c.md"),
        ]))
        .await;
        assert_eq!(compared.stdout.trim(), "b.ts");

        // Nothing was compared, so every input the filter matches counts.
        let no_base = run(ChangedFiles::NoBase(crate::provider::NoBase::new(
            "tag push",
        )))
        .await;
        assert_eq!(no_base.stdout.trim(), "a.ts b.ts");
    }

    #[tokio::test]
    async fn a_step_of_a_sequence_runs_under_its_graph_name() {
        // A graph names the steps of a sequence `name[index]`. The step is
        // compiled from the node itself, not looked up by that name.
        let directory = tempfile::tempdir().expect("temporary directory");
        let project = project_with_task(
            "step",
            serde_json::json!({"command": "sh", "args": ["-c", "echo ran"], "hermetic": false}),
        );
        let task = project.tasks["step"].as_task().expect("a task");

        let output = execute_ci_task(CiTaskRequest {
            config: &project,
            task_name: "release[0]",
            task,
            project_root: directory.path(),
            cache_policy_override: None,
            environment: None,
            hook_env: &BTreeMap::new(),
            staging: Staging {
                project_root: directory.path(),
                module_root: directory.path(),
                workspace_root: directory.path(),
                project_key: None,
                cache: &OnceCell::new(),
                withheld_env: &BTreeSet::new(),
                changes: &ChangedFiles::Compared(Vec::new()),
            },
        })
        .await
        .expect("task runs");

        assert!(output.success, "{}", output.stderr);
        assert_eq!(output.task_id, "release[0]");
        assert_eq!(output.stdout.trim(), "ran");
    }

    #[test]
    fn a_pipeline_may_resolve_the_secrets_of_the_projects_it_depends_on() {
        // Providers log in before any task runs, for every value a task of
        // the run may resolve: also those of a dependency's own project.
        let directory = tempfile::tempdir().expect("temporary directory");
        let root = directory.path().canonicalize().expect("canonical");
        // `app` reaches `content` through an import, as a task of another
        // project is only ever reached.
        let write = |relative: &str, content: &str| {
            let path = root.join(relative);
            std::fs::create_dir_all(path.parent().expect("a parent")).expect("directory");
            std::fs::write(path, content).expect("file");
        };
        write(
            "cue.mod/module.cue",
            "module: \"test.example/m\"\nlanguage: version: \"v0.14.1\"\n",
        );
        write("content/env.cue", "package cuenv\nname: \"content\"\n");
        write("docs/env.cue", "package cuenv\nname: \"docs\"\n");
        write(
            "app/env.cue",
            "package cuenv\nimport content \"test.example/m/content:cuenv\"\nname: \"app\"\n_content: content\n",
        );
        let project = |name: &str, value: &str, mut tasks: serde_json::Value| {
            std::fs::create_dir_all(root.join(name)).expect("directory");
            // Every task pulls the project's `VALUE`.
            for task in tasks.as_object_mut().expect("tasks").values_mut() {
                task["env"] = serde_json::json!({"VALUE": value});
            }
            let project: Project = serde_json::from_value(serde_json::json!({
                "name": name,
                "vars": {"VALUE": value},
                "tasks": tasks,
            }))
            .expect("project");
            (root.join(name), project)
        };
        let app = project(
            "app",
            "of-app",
            serde_json::json!({
                "build": {"command": "true", "dependsOn": ["#content:articles"]},
                "lint": {"command": "true"},
            }),
        );
        let all = [
            app.clone(),
            project(
                "content",
                "of-content",
                serde_json::json!({"articles": {"command": "true"}}),
            ),
            project(
                "docs",
                "of-docs",
                serde_json::json!({"site": {"command": "true"}}),
            ),
        ];
        let named: HashMap<String, (PathBuf, Project)> = all
            .iter()
            .map(|(path, project)| (project.name.clone(), (path.clone(), project.clone())))
            .collect();
        let projects = CiProjects::new(CiModule {
            module_root: &root,
            checkout_root: &root,
            projects: &all,
            named: &named,
        });
        let values_for = |task: &str| {
            let mut values: Vec<String> = pipeline_env_values(PlannedPipeline {
                project_path: &app.0,
                config: &app.1,
                task_names: &[task.to_string()],
                projects: &projects,
            })
            .iter()
            .map(cuenv_core::environment::EnvValue::to_string_value)
            .collect();
            values.sort();
            values
        };

        assert_eq!(values_for("build"), ["of-app", "of-content"]);
        assert_eq!(values_for("lint"), ["of-app"]);
    }

    #[test]
    fn task_walk_policy_uses_requested_parallelism() {
        let policy = task_walk_policy(WalkPolicy {
            max_parallel: 8,
            continue_on_error: true,
        });

        assert_eq!(policy.max_parallel, 8);
        assert!(policy.continue_on_error);
    }

    #[test]
    fn task_walk_policy_clamps_zero_parallelism() {
        let policy = task_walk_policy(WalkPolicy {
            max_parallel: 0,
            continue_on_error: false,
        });

        assert_eq!(policy.max_parallel, 1);
        assert!(!policy.continue_on_error);
    }

    /// The task of `project` named `name`, run uncached the way `cuenv ci` does.
    async fn run_uncached(
        project: &Project,
        directory: &Path,
        name: &str,
    ) -> std::result::Result<TaskOutput, ExecutorError> {
        run_in_project(project, directory, name).await
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_uncached_ci_task_stops_at_its_timeout() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let project = project_with_task(
            "slow",
            serde_json::json!({
                "command": "sh",
                "args": ["-c", "sleep 20"],
                "hermetic": false,
                "timeout": "1s",
            }),
        );

        let started = std::time::Instant::now();
        let output = run_uncached(&project, directory.path(), "slow")
            .await
            .expect("the task is reported, not an error");

        assert!(!output.success, "a timed-out task fails: {output:?}");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "the timeout ended the task after {:?}",
            started.elapsed()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_uncached_ci_task_is_retried_as_declared() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let project = project_with_task(
            "flaky",
            serde_json::json!({
                "command": "sh",
                "args": ["-c", "if [ -e attempted ]; then exit 0; fi; touch attempted; exit 1"],
                "hermetic": false,
                "retry": {"attempts": 1, "delay": "10ms"},
            }),
        );

        let output = run_uncached(&project, directory.path(), "flaky")
            .await
            .expect("task runs");

        assert!(output.success, "the second attempt passes: {output:?}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_host_ci_task_inherits_the_callers_environment_as_cuenv_task_does() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let project = project_with_task(
            "probe",
            serde_json::json!({
                "command": "sh",
                "args": ["-c", "test \"$CUENV_TEST_AMBIENT\" = inherited"],
                "hermetic": false,
            }),
        );

        let output = temp_env::async_with_vars(
            [("CUENV_TEST_AMBIENT", Some("inherited"))],
            Box::pin(run_uncached(&project, directory.path(), "probe")),
        )
        .await
        .expect("task runs");

        assert!(output.success, "{output:?}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_hermetic_ci_task_does_not_see_the_callers_environment() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let project = project_with_task(
            "probe",
            serde_json::json!({
                "command": "sh",
                "args": ["-c", "test -z \"$CUENV_TEST_AMBIENT\""],
            }),
        );

        let output = temp_env::async_with_vars(
            [("CUENV_TEST_AMBIENT", Some("leaked"))],
            Box::pin(run_uncached(&project, directory.path(), "probe")),
        )
        .await
        .expect("task runs");

        assert!(output.success, "{output:?}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_passthrough_in_a_task_env_reads_the_callers_value_in_a_hermetic_task() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let project = project_with_task(
            "probe",
            serde_json::json!({
                "command": "sh",
                "args": ["-c", "test \"$ACTOR\" = octocat"],
                "env": {"ACTOR": "cuenv:passthrough:CUENV_TEST_GITHUB_ACTOR"},
            }),
        );

        let output = temp_env::async_with_vars(
            [("CUENV_TEST_GITHUB_ACTOR", Some("octocat"))],
            Box::pin(run_uncached(&project, directory.path(), "probe")),
        )
        .await
        .expect("task runs");

        assert!(output.success, "{output:?}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_uncached_hermetic_ci_task_reads_only_its_declared_inputs() {
        let directory = tempfile::tempdir().expect("temporary directory");
        std::fs::write(directory.path().join("declared"), "declared").expect("file");
        std::fs::write(directory.path().join("undeclared"), "undeclared").expect("file");
        let project = project_with_task(
            "probe",
            serde_json::json!({
                "command": "sh",
                "args": ["-c", "test -e declared && test ! -e undeclared"],
                "inputs": ["declared"],
            }),
        );

        let output = run_uncached(&project, directory.path(), "probe")
            .await
            .expect("task runs");

        assert!(
            output.success,
            "a hermetic task runs in an execution root, as under `cuenv task`: {output:?}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_host_ci_task_runs_in_the_checkout() {
        let directory = tempfile::tempdir().expect("temporary directory");
        std::fs::write(directory.path().join("undeclared"), "in the checkout").expect("file");
        let project = project_with_task(
            "probe",
            serde_json::json!({
                "command": "sh",
                "args": ["-c", "test -e undeclared && printf done > out"],
                "hermetic": false,
            }),
        );

        let output = run_uncached(&project, directory.path(), "probe")
            .await
            .expect("task runs");

        assert!(output.success, "{output:?}");
        assert_eq!(
            std::fs::read(directory.path().join("out")).expect("written in the checkout"),
            b"done"
        );
    }
}
