//! GitHub Actions job construction helpers.

use crate::workflow::emitter::GitHubActionsEmitter;
use crate::workflow::schema::{Environment, Job, RunsOn, Step};

use cuenv_ci::ir::{BuildStage, IntermediateRepresentation, OutputType, Task};
use indexmap::IndexMap;
use std::collections::{HashMap, HashSet};

/// How a regular GitHub Actions job should execute its main task.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TaskExecution {
    /// Run the task through `cuenv task ... --skip-dependencies`.
    #[default]
    Orchestrated,
    /// Run the task's IR command directly as a GitHub Actions step.
    Direct,
}

/// How a job should satisfy its need for the `cuenv` binary.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CuenvSetup {
    /// Render the normal `cuenv.setup` phase task inside the job.
    #[default]
    BuildInJob,
    /// Put the checkout's realized `.#cuenv` package on `PATH`.
    ///
    /// An earlier bootstrap job builds the package and publishes it, so the
    /// consuming runner substitutes it instead of compiling it. The store path
    /// identifies the package: the derivation is not bit-reproducible, so two
    /// valid builds of that path can differ byte for byte and must not be compared.
    RealizeNixPackage,
}

/// Options for building a simple GitHub Actions job.
#[derive(Debug, Clone, Default)]
pub struct SimpleJobOptions<'job> {
    /// Optional environment name for orchestrated execution.
    pub environment: Option<&'job str>,
    /// Optional working directory for monorepo jobs.
    pub project_path: Option<&'job str>,
    /// Whether to run the task through cuenv or directly.
    pub execution: TaskExecution,
    /// How the job should obtain the `cuenv` binary for orchestrated execution.
    pub cuenv_setup: CuenvSetup,
    /// The tasks a batched job runs, in dependency order. The task the job is
    /// built for then stands for the job itself (its name, runner, timeout and
    /// token setting) and each member gets a step of its own. Empty for a job
    /// that runs one task.
    pub members: &'job [Task],
}

impl<'job> SimpleJobOptions<'job> {
    /// Build options for a simple job that should execute via `cuenv task`.
    #[must_use]
    pub fn orchestrated(environment: Option<&'job str>, project_path: Option<&'job str>) -> Self {
        Self {
            environment,
            project_path,
            execution: TaskExecution::Orchestrated,
            cuenv_setup: CuenvSetup::BuildInJob,
            members: &[],
        }
    }

    /// Run `members` as the steps of the job, each after the members it
    /// depends on.
    #[must_use]
    pub const fn with_members(mut self, members: &'job [Task]) -> Self {
        self.members = members;
        self
    }

    /// Set how the job obtains the `cuenv` binary.
    #[must_use]
    pub const fn with_cuenv_setup(mut self, cuenv_setup: CuenvSetup) -> Self {
        self.cuenv_setup = cuenv_setup;
        self
    }

    /// Build options for a simple job that should run the IR command directly.
    #[must_use]
    pub fn direct(project_path: Option<&'job str>) -> Self {
        Self {
            environment: None,
            project_path,
            execution: TaskExecution::Direct,
            cuenv_setup: CuenvSetup::BuildInJob,
            members: &[],
        }
    }
}

/// Options for building an artifact aggregation job.
#[derive(Debug, Clone, Default)]
pub struct ArtifactAggregationJobOptions<'job> {
    /// Optional environment name for orchestrated execution.
    pub environment: Option<&'job str>,
    /// Jobs whose artifacts should be downloaded before the task runs.
    pub previous_jobs: &'job [String],
    /// Optional working directory for monorepo jobs.
    pub project_path: Option<&'job str>,
    /// How the job should obtain the `cuenv` binary.
    pub cuenv_setup: CuenvSetup,
}

/// Options for building matrix-expanded jobs.
#[derive(Debug, Clone, Default)]
pub struct MatrixJobOptions<'job> {
    /// Optional environment name for orchestrated execution.
    pub environment: Option<&'job str>,
    /// Optional per-architecture runner labels.
    pub arch_runners: Option<&'job HashMap<String, String>>,
    /// Jobs that must complete before each matrix job.
    pub previous_jobs: &'job [String],
    /// Optional working directory for monorepo jobs.
    pub project_path: Option<&'job str>,
    /// Whether to run the task through cuenv or directly.
    pub execution: TaskExecution,
    /// How orchestrated jobs should obtain the `cuenv` binary.
    pub cuenv_setup: CuenvSetup,
}

/// Options for building a cuenv bootstrap job.
#[derive(Debug, Clone)]
pub struct CuenvBootstrapJobOptions<'job> {
    /// Runner for the bootstrap job.
    pub runs_on: RunsOn,
    /// Display name for the bootstrap job.
    pub name: &'job str,
}

impl GitHubActionsEmitter {
    fn direct_execution_skipped_setup_task_ids(
        ir: &IntermediateRepresentation,
        execution: TaskExecution,
    ) -> HashSet<String> {
        if execution != TaskExecution::Direct {
            return HashSet::new();
        }

        let setup_tasks = ir.sorted_phase_tasks(BuildStage::Setup);
        let mut skipped: HashSet<String> = setup_tasks
            .iter()
            .filter(|task| task.contributor.as_deref() == Some("cuenv"))
            .map(|task| task.id.clone())
            .collect();

        let mut changed = true;
        while changed {
            changed = false;

            for task in &setup_tasks {
                if skipped.contains(&task.id) {
                    continue;
                }

                if task.depends_on.iter().any(|dep| skipped.contains(dep)) {
                    skipped.insert(task.id.clone());
                    changed = true;
                }
            }
        }

        skipped
    }

    fn cuenv_setup_task_ids(ir: &IntermediateRepresentation) -> HashSet<String> {
        ir.sorted_phase_tasks(BuildStage::Setup)
            .iter()
            .filter(|task| task.contributor.as_deref() == Some("cuenv"))
            .map(|task| task.id.clone())
            .collect()
    }

    fn skipped_setup_task_ids(
        ir: &IntermediateRepresentation,
        execution: TaskExecution,
        cuenv_setup: CuenvSetup,
    ) -> HashSet<String> {
        if execution == TaskExecution::Direct {
            return Self::direct_execution_skipped_setup_task_ids(ir, execution);
        }

        match cuenv_setup {
            CuenvSetup::BuildInJob => HashSet::new(),
            CuenvSetup::RealizeNixPackage => Self::cuenv_setup_task_ids(ir),
        }
    }

    fn realize_nix_cuenv_step() -> Step {
        Step::run(
            "set -euo pipefail\n\
             if ! command -v nix >/dev/null; then\n\
               if [ -f /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh ]; then\n\
                 . /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh\n\
               else\n\
                 . \"$HOME/.nix-profile/etc/profile.d/nix.sh\"\n\
               fi\n\
             fi\n\
             cuenv_package=\"$(nix build .#cuenv --no-link --print-out-paths -L --accept-flake-config)\"\n\
             echo \"$cuenv_package/bin\" >> \"$GITHUB_PATH\"",
        )
        .with_name("Add cuenv to PATH")
    }

    fn should_include_in_cuenv_bootstrap(
        task: &Task,
        skipped_setup_task_ids: &HashSet<String>,
        cuenv_setup_task_ids: &HashSet<String>,
    ) -> bool {
        !skipped_setup_task_ids.contains(&task.id) || cuenv_setup_task_ids.contains(&task.id)
    }

    /// Build a dedicated job that builds cuenv once per runner.
    ///
    /// The job renders:
    /// 1. Checkout
    /// 2. Bootstrap phase tasks (Nix install, etc.)
    /// 3. Setup tasks required before cuenv
    /// 4. The cuenv setup task itself
    ///
    /// Its job dependency makes consumers wait for the binary cache to hold the
    /// package, so they substitute it instead of each compiling it.
    ///
    /// Setup tasks that depend on cuenv (for example 1Password setup) are
    /// intentionally excluded. They run in downstream jobs after those jobs
    /// realize the package.
    #[must_use]
    pub fn build_cuenv_bootstrap_job(
        &self,
        ir: &IntermediateRepresentation,
        options: CuenvBootstrapJobOptions<'_>,
    ) -> Option<Job> {
        if !self.build_cuenv {
            return None;
        }

        let scoped_ir = Self::ir_for_job(ir, "");
        let ir = &scoped_ir;
        let cuenv_setup_task_ids = Self::cuenv_setup_task_ids(ir);
        if cuenv_setup_task_ids.is_empty() {
            return None;
        }

        let renderer = self.stage_renderer();
        let skipped_setup_task_ids =
            Self::direct_execution_skipped_setup_task_ids(ir, TaskExecution::Direct);
        let mut steps = Vec::new();

        steps.push(self.build_checkout_step(None, Some(2)));

        let bootstrap_steps = renderer.render_tasks(&ir.sorted_phase_tasks(BuildStage::Bootstrap));
        steps.extend(bootstrap_steps);

        for task in ir.sorted_phase_tasks(BuildStage::Setup) {
            if !Self::should_include_in_cuenv_bootstrap(
                task,
                &skipped_setup_task_ids,
                &cuenv_setup_task_ids,
            ) {
                continue;
            }

            steps.push(renderer.render_task(task));
        }

        Some(Job {
            permissions: Some(Self::required_permissions(
                ir.sorted_phase_tasks(BuildStage::Bootstrap)
                    .into_iter()
                    .chain(
                        ir.sorted_phase_tasks(BuildStage::Setup)
                            .into_iter()
                            .filter(|task| {
                                Self::should_include_in_cuenv_bootstrap(
                                    task,
                                    &skipped_setup_task_ids,
                                    &cuenv_setup_task_ids,
                                )
                            }),
                    ),
            )),
            name: Some(options.name.to_string()),
            runs_on: options.runs_on,
            needs: Vec::new(),
            if_condition: None,
            outputs: IndexMap::new(),
            strategy: None,
            environment: None,
            container: None,
            defaults: None,
            env: IndexMap::new(),
            concurrency: None,
            continue_on_error: None,
            timeout_minutes: Some(30),
            steps,
        })
    }

    /// Render phase tasks (bootstrap + setup) into GitHub Actions steps.
    ///
    /// Returns a tuple of:
    /// - `Vec<Step>` - rendered steps for bootstrap and setup phase tasks
    /// - `IndexMap<String, String>` - secret env vars that should be passed to task steps
    ///
    /// This uses `GitHubStageRenderer` to properly convert phase tasks into steps,
    /// handling both `uses:` action steps and `run:` command steps.
    #[must_use]
    pub fn render_phase_steps(
        &self,
        ir: &IntermediateRepresentation,
        execution: TaskExecution,
        cuenv_setup: CuenvSetup,
    ) -> (Vec<Step>, IndexMap<String, String>) {
        let renderer = self.stage_renderer();
        let mut steps = Vec::new();
        let mut secret_env_vars = IndexMap::new();
        for task in Self::emitted_phase_tasks(ir, execution, cuenv_setup) {
            steps.push(renderer.render_task(task));
            if task.phase == Some(BuildStage::Setup) {
                for (key, value) in &task.env {
                    secret_env_vars.insert(key.clone(), value.clone());
                }
            }
        }
        if execution == TaskExecution::Orchestrated && cuenv_setup == CuenvSetup::RealizeNixPackage
        {
            let bootstrap_count = ir.sorted_phase_tasks(BuildStage::Bootstrap).len();
            let setup_tasks = ir.sorted_phase_tasks(BuildStage::Setup);
            let skipped = Self::skipped_setup_task_ids(ir, execution, cuenv_setup);
            let requires_cuenv =
                Self::direct_execution_skipped_setup_task_ids(ir, TaskExecution::Direct);
            let insertion_index = setup_tasks
                .iter()
                .position(|task| requires_cuenv.contains(&task.id))
                .map_or(bootstrap_count, |index| {
                    bootstrap_count
                        + setup_tasks[..index]
                            .iter()
                            .filter(|task| !skipped.contains(&task.id))
                            .count()
                });
            steps.insert(insertion_index, Self::realize_nix_cuenv_step());
        }

        (steps, secret_env_vars)
    }

    pub(super) fn ir_for_job(
        ir: &IntermediateRepresentation,
        task_id: &str,
    ) -> IntermediateRepresentation {
        Self::ir_for_tasks(ir, &[task_id])
    }

    /// The IR with the phase tasks a job running `task_ids` takes: those
    /// without a task filter and those whose filter names one of the tasks.
    pub(super) fn ir_for_tasks(
        ir: &IntermediateRepresentation,
        task_ids: &[&str],
    ) -> IntermediateRepresentation {
        let mut scoped = ir.clone();
        scoped.tasks.retain(|task| {
            task.phase.is_none()
                || task.github_task_filter.is_empty()
                || task
                    .github_task_filter
                    .iter()
                    .any(|id| task_ids.contains(&id.as_str()))
        });
        scoped
    }

    /// Shared selection for rendering and permission calculation.
    pub(super) fn emitted_phase_tasks(
        ir: &IntermediateRepresentation,
        execution: TaskExecution,
        cuenv_setup: CuenvSetup,
    ) -> Vec<&Task> {
        let skipped = Self::skipped_setup_task_ids(ir, execution, cuenv_setup);
        ir.sorted_phase_tasks(BuildStage::Bootstrap)
            .into_iter()
            .chain(
                ir.sorted_phase_tasks(BuildStage::Setup)
                    .into_iter()
                    .filter(|task| !skipped.contains(&task.id)),
            )
            .collect()
    }

    fn task_job_environment(
        &self,
        task: &Task,
        ir: &IntermediateRepresentation,
        orchestrated_step: Option<&mut Step>,
    ) -> Option<Environment> {
        let approval = task
            .manual_approval
            .then_some(self.approval_environment.as_str());
        let cache_environment =
            orchestrated_step.and_then(|step| self.apply_remote_cache_step_env(step, ir, approval));
        approval
            .map(str::to_string)
            .or(cache_environment)
            .map(Environment::Name)
    }

    /// Build a simple job from an IR task (no matrix expansion).
    ///
    /// This method creates a single job that:
    /// 1. Checks out the repository
    /// 2. Runs bootstrap/setup phase tasks (Nix, cuenv, 1Password, etc.)
    /// 3. Runs the task either directly or with `--skip-dependencies`
    ///
    /// Use `build_matrix_jobs` for tasks with matrix configurations.
    ///
    /// # Arguments
    ///
    /// * `task` - IR task to build job for
    /// * `ir` - Intermediate representation containing phase tasks
    /// * `options` - Execution mode, optional environment, and working directory
    #[must_use]
    pub fn build_simple_job(
        &self,
        task: &Task,
        ir: &IntermediateRepresentation,
        options: &SimpleJobOptions<'_>,
    ) -> Job {
        let members: Vec<&Task> = if options.members.is_empty() {
            vec![task]
        } else {
            options.members.iter().collect()
        };
        let batched = !options.members.is_empty();
        let member_ids: Vec<&str> = members.iter().map(|member| member.id.as_str()).collect();
        let scoped_ir = Self::ir_for_tasks(ir, &member_ids);
        let ir = &scoped_ir;
        let mut steps = Vec::new();

        steps.push(self.build_checkout_step(Some(task), Some(2)));

        let (phase_steps, secret_env_vars) =
            self.render_phase_steps(ir, options.execution, options.cuenv_setup);
        steps.extend(phase_steps);

        for artifact in &task.artifact_downloads {
            let download_step = Step::uses("actions/download-artifact@v8")
                .with_name(format!("Download {}", artifact.name))
                .with_input("name", serde_yaml::Value::String(artifact.name.clone()))
                .with_input("path", serde_yaml::Value::String(artifact.path.clone()));
            steps.push(download_step);
        }

        let mut environment = None;
        for member in &members {
            let mut task_step = match options.execution {
                TaskExecution::Orchestrated => {
                    let task_command = options.environment.map_or_else(
                        || format!("cuenv task {} --skip-dependencies", member.id),
                        |env| format!("cuenv task {} -e {} --skip-dependencies", member.id, env),
                    );
                    let mut step = Step::run(task_command).with_name(member.label());
                    Self::add_github_context_env(&mut step);

                    for (key, value) in &member.env {
                        step.env.insert(
                            key.clone(),
                            crate::workflow::stage_renderer::transform_secret_ref(value),
                        );
                    }

                    step
                }
                TaskExecution::Direct => {
                    let mut step = self.stage_renderer().render_task(member);
                    Self::add_github_context_env(&mut step);
                    step
                }
            };

            if task_step.run.is_some()
                && let Some(path) = options.project_path
            {
                task_step = task_step.with_working_directory(path);
            }

            for (key, value) in &secret_env_vars {
                task_step.env.insert(
                    key.clone(),
                    crate::workflow::stage_renderer::transform_secret_ref(value),
                );
            }

            let member_environment = self.task_job_environment(
                member,
                ir,
                (options.execution == TaskExecution::Orchestrated).then_some(&mut task_step),
            );
            environment = environment.or(member_environment);
            if batched {
                Self::order_batch_step(&mut task_step, member, &members);
            }
            Self::push_task_step_with_custom(&mut steps, member, task_step);
        }

        let orchestrator_outputs: Vec<_> = task
            .outputs
            .iter()
            .filter(|o| o.output_type == OutputType::Orchestrator)
            .collect();

        if !orchestrator_outputs.is_empty() {
            let paths: Vec<String> = orchestrator_outputs
                .iter()
                .map(|o| o.path.clone())
                .collect();
            let mut upload_step = Step::uses("actions/upload-artifact@v7")
                .with_name("Upload artifacts")
                .with_input(
                    "name",
                    serde_yaml::Value::String(format!("{}-artifacts", task.id.replace('.', "-"))),
                )
                .with_input("path", serde_yaml::Value::String(paths.join("\n")));
            upload_step.with_inputs.insert(
                "if-no-files-found".to_string(),
                serde_yaml::Value::String("ignore".to_string()),
            );
            upload_step.with_inputs.insert(
                "include-hidden-files".to_string(),
                serde_yaml::Value::Bool(true),
            );
            steps.push(upload_step);
        }

        let mut job = Job {
            permissions: self.batch_permissions_option(
                &members,
                &Self::emitted_phase_tasks(ir, options.execution, options.cuenv_setup),
            ),
            name: Some(task.id.clone()),
            runs_on: self.runner_as_runs_on(),
            needs: Vec::new(),
            if_condition: None,
            outputs: IndexMap::new(),
            strategy: None,
            environment,
            container: None,
            defaults: None,
            env: IndexMap::new(),
            concurrency: None,
            continue_on_error: None,
            timeout_minutes: None,
            steps,
        };
        self.apply_task_github_job(
            task,
            &mut job,
            crate::workflow::emitter::RunnerOverridePolicy::Apply,
        );
        job
    }

    /// Build an artifact aggregation job from an IR task with `artifact_downloads`.
    ///
    /// This creates a job that:
    /// 1. Checks out the repository
    /// 2. Runs bootstrap/setup phase tasks
    /// 3. Downloads artifacts from previous jobs
    /// 4. Runs the task with params and `--skip-dependencies`
    ///
    /// Use this for tasks that aggregate outputs from matrix jobs (e.g., publish).
    ///
    /// # Arguments
    ///
    /// * `task` - IR task to build job for
    /// * `ir` - Intermediate representation containing phase tasks
    /// * `options` - Environment, dependencies, working directory, and cuenv setup mode
    #[must_use]
    pub fn build_artifact_aggregation_job(
        &self,
        task: &Task,
        ir: &IntermediateRepresentation,
        options: &ArtifactAggregationJobOptions<'_>,
    ) -> Job {
        let scoped_ir = Self::ir_for_job(ir, &task.id);
        let ir = &scoped_ir;
        let mut steps = Vec::new();

        steps.push(self.build_checkout_step(Some(task), Some(0)));

        let (phase_steps, secret_env_vars) =
            self.render_phase_steps(ir, TaskExecution::Orchestrated, options.cuenv_setup);
        steps.extend(phase_steps);

        for artifact in &task.artifact_downloads {
            for prev_job in options.previous_jobs {
                let source_prefix = artifact.name.replace('.', "-");
                if prev_job.starts_with(&source_prefix) || prev_job.contains(&artifact.name) {
                    let suffix = prev_job
                        .strip_prefix(&source_prefix)
                        .unwrap_or("")
                        .trim_start_matches('-');

                    let download_path = if suffix.is_empty() {
                        artifact.path.clone()
                    } else {
                        format!("{}/{}", artifact.path, suffix)
                    };

                    steps.push(
                        Step::uses("actions/download-artifact@v8")
                            .with_name(format!("Download {prev_job}"))
                            .with_input("name", serde_yaml::Value::String(prev_job.clone()))
                            .with_input("path", serde_yaml::Value::String(download_path)),
                    );
                }
            }
        }

        let task_command = options.environment.map_or_else(
            || format!("cuenv task {} --skip-dependencies", task.id),
            |env| format!("cuenv task {} -e {} --skip-dependencies", task.id, env),
        );

        let mut task_step = Step::run(&task_command).with_name(task.id.clone());
        Self::add_github_context_env(&mut task_step);

        if let Some(path) = options.project_path {
            task_step = task_step.with_working_directory(path);
        }

        for (key, value) in &task.params {
            task_step.env.insert(key.to_uppercase(), value.clone());
        }

        for (key, value) in &task.env {
            task_step.env.insert(
                key.clone(),
                crate::workflow::stage_renderer::transform_secret_ref(value),
            );
        }

        for (key, value) in secret_env_vars {
            task_step.env.insert(
                key,
                crate::workflow::stage_renderer::transform_secret_ref(&value),
            );
        }

        let environment = self.task_job_environment(task, ir, Some(&mut task_step));
        Self::push_task_step_with_custom(&mut steps, task, task_step);

        let mut job = Job {
            permissions: self.job_permissions_option(
                task,
                &Self::emitted_phase_tasks(ir, TaskExecution::Orchestrated, options.cuenv_setup),
            ),
            name: Some(task.id.clone()),
            runs_on: self.runner_as_runs_on(),
            needs: options.previous_jobs.to_vec(),
            if_condition: None,
            outputs: IndexMap::new(),
            strategy: None,
            environment,
            container: None,
            defaults: None,
            env: IndexMap::new(),
            concurrency: None,
            continue_on_error: None,
            timeout_minutes: Some(30),
            steps,
        };
        self.apply_task_github_job(
            task,
            &mut job,
            crate::workflow::emitter::RunnerOverridePolicy::Apply,
        );
        job
    }

    /// Build matrix-expanded jobs from an IR task with `matrix` configuration.
    ///
    /// This expands a single task into multiple jobs, one per matrix combination.
    /// Currently supports single-dimension matrix expansion (arch).
    ///
    /// Returns an `IndexMap` of `job_id` -> Job for each matrix combination.
    ///
    /// # Arguments
    ///
    /// * `task` - IR task with `matrix` configuration
    /// * `ir` - Intermediate representation containing phase tasks
    /// * `options` - Environment, runner, dependency, working directory, and cuenv setup options
    #[must_use]
    pub fn build_matrix_jobs(
        &self,
        task: &Task,
        ir: &IntermediateRepresentation,
        options: &MatrixJobOptions<'_>,
    ) -> IndexMap<String, Job> {
        let scoped_ir = Self::ir_for_job(ir, &task.id);
        let ir = &scoped_ir;
        let mut jobs = IndexMap::new();
        let base_job_id = task.id.replace(['.', ' '], "-");

        let Some(matrix) = &task.matrix else {
            return jobs;
        };

        if let Some(arch_values) = matrix.dimensions.get("arch") {
            for arch in arch_values {
                let job_id = format!("{base_job_id}-{arch}");

                let runner = options
                    .arch_runners
                    .and_then(|m| m.get(arch))
                    .cloned()
                    .unwrap_or_else(|| self.runner.clone());

                let mut steps = Vec::new();

                let default_depth = if options.execution == TaskExecution::Direct {
                    2
                } else {
                    0
                };
                steps.push(self.build_checkout_step(Some(task), Some(default_depth)));

                let (phase_steps, secret_env_vars) =
                    self.render_phase_steps(ir, options.execution, options.cuenv_setup);
                steps.extend(phase_steps);

                let mut task_step = match options.execution {
                    TaskExecution::Direct => self.stage_renderer().render_task(task),
                    TaskExecution::Orchestrated => Step::run(options.environment.map_or_else(
                        || format!("cuenv task {} --skip-dependencies", task.id),
                        |env| format!("cuenv task {} -e {} --skip-dependencies", task.id, env),
                    )),
                }
                .with_name(format!("{} ({arch})", task.id));
                Self::add_github_context_env(&mut task_step);

                if let Some(path) = options.project_path {
                    task_step = task_step.with_working_directory(path);
                }

                for (key, value) in &task.env {
                    task_step.env.insert(
                        key.clone(),
                        crate::workflow::stage_renderer::transform_secret_ref(value),
                    );
                }

                for (key, value) in &secret_env_vars {
                    task_step.env.insert(
                        key.clone(),
                        crate::workflow::stage_renderer::transform_secret_ref(value),
                    );
                }

                // Last, so a task that passes CUENV_ARCH through reads this job's
                // architecture rather than its own passthrough reference.
                task_step.env.insert("CUENV_ARCH".to_string(), arch.clone());

                let environment = self.task_job_environment(
                    task,
                    ir,
                    (options.execution == TaskExecution::Orchestrated).then_some(&mut task_step),
                );
                Self::push_task_step_with_custom(&mut steps, task, task_step);

                let artifact_path = if task.outputs.is_empty() {
                    "result/bin/*".to_string()
                } else {
                    task.outputs
                        .iter()
                        .map(|o| o.path.clone())
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                let mut upload_step = Step::uses("actions/upload-artifact@v7")
                    .with_name("Upload artifacts")
                    .with_input(
                        "name",
                        serde_yaml::Value::String(format!("{base_job_id}-{arch}")),
                    )
                    .with_input("path", serde_yaml::Value::String(artifact_path));
                upload_step.with_inputs.insert(
                    "if-no-files-found".to_string(),
                    serde_yaml::Value::String("ignore".to_string()),
                );
                upload_step.with_inputs.insert(
                    "include-hidden-files".to_string(),
                    serde_yaml::Value::Bool(true),
                );
                if options.execution == TaskExecution::Orchestrated || !task.outputs.is_empty() {
                    steps.push(upload_step);
                }

                let has_arch_runner = options
                    .arch_runners
                    .and_then(|runners| runners.get(arch))
                    .is_some();
                let mut job = Job {
                    permissions: self.job_permissions_option(
                        task,
                        &Self::emitted_phase_tasks(ir, options.execution, options.cuenv_setup),
                    ),
                    name: Some(format!("{} ({arch})", task.id)),
                    runs_on: RunsOn::Label(runner),
                    needs: options.previous_jobs.to_vec(),
                    if_condition: None,
                    outputs: IndexMap::new(),
                    strategy: None,
                    environment,
                    container: None,
                    defaults: None,
                    env: IndexMap::new(),
                    concurrency: None,
                    continue_on_error: None,
                    timeout_minutes: Some(60),
                    steps,
                };
                let runner_policy = if has_arch_runner {
                    crate::workflow::emitter::RunnerOverridePolicy::PreserveExisting
                } else {
                    crate::workflow::emitter::RunnerOverridePolicy::Apply
                };
                self.apply_task_github_job(task, &mut job, runner_policy);
                jobs.insert(job_id, job);
            }
        }

        jobs
    }

    /// Check if a task has matrix configuration.
    #[must_use]
    pub fn task_has_matrix(task: &Task) -> bool {
        task.matrix
            .as_ref()
            .is_some_and(|m| !m.dimensions.is_empty())
    }

    /// Give a batched member's step the id and condition that order it.
    ///
    /// A member runs unless the job was cancelled or a member it depends on,
    /// directly or through other members, failed. One failure therefore does
    /// not hide the results of members that do not depend on it, a member
    /// whose dependency failed does not run (`--skip-dependencies` would not
    /// stop it), and the job still fails. A dependency that was skipped for
    /// another reason, such as a change lane, does not stop its dependents.
    fn order_batch_step(step: &mut Step, member: &Task, members: &[&Task]) {
        step.id = Some(batch_step_id(&member.id));
        let mut upstream: Vec<&str> = Vec::new();
        let mut pending: Vec<&str> = member.depends_on.iter().map(String::as_str).collect();
        while let Some(id) = pending.pop() {
            if let Some(dependency) = members.iter().find(|m| m.id == id)
                && !upstream.contains(&id)
            {
                upstream.push(id);
                pending.extend(dependency.depends_on.iter().map(String::as_str));
            }
        }
        upstream.sort_by_key(|id| members.iter().position(|m| m.id == *id));
        let condition = std::iter::once("!cancelled()".to_string())
            .chain(
                upstream
                    .into_iter()
                    .map(|id| format!("steps.{}.outcome != 'failure'", batch_step_id(id))),
            )
            .collect::<Vec<_>>()
            .join(" && ");
        step.if_condition = Some(format!("${{{{ {condition} }}}}"));
    }

    /// Push any `steps.before`, then `task_step` (with its resolved step `id`), then any `steps.after`.
    fn push_task_step_with_custom(steps: &mut Vec<Step>, task: &Task, mut task_step: Step) {
        if task_step.id.is_none() {
            task_step.id = Self::task_step_id(task);
        }
        if let Some(custom) = task.github_job.as_ref().and_then(|j| j.steps.as_ref()) {
            for before in &custom.before {
                steps.push(Self::render_custom_step(before));
            }
            steps.push(task_step);
            for after in &custom.after {
                steps.push(Self::render_custom_step(after));
            }
        } else {
            steps.push(task_step);
        }
    }

    /// Check if a task has artifact downloads (aggregation task).
    #[must_use]
    pub const fn task_has_artifact_downloads(task: &Task) -> bool {
        !task.artifact_downloads.is_empty()
    }
}

/// The id of the step that runs a member of a batched job.
pub(super) fn batch_step_id(task_id: &str) -> String {
    task_id.replace(['.', ' '], "-")
}
