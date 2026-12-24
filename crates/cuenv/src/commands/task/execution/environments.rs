//! The environment of each task of a run.
//!
//! A task receives the environment of the project it belongs to: that
//! project's runtime and tools, and the contexts active for it, which select
//! the scoped values the task pulls into its own `env`. A task of another
//! project, run as a dependency, receives its own project's, and never the
//! variables or secrets of the project the run was asked for.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use cuenv_core::Result;
use cuenv_core::context::{Consumer, ScopeRequest, scope_for};
use cuenv_core::environment::{Environment, ScopeSelection};
use cuenv_core::manifest::{Project, Runtime};
use cuenv_core::tasks::Task;
use cuenv_task_exec::{
    ExternalTaskName, ScopeProject, TaskEnvironmentFuture, TaskEnvironments, TaskScope,
};
use cuenv_tool_runtime::ResolvedToolActivationStep;
use tokio::sync::OnceCell;

/// The project whose tasks' environments are built.
#[derive(Clone, Copy)]
pub(super) struct ProjectEnvironmentSpec<'spec> {
    pub(super) manifest: &'spec Project,
    pub(super) project_root: &'spec Path,
    /// The selected environment (`-e`). It applies to every project of a
    /// run; a project that does not define it uses its base variables.
    pub(super) environment: Option<&'spec str>,
    /// Remote cache credentials withheld from project-controlled subprocesses.
    pub(super) withheld_env: &'spec BTreeSet<String>,
}

/// Builds the environment of one project's tasks: the runtime, the tools and
/// what its scoped values are selected with.
#[derive(Debug)]
pub(super) struct ProjectTaskEnvironments {
    /// The runtime's environment.
    runtime_env: Environment,
    activation_steps: Vec<ResolvedToolActivationStep>,
    /// The selected environment (`-e`) and the contexts active for a task,
    /// which the scoped values a task pulls are selected with.
    scope: ScopeSelection,
    /// The runtime the project's tasks run in, which a task may replace with
    /// one of its own.
    project_runtime: Option<Runtime>,
    project_root: PathBuf,
    /// The environments of the runtimes tasks declare for themselves, by
    /// runtime: a runtime shared by tasks is acquired once.
    task_runtimes: Mutex<BTreeMap<String, Arc<OnceCell<Environment>>>>,
}

impl ProjectTaskEnvironments {
    /// Validate the project's contexts, resolve its runtime and download its
    /// tools.
    pub(super) async fn prepare(spec: ProjectEnvironmentSpec<'_>) -> Result<Self> {
        let ProjectEnvironmentSpec {
            manifest,
            project_root,
            environment,
            withheld_env,
        } = spec;
        // The contexts are validated and the facts read here, once, and not
        // again for each task: no fact depends on the task.
        let scope = scope_for(ScopeRequest {
            definitions: &manifest.contexts,
            environment,
            consumer: Consumer::Task,
            directory: project_root,
        })?;
        Ok(Self {
            runtime_env: runtime_environment(manifest, project_root, withheld_env).await?,
            activation_steps: lockfile_activation_steps(manifest, project_root, withheld_env)
                .await?,
            scope,
            project_runtime: manifest.runtime.clone(),
            project_root: project_root.to_path_buf(),
            task_runtimes: Mutex::new(BTreeMap::new()),
        })
    }

    /// The environment of a task that declares a runtime of its own: that
    /// runtime's, under the project's scope, in place of the project's runtime
    /// and tools.
    async fn environment_with_runtime(&self, runtime: &Runtime) -> Result<Environment> {
        let key = serde_json::to_string(runtime).map_err(|error| {
            cuenv_core::Error::configuration(format!("cannot read a task's runtime: {error}"))
        })?;
        let cell = {
            let mut acquired = self
                .task_runtimes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Arc::clone(acquired.entry(key).or_default())
        };
        let withheld = self.runtime_env.withheld_names();
        let environment = cell
            .get_or_try_init(|| async {
                let mut environment = Environment::new();
                environment.withhold(withheld.iter().cloned());
                let variables = cuenv_core::runtime::resolve_task_runtime_environment(
                    &self.project_root,
                    runtime,
                    withheld,
                )
                .await?;
                for (key, value) in variables {
                    environment.set(key, value);
                }
                environment.set_scope(self.scope.clone());
                Ok::<_, cuenv_core::Error>(environment)
            })
            .await?;
        Ok(environment.clone())
    }

    /// The environment of one task: the project's, unless the task declares a
    /// runtime of its own.
    async fn environment_of(&self, task: &Task) -> Result<Option<Environment>> {
        match cuenv_core::runtime::task_runtime_override(task, self.project_runtime.as_ref()) {
            Some(runtime) => self.environment_with_runtime(runtime).await.map(Some),
            None => Ok(None),
        }
    }

    /// The environment of the project's tasks.
    pub(super) fn environment(&self) -> Environment {
        let mut environment = self.runtime_env.clone();
        environment.set_scope(self.scope.clone());
        for step in &self.activation_steps {
            let current = environment.get(&step.var);
            if let Some(new_value) =
                cuenv_tool_runtime::apply_resolved_tool_activation(current, step)
            {
                if environment.is_secret_var(&step.var) {
                    environment.set_secret(step.var.clone(), new_value);
                } else {
                    environment.set(step.var.clone(), new_value);
                }
            }
        }
        environment.withhold(self.runtime_env.withheld_names().iter().cloned());
        environment
    }
}

/// A project whose tasks run as dependencies. Nothing of it is resolved
/// until one of its tasks is about to run.
#[derive(Debug)]
struct ExternalProjectEnvironments {
    project: ScopeProject,
    environment: Option<String>,
    prepared: OnceCell<ProjectTaskEnvironments>,
}

/// The environment of each task of a run, by the project that owns it.
#[derive(Debug)]
pub(super) struct RunTaskEnvironments {
    /// The project the run was asked for.
    own: ProjectTaskEnvironments,
    /// The projects whose tasks run as dependencies, by what their tasks
    /// are qualified with.
    external: BTreeMap<String, ExternalProjectEnvironments>,
}

/// What the environments of a run are built from.
pub(super) struct RunEnvironments<'run> {
    /// The environments of the project the run was asked for.
    pub(super) own: ProjectTaskEnvironments,
    /// The tasks of the run, which say which other projects it reaches.
    pub(super) scope: &'run TaskScope,
    /// The selected environment (`-e`).
    pub(super) environment: Option<&'run str>,
}

impl RunTaskEnvironments {
    /// The environments of a run and of the other projects it reaches.
    pub(super) fn new(run: RunEnvironments<'_>) -> Self {
        let RunEnvironments {
            own,
            scope,
            environment,
        } = run;
        let external = scope
            .external_projects()
            .map(|(key, project)| {
                (
                    key.to_string(),
                    ExternalProjectEnvironments {
                        project: project.clone(),
                        environment: environment.map(str::to_string),
                        prepared: OnceCell::new(),
                    },
                )
            })
            .collect();
        Self { own, external }
    }

    /// The environment of a task of another project: that project's own.
    async fn external_environment(
        &self,
        external: ExternalTaskName<'_>,
        task: &Task,
    ) -> Result<Environment> {
        let Some(project) = self.external.get(external.project) else {
            return Err(cuenv_core::Error::configuration(format!(
                "Task '{}' belongs to project '{}', which this run has not loaded. It is not \
                 run with another project's environment",
                external.qualified(),
                external.project
            )));
        };
        let environments = project
            .prepared
            .get_or_try_init(|| {
                ProjectTaskEnvironments::prepare(ProjectEnvironmentSpec {
                    manifest: &project.project.manifest,
                    project_root: &project.project.root,
                    environment: project.environment.as_deref(),
                    withheld_env: self.own.runtime_env.withheld_names(),
                })
            })
            .await?;
        match environments.environment_of(task).await? {
            Some(environment) => Ok(environment),
            None => Ok(environments.environment()),
        }
    }
}

impl TaskEnvironments for RunTaskEnvironments {
    fn environment_for<'a>(&'a self, name: &'a str, task: &'a Task) -> TaskEnvironmentFuture<'a> {
        Box::pin(async move {
            if let Some(external) = ExternalTaskName::parse(name) {
                return self.external_environment(external, task).await.map(Some);
            }
            self.own.environment_of(task).await
        })
    }
}

async fn runtime_environment(
    manifest: &Project,
    project_root: &Path,
    withheld_env: &BTreeSet<String>,
) -> Result<Environment> {
    let mut runtime_env = Environment::new();
    runtime_env.withhold(withheld_env.iter().cloned());
    let runtime_env_vars = cuenv_core::runtime::resolve_runtime_environment_withheld(
        project_root,
        manifest.runtime.as_ref(),
        withheld_env,
    )
    .await?;
    for (key, value) in runtime_env_vars {
        runtime_env.set(key, value);
    }
    Ok(runtime_env)
}

/// The lockfile's tool activation steps, after downloading the tools; none
/// unless the project uses the tools runtime.
async fn lockfile_activation_steps(
    manifest: &Project,
    project_root: &Path,
    withheld_env: &BTreeSet<String>,
) -> Result<Vec<ResolvedToolActivationStep>> {
    if !matches!(manifest.runtime, Some(Runtime::Tools(_))) {
        return Ok(Vec::new());
    }
    crate::commands::tools::ensure_tools_downloaded_withheld(Some(project_root), withheld_env)
        .await
        .map_err(|e| cuenv_core::Error::configuration(format!("Failed to download tools: {e}")))?;
    let activation_steps =
        crate::commands::tools::resolve_tool_activation_steps(Some(project_root))
            .map_err(|e| {
                cuenv_core::Error::configuration(format!("Failed to resolve tools activation: {e}"))
            })?
            .unwrap_or_default();
    tracing::debug!(
        steps = activation_steps.len(),
        "Applying configured tool activation operations for task execution"
    );
    Ok(activation_steps)
}
