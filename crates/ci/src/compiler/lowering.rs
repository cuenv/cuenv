//! Lowering task nodes (tasks, groups and sequences) to IR tasks.

use super::{Compiler, CompilerError};
use crate::ir::{
    ArtifactDownload, CachePolicy, IntermediateRepresentation, OutputDeclaration, OutputType,
    SecretConfig, Task as IrTask,
};
use cuenv_core::ci::PipelineTask;
use cuenv_core::environment::ScopeSelection;
use cuenv_core::tasks::{InputPattern, Task, TaskGroup, TaskNode};
use cuenv_task_exec::TaskCommandExt as _;
use std::collections::{BTreeMap, BTreeSet, HashMap};

impl Compiler {
    /// Compile a single task by name to IR
    ///
    /// This method handles both single tasks and task groups, compiling them
    /// into an IR representation that can be executed.
    ///
    /// # Errors
    ///
    /// Returns `CompilerError` if the task is not found or compilation fails.
    pub fn compile_task(
        &self,
        task_name: &str,
    ) -> Result<IntermediateRepresentation, CompilerError> {
        let mut ir = IntermediateRepresentation::new(&self.project.name);

        // Find the task node
        let Some(task_node) = self.find_task_node(task_name) else {
            return Err(CompilerError::TaskNotFound(task_name.to_string()));
        };

        // Compile just this task node
        self.compile_task_node(task_name, task_node, &mut ir)?;

        Ok(ir)
    }

    /// Find a task node by name (handles dotted paths for nested tasks)
    /// Returns the TaskNode which can be a Task, Group, or List
    pub(super) fn find_task_node(&self, name: &str) -> Option<&TaskNode> {
        if let Some(node) = self.project.tasks.get(name) {
            return Some(node);
        }
        if let Some(node) = self.inline_task(name) {
            return Some(node);
        }
        let mut parts = name.split('.');
        let mut node = self.project.tasks.get(parts.next()?)?;
        for part in parts {
            node = match node {
                TaskNode::Group(group) => group.children.get(part)?,
                TaskNode::Sequence(steps) => steps.get(part.parse::<usize>().ok()?)?,
                TaskNode::Task(_) => return None,
            };
        }
        Some(node)
    }

    /// The task defined inline in the pipeline being compiled under `name`.
    ///
    /// An inline task is named by its `description`, as
    /// [`PipelineTask::task_name`] reads it.
    pub(super) fn inline_task(&self, name: &str) -> Option<&TaskNode> {
        self.inline_tasks()
            .find(|(inline, _)| *inline == name)
            .map(|(_, node)| node)
    }

    /// Every task defined inline in the pipeline being compiled, with its name.
    pub(super) fn inline_tasks(&self) -> impl Iterator<Item = (&str, &TaskNode)> {
        self.options
            .pipeline
            .iter()
            .flat_map(|pipeline| pipeline.tasks.iter())
            .filter_map(|entry| match entry {
                PipelineTask::Node(node @ TaskNode::Task(_)) => Some((entry.task_name(), node)),
                _ => None,
            })
    }

    /// Find a leaf task by name (handles dotted paths for nested tasks)
    pub(crate) fn find_task(&self, name: &str) -> Option<&Task> {
        match self.find_task_node(name) {
            Some(TaskNode::Task(task)) => Some(task),
            _ => None,
        }
    }

    /// Expand a dependency name to its leaf task names.
    ///
    /// If the dependency refers to:
    /// - A leaf Task: returns `[dep_name]`
    /// - A TaskGroup: returns all leaf children (recursively), sorted alphabetically
    /// - A Sequence: returns all leaf tasks in the sequence (recursively)
    /// - Non-existent: tries sibling resolution, then returns as-is for validation
    ///
    /// # Arguments
    /// * `dep_name` - The dependency name (may be simple like "build" or qualified like "docs.build")
    /// * `current_task_id` - The ID of the task that has this dependency (e.g., "docs.deploy")
    pub(super) fn expand_dependency_to_leaf_tasks(
        &self,
        dep_name: &str,
        current_task_id: &str,
    ) -> Vec<String> {
        // First, try direct lookup
        if let Some(node) = self.find_task_node(dep_name) {
            let mut result = Vec::new();
            Self::collect_leaf_task_names(dep_name, node, &mut result);
            result.sort();
            return result;
        }

        // Not found directly - try sibling resolution
        // If current task is "docs.deploy" and dep is "build", try "docs.build"
        if let Some(parent_path) = current_task_id.rsplit_once('.').map(|(parent, _)| parent) {
            let sibling_path = format!("{parent_path}.{dep_name}");
            if let Some(node) = self.find_task_node(&sibling_path) {
                let mut result = Vec::new();
                Self::collect_leaf_task_names(&sibling_path, node, &mut result);
                result.sort();
                return result;
            }
        }

        // Task not found - return as-is and let validation report the error
        vec![dep_name.to_string()]
    }

    /// Recursively collect all leaf task names from a TaskNode.
    /// This is a helper function, not a method, since it doesn't need compiler state.
    pub(super) fn collect_leaf_task_names(prefix: &str, node: &TaskNode, result: &mut Vec<String>) {
        match node {
            TaskNode::Task(_) => {
                result.push(prefix.to_string());
            }
            TaskNode::Group(group) => {
                for (child_name, child_node) in &group.children {
                    Self::collect_leaf_task_names(
                        &format!("{prefix}.{child_name}"),
                        child_node,
                        result,
                    );
                }
            }
            TaskNode::Sequence(steps) => {
                for (idx, child_node) in steps.iter().enumerate() {
                    Self::collect_leaf_task_names(&format!("{prefix}.{idx}"), child_node, result);
                }
            }
        }
    }

    /// Compile task nodes into IR tasks
    pub(super) fn compile_tasks(
        &self,
        tasks: &HashMap<String, TaskNode>,
        ir: &mut IntermediateRepresentation,
    ) -> Result<(), CompilerError> {
        // Sort keys for deterministic output
        let mut sorted_keys: Vec<_> = tasks.keys().collect();
        sorted_keys.sort();
        for name in sorted_keys {
            let task_node = &tasks[name];
            self.compile_task_node(name, task_node, ir)?;
        }
        Ok(())
    }

    /// Compile the tasks the pipeline defines inline, after the project's own.
    ///
    /// # Errors
    ///
    /// Fails when an inline task has the name of a project task or of another
    /// inline task, or when it cannot be lowered.
    pub(super) fn compile_inline_tasks(
        &self,
        ir: &mut IntermediateRepresentation,
    ) -> Result<(), CompilerError> {
        let mut seen = std::collections::HashSet::new();
        self.inline_tasks().try_for_each(|(name, node)| {
            // A project that already holds this very task (the runner adds
            // inline tasks to the project) compiled it with the rest.
            match self.project.tasks.get(name) {
                Some(existing) if existing == node => return Ok(()),
                Some(_) => return Err(CompilerError::InlineTaskNameClash(name.to_string())),
                None => {}
            }
            if !seen.insert(name) {
                return Err(CompilerError::InlineTaskNameClash(name.to_string()));
            }
            self.compile_task_node(name, node, ir)
        })
    }

    /// Compile a task node (handles tasks, groups, and lists)
    pub(super) fn compile_task_node(
        &self,
        name: &str,
        node: &TaskNode,
        ir: &mut IntermediateRepresentation,
    ) -> Result<(), CompilerError> {
        match node {
            TaskNode::Task(task) => {
                let ir_task = self.compile_single_task(name, task)?;
                ir.tasks.push(ir_task);
            }
            TaskNode::Group(group) => {
                self.compile_task_group(name, group, ir)?;
            }
            TaskNode::Sequence(steps) => {
                self.compile_task_sequence(name, steps, ir)?;
            }
        }
        Ok(())
    }

    /// Compile a task group (parallel execution)
    pub(super) fn compile_task_group(
        &self,
        prefix: &str,
        group: &TaskGroup,
        ir: &mut IntermediateRepresentation,
    ) -> Result<(), CompilerError> {
        let first = ir.tasks.len();
        // Sort keys for deterministic output
        let mut sorted_keys: Vec<_> = group.children.keys().collect();
        sorted_keys.sort();
        for name in sorted_keys {
            let child_node = &group.children[name];
            let task_name = format!("{prefix}.{name}");
            self.compile_task_node(&task_name, child_node, ir)?;
        }
        // What a group depends on, every task beneath it depends on, as a
        // run of the group orders them: a job of a child waits for the
        // group's dependencies of this project, and carries those of
        // another project, which a workflow of a job per task cannot run.
        let local: Vec<String> = group
            .depends_on
            .iter()
            .map(cuenv_core::tasks::TaskDependency::task_name)
            .filter(|dependency| !is_external(dependency))
            .flat_map(|dependency| self.expand_dependency_to_leaf_tasks(dependency, prefix))
            .collect();
        let external: Vec<&str> = group
            .depends_on
            .iter()
            .map(cuenv_core::tasks::TaskDependency::task_name)
            .filter(|dependency| is_external(dependency))
            .collect();
        for task in ir.tasks.iter_mut().skip(first) {
            for dependency in &local {
                if !task.depends_on.contains(dependency) {
                    task.depends_on.push(dependency.clone());
                }
            }
            for dependency in &external {
                if !task
                    .external_dependencies
                    .iter()
                    .any(|known| known == dependency)
                {
                    task.external_dependencies.push((*dependency).to_string());
                }
            }
        }
        Ok(())
    }

    /// Compile a task sequence (sequential execution)
    pub(super) fn compile_task_sequence(
        &self,
        prefix: &str,
        steps: &[TaskNode],
        ir: &mut IntermediateRepresentation,
    ) -> Result<(), CompilerError> {
        for (idx, child_node) in steps.iter().enumerate() {
            let task_name = format!("{prefix}.{idx}");
            self.compile_task_node(&task_name, child_node, ir)?;
        }
        Ok(())
    }

    /// A directly executed task runs without cuenv, so nothing would resolve a
    /// secret or passthrough in its environment. Matrix jobs set `CUENV_ARCH` themselves.
    fn reject_env_needing_cuenv(id: &str, task: &Task) -> Result<(), CompilerError> {
        let needs_cuenv = task
            .env
            .iter()
            .filter(|(name, value)| {
                value.as_str().map_or(true, |value| {
                    value.starts_with("cuenv:passthrough:") && name.as_str() != "CUENV_ARCH"
                })
            })
            .map(|(name, _)| name)
            .min();

        needs_cuenv.map_or(Ok(()), |name| {
            Err(CompilerError::InvalidTaskStructure(format!(
                "Task '{id}' sets ci.github.execution to \"direct\", but only cuenv can resolve its env var '{name}'"
            )))
        })
    }

    /// A job that runs the command itself has no cuenv to list the changed
    /// files, so a task that takes them as arguments cannot run that way.
    fn reject_changed_files_args(id: &str, task: &Task) -> Result<(), CompilerError> {
        if cuenv_core::tasks::has_changed_files(&task.args) {
            return Err(CompilerError::InvalidTaskStructure(format!(
                "Task '{id}' sets ci.github.execution to \"direct\", but only cuenv can list the changed files its arguments ask for"
            )));
        }
        Ok(())
    }

    /// Compile a single task to IR format.
    ///
    /// `id` need not name the task in this compiler's project: a node of a
    /// task graph is compiled under the name the graph gives it.
    pub(crate) fn compile_single_task(
        &self,
        id: &str,
        task: &Task,
    ) -> Result<IrTask, CompilerError> {
        // Convert command and args to array format
        let command = if !task.command.is_empty() {
            let mut cmd = vec![task.command.clone()];
            cmd.extend(task.args.clone());
            cmd
        } else if task.script.is_some() {
            // The invocation `cuenv task` runs: the task's script shell (bash
            // unless configured) with its shellOptions applied.
            let spec = task.command_spec(str::to_string).map_err(|error| {
                CompilerError::InvalidTaskStructure(format!("Task '{id}': {error}"))
            })?;
            std::iter::once(spec.program).chain(spec.args).collect()
        } else {
            return Err(CompilerError::InvalidTaskStructure(format!(
                "Task '{id}' has neither command nor script"
            )));
        };

        // A script's invocation already names its shell.
        let shell = task.shell.is_some() && task.script.is_none();

        let github_execution = task
            .ci
            .as_ref()
            .and_then(|ci| ci.github.as_ref())
            .and_then(|gh| gh.execution);
        if github_execution.is_some() {
            Self::reject_env_needing_cuenv(id, task)?;
            Self::reject_changed_files_args(id, task)?;
        }

        // Convert environment variables (filter out complex JSON values)
        // A scoped value takes the pipeline's environment, else its default;
        // a context cannot be known when the workflow is written.
        let scope = ScopeSelection {
            environment: self
                .options
                .pipeline
                .as_ref()
                .and_then(|pipeline| pipeline.environment.clone()),
            contexts: Vec::new(),
        };
        let selected =
            cuenv_task_exec::env::select_scoped(id, &task.env, &scope).map_err(|error| {
                CompilerError::InvalidTaskStructure(format!("Task '{id}': {error}"))
            })?;
        let env: BTreeMap<String, String> = selected
            .iter()
            .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
            .collect();

        // Extract secrets (simplified - would integrate with secret resolver)
        let secrets: BTreeMap<String, SecretConfig> = BTreeMap::new();

        // The IR lists the paths of the task's own project. A file
        // reference starts from another directory, which trigger derivation
        // binds and checks; it is never lowered to a string here, where it
        // would read as a path of this project.
        let inputs: Vec<String> = task
            .input_patterns()
            .filter_map(|pattern| match pattern {
                InputPattern::Project(path) => Some(path.to_owned()),
                InputPattern::Anchored { .. } => None,
            })
            .collect();

        // Convert outputs - use Orchestrator in CI mode for cross-job artifact sharing
        let output_type = if self.options.ci_mode {
            OutputType::Orchestrator
        } else {
            OutputType::Cas
        };
        let outputs: Vec<OutputDeclaration> = task
            .outputs
            .iter()
            .map(|path| OutputDeclaration {
                path: path.clone(),
                output_type,
            })
            .collect();

        // Convert task output references to artifact downloads (CI mode only)
        let artifact_downloads: Vec<ArtifactDownload> = if self.options.ci_mode {
            task.iter_task_output_names()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .map(|task_name| {
                    // Use the task name to construct artifact name
                    // The path should match where the artifact was uploaded from
                    ArtifactDownload {
                        name: artifact_name_for_task(task_name),
                        path: task_name.replace('.', "/"),
                        filter: String::new(),
                    }
                })
                .collect()
        } else {
            vec![]
        };

        // Determine cache policy
        let cache_policy = if task.labels.contains(&"deployment".to_string()) {
            CachePolicy::Disabled
        } else {
            self.options.default_cache_policy
        };

        // Determine if this is a deployment task
        let deployment = task.labels.contains(&"deployment".to_string());

        let github_job = task
            .ci
            .as_ref()
            .and_then(|ci| ci.github.as_ref())
            .filter(|gh| !gh.job.is_empty())
            .map(|gh| gh.job.clone());
        let concurrency_group = github_job
            .as_ref()
            .and_then(|job| job.concurrency.as_ref())
            .and_then(|c| c.group.clone());

        Ok(IrTask {
            id: id.to_string(),
            runtime: None, // Would be set based on Nix flake configuration
            command,
            shell,
            env,
            secrets,
            resources: None, // Would extract from task metadata if available
            concurrency_group,
            inputs,
            outputs,
            depends_on: task
                .depends_on
                .iter()
                .filter(|dependency| !is_external(dependency.task_name()))
                .flat_map(|d| self.expand_dependency_to_leaf_tasks(d.task_name(), id))
                .collect(),
            external_dependencies: task
                .depends_on
                .iter()
                .map(cuenv_core::tasks::TaskDependency::task_name)
                .filter(|dependency| is_external(dependency))
                .map(str::to_string)
                .collect(),
            cleanup: task.cleanup_names().map(str::to_string).collect(),
            cache_policy,
            deployment,
            manual_approval: false, // Would come from task metadata
            matrix: None,
            artifact_downloads,
            params: BTreeMap::new(),
            // Phase task fields (not applicable for regular tasks)
            phase: None,
            label: None,
            priority: None,
            contributor: None,
            condition: None,
            github_task_filter: Vec::new(),
            github_permissions: task
                .ci
                .as_ref()
                .and_then(|ci| ci.github.as_ref())
                .and_then(|gh| gh.permissions.as_ref())
                .cloned()
                .unwrap_or_default(),
            github_permissions_mode: if task
                .ci
                .as_ref()
                .and_then(|ci| ci.github.as_ref())
                .and_then(|gh| gh.permissions.as_ref())
                .is_some_and(BTreeMap::is_empty)
            {
                crate::ir::GitHubPermissionsMode::ExplicitEmpty
            } else {
                crate::ir::GitHubPermissionsMode::Inferred
            },
            github_execution,
            github_job,
            provider_hints: None,
        })
    }

    /// Fix artifact download paths to use actual upstream task output paths.
    ///
    /// During initial compilation, artifact_downloads are created with paths derived
    /// from task names (e.g., "docs.build" → "docs/build"). This post-processing step
    /// updates those paths to use the actual output paths from the upstream tasks
    /// (e.g., "docs/dist" if that's what docs.build outputs).
    pub(super) fn fix_artifact_download_paths(ir: &mut IntermediateRepresentation) {
        // Build a lookup map: artifact name → first output path. Key by the
        // same name the download was generated with (`docs.build` →
        // `docs-build-artifacts`); reversing that mapping is lossy for task
        // names that contain hyphens.
        let task_outputs: HashMap<String, String> = ir
            .tasks
            .iter()
            .filter_map(|task| {
                task.outputs
                    .first()
                    .map(|output| (artifact_name_for_task(&task.id), output.path.clone()))
            })
            .collect();

        // Update artifact downloads to use actual upstream output paths
        for task in &mut ir.tasks {
            for download in &mut task.artifact_downloads {
                // If we have the upstream task's output path, use it
                if let Some(output_path) = task_outputs.get(&download.name) {
                    download.path.clone_from(output_path);
                }
            }
        }
    }
}

/// Name of the artifact that carries a task's outputs between CI jobs.
fn artifact_name_for_task(task_id: &str) -> String {
    format!("{}-artifacts", task_id.replace('.', "-"))
}

/// Whether a dependency names a task of another project (`#project:task`).
fn is_external(dependency: &str) -> bool {
    dependency.starts_with('#')
}
