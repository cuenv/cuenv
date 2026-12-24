//! CI trigger condition and path derivation.

use super::{Compiler, CompilerError};
use crate::configuration::{directory_filter, is_special_in_github_filter};
use crate::ir::{ManualTriggerConfig, TriggerCondition, WorkflowDispatchInputDef};
use cuenv_core::ci::{ManualTrigger, Pipeline};
use cuenv_core::tasks::file_references::{for_task, path_problem};
use cuenv_core::tasks::{FilesAnchor, InputPattern, TaskNode, anchored_path_problem};
use cuenv_task_exec::TaskIndex;
use std::collections::{BTreeMap, HashSet};
use std::path::{Component, Path, PathBuf};

/// What the tasks a pipeline reaches read, as trigger derivation sees it.
#[derive(Default)]
pub(super) struct PipelineInputs {
    /// Every path input of every reached task, relative to the project.
    patterns: HashSet<String>,
    /// Every path of a file reference of every reached task: its anchor's
    /// directory relative to the module root (empty for the root), and the
    /// path relative to that directory.
    anchored: HashSet<(String, String)>,
    /// A reached task has no inputs, or does not resolve. Such a task
    /// always runs, so any file of the project can affect the pipeline.
    whole_project: bool,
    /// Tasks already walked, so a dependency cycle ends.
    visited: HashSet<String>,
    /// Why a reached node cannot run: problems recorded against it when the
    /// project's value was read, and file references that do not bind.
    problems: Vec<String>,
}

impl Compiler {
    /// Walk what `pipeline` reaches: the inputs trigger derivation reads,
    /// with every file reference bound to its anchor's directory.
    ///
    /// # Errors
    ///
    /// Fails when a reached node cannot run: the pipeline or a reached task
    /// has a problem recorded when the project's value was read, or a file
    /// reference names a project the module does not have or a path that
    /// breaks the rules every reference path follows. Whether a path
    /// matches any file is not checked: `cuenv sync ci` must not depend on
    /// a working tree.
    pub(super) fn reached_inputs(
        &self,
        pipeline: &Pipeline,
    ) -> Result<PipelineInputs, CompilerError> {
        let mut inputs = PipelineInputs::default();
        let pipeline_name = self.options.pipeline_name.as_deref().unwrap_or_default();
        if !pipeline_name.is_empty() {
            inputs
                .problems
                .extend_from_slice(self.project.diagnostics.pipeline(pipeline_name));
        }
        for task in pipeline.flat_tasks().iter() {
            self.collect_task_inputs(task.task_name(), &mut inputs);
        }
        if inputs.problems.is_empty() {
            Ok(inputs)
        } else {
            Err(CompilerError::UnrunnableNodes {
                pipeline: pipeline_name.to_string(),
                problems: std::mem::take(&mut inputs.problems),
            })
        }
    }

    /// Build trigger condition for a pipeline from its configuration.
    pub(super) fn build_trigger_condition(
        &self,
        pipeline: &Pipeline,
        inputs: &PipelineInputs,
    ) -> TriggerCondition {
        let when = pipeline.when.as_ref();

        let branches = when
            .and_then(|w| w.branch.as_ref())
            .map_or_default(cuenv_core::ci::StringOrVec::to_vec);

        let tags = when
            .and_then(|w| w.tag.as_ref())
            .map_or_default(cuenv_core::ci::StringOrVec::to_vec);

        let pull_request = when
            .and_then(|w| w.pull_request.as_ref())
            .map(cuenv_core::ci::PullRequestTrigger::is_enabled);

        let pull_request_config = when
            .and_then(|w| w.pull_request.as_ref())
            .and_then(cuenv_core::ci::PullRequestTrigger::as_detailed)
            .map(|cfg| crate::ir::PullRequestTriggerIr {
                types: cfg.types.clone(),
                branches: cfg.branches.clone(),
                paths: cfg.paths.clone(),
                paths_ignore: cfg.paths_ignore.clone(),
            });

        let merge_group = when
            .and_then(|w| w.merge_group.as_ref())
            .and_then(cuenv_core::ci::MergeGroupTrigger::resolved_types)
            .map(|types| crate::ir::MergeGroupTriggerIr { types });

        let workflow_run = when.and_then(|w| w.workflow_run.as_ref()).map(|wr| {
            let types = if wr.types.is_empty() {
                vec!["completed".to_string()]
            } else {
                wr.types.clone()
            };
            crate::ir::WorkflowRunTriggerIr {
                workflows: wr.workflows.clone(),
                types,
                branches: wr.branches.clone(),
            }
        });

        let scheduled = when
            .and_then(|w| w.scheduled.as_ref())
            .map_or_default(cuenv_core::ci::StringOrVec::to_vec);

        let release = when.and_then(|w| w.release.clone()).unwrap_or_default();

        let manual = when.and_then(|w| w.manual.as_ref()).map(|m| match m {
            ManualTrigger::Enabled(enabled) => ManualTriggerConfig {
                enabled: *enabled,
                inputs: BTreeMap::new(),
            },
            ManualTrigger::WithInputs(inputs) => ManualTriggerConfig {
                enabled: true,
                inputs: inputs
                    .iter()
                    .map(|(k, v)| {
                        (
                            k.clone(),
                            WorkflowDispatchInputDef {
                                description: v.description.clone(),
                                required: v.required.unwrap_or(false),
                                default: v.default.clone(),
                                input_type: v.input_type.clone(),
                                options: v.options.clone().unwrap_or_default(),
                            },
                        )
                    })
                    .collect(),
            },
        });

        let should_derive_paths = pipeline
            .derive_paths
            .unwrap_or_else(|| !branches.is_empty() || pull_request == Some(true));

        let paths = if should_derive_paths {
            self.derive_trigger_paths(inputs)
        } else {
            Vec::new()
        };

        TriggerCondition {
            branches,
            tags,
            pull_request,
            pull_request_config,
            merge_group,
            workflow_run,
            scheduled,
            release,
            manual,
            paths,
        }
    }

    /// The path filters under which a workflow for `pipeline` must start.
    ///
    /// They are a superset of the changes that affect a task of the
    /// pipeline, by construction. The one exception is an input with a `..`
    /// segment inside the repository: it is emitted at the path it resolves
    /// to, while `cuenv ci` selects its task on any change until such inputs
    /// are rejected. GitHub's filter syntax is not the
    /// glob dialect inputs are matched with at runtime (`*` stops at `/`
    /// there, and `?`, `+`, `[]` and a leading `!` mean something else), so
    /// no glob is translated: an input contributes its literal directory
    /// prefix, and `cuenv ci` does the precise selection once the workflow
    /// has started. A workflow that starts too often costs a run that
    /// selects nothing; one that does not start skips work silently.
    fn derive_trigger_paths(&self, inputs: &PipelineInputs) -> Vec<String> {
        let project_path = self.options.project_path.as_deref();
        let mut paths = HashSet::new();
        // A file reference's paths, and the inputs of another project's
        // task, start from their directory, in the same module-relative
        // frame as every other path here, and are read the same way.
        for (directory, path) in &inputs.anchored {
            paths.extend(input_filters(Some(directory), path));
        }
        for input in &inputs.patterns {
            paths.extend(input_filters(project_path, input));
        }

        if inputs.whole_project || (inputs.patterns.is_empty() && inputs.anchored.is_empty()) {
            add_project_fallback_path(project_path, &mut paths);
        }

        self.add_implicit_cue_trigger_paths(&mut paths);
        self.add_nix_flake_trigger_paths(&mut paths);
        self.add_workspace_dependency_paths(&mut paths);

        let mut result: Vec<_> = paths.into_iter().collect();
        result.sort();
        result
    }

    /// Add the path filters for a change to the project's configuration.
    ///
    /// A change to the CUE a project is built from selects every task of the
    /// project at runtime, so the workflow has to start for it: the project's
    /// own files, the same-package files of the directories above it, every
    /// package it imports, what its `@embed` attributes read, and `cue.mod`.
    /// They come from the CUE loader. Where the instance cannot be loaded
    /// (the compiler was given no module root, as when it compiles a project
    /// that is not on disk), the project's `env.cue` and `schema/` stand in.
    fn add_implicit_cue_trigger_paths(&self, paths: &mut HashSet<String>) {
        if let Some(sources) = self.configuration_sources() {
            paths.extend(crate::configuration::trigger_paths(&sources));
            return;
        }

        for input in ["env.cue", "schema/**"] {
            if let Some(derived) =
                trigger_paths_for_input(self.options.project_path.as_deref(), input)
            {
                paths.extend(derived);
            }
        }

        paths.insert("cue.mod/**".to_string());
    }

    /// Add the path filters for a change to the Nix flake a project's runtime
    /// resolves.
    ///
    /// A bare flake reference resolves to the nearest `flake.nix` at or above
    /// the project, and a change to that flake or its lock selects every task
    /// at runtime. Which directory holds it is known only on disk, so the
    /// flake files of the project and of every directory above it up to the
    /// module root are listed: a superset costs a run that selects nothing.
    fn add_nix_flake_trigger_paths(&self, paths: &mut HashSet<String>) {
        use cuenv_core::manifest::Runtime;

        let Some(Runtime::Nix(runtime)) = &self.project.runtime else {
            return;
        };
        if !(runtime.flake.is_empty() || runtime.flake == ".") {
            return;
        }
        let project = self
            .options
            .project_path
            .as_deref()
            .filter(|path| !path.is_empty() && *path != ".");
        let mut directory = project.map(PathBuf::from);
        loop {
            for file in ["flake.nix", "flake.lock"] {
                let name = directory.as_ref().map_or_else(
                    || file.to_string(),
                    |dir| dir.join(file).to_string_lossy().replace('\\', "/"),
                );
                paths.insert(name);
            }
            directory = match directory {
                Some(dir) => dir
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                    .map(Path::to_path_buf),
                None => break,
            };
        }
    }

    /// What the project's instance is built from, when it can be loaded.
    fn configuration_sources(&self) -> Option<cuengine::InstanceSources> {
        const PACKAGE: &str = "cuenv";
        let module_root = self.options.module_root.as_ref()?;
        let directory = match self.options.project_path.as_deref() {
            Some(project_path) if !project_path.is_empty() && project_path != "." => {
                module_root.join(project_path)
            }
            _ => module_root.clone(),
        };
        cuengine::instance_sources(module_root, &directory, PACKAGE)
            .inspect_err(|error| {
                tracing::debug!(
                    directory = %directory.display(),
                    %error,
                    "Could not list the project's CUE files; using its env.cue for triggers"
                );
            })
            .ok()
    }

    /// Adds paths for workspace member dependencies (direct and transitive).
    ///
    /// If the current project is a member of a workspace (JS/npm, pnpm, or Cargo),
    /// this finds all other workspace members that this project depends on and
    /// adds their paths to the trigger paths.
    ///
    /// # Supported Workspace Types
    /// - npm/yarn workspaces (package.json)
    /// - pnpm workspaces (pnpm-workspace.yaml)
    /// - Cargo workspaces (Cargo.toml)
    ///
    /// # Testing
    /// Core dependency resolution logic is tested in `cuenv_workspaces::Workspace`.
    /// See `crates/workspaces/src/core/types.rs` for unit tests covering direct,
    /// transitive, and circular dependency resolution.
    fn add_workspace_dependency_paths(&self, paths: &mut HashSet<String>) {
        use cuenv_workspaces::{
            CargoTomlDiscovery, PackageJsonDiscovery, PnpmWorkspaceDiscovery, Workspace,
            WorkspaceDiscovery,
        };

        let Some(ref project_path) = self.options.project_path else {
            return;
        };

        if project_path == "." {
            return;
        }

        let module_root = self
            .options
            .module_root
            .clone()
            .or_else(|| self.options.project_root.clone())
            .unwrap_or_else(|| PathBuf::from("."));

        // Every kind of workspace the module holds counts: a `package.json`
        // without a `workspaces` field is not the JS workspace, and a module
        // of JS and Rust members has both. Each one that has the project as a
        // member adds the paths of what the project depends on.
        let workspaces: [Option<Workspace>; 3] = [
            PackageJsonDiscovery.discover(&module_root).ok(),
            PnpmWorkspaceDiscovery.discover(&module_root).ok(),
            CargoTomlDiscovery.discover(&module_root).ok(),
        ];

        let project_path_buf = Path::new(project_path);
        for workspace in workspaces.into_iter().flatten() {
            let Some(current_member) = workspace.find_member_by_path(project_path_buf) else {
                continue;
            };
            for dep_path in workspace.resolve_workspace_dependency_paths(&current_member.name) {
                let dep_path = dep_path.to_string_lossy();
                paths.extend(
                    trigger_paths_for_input(Some(&dep_path), "")
                        .unwrap_or_else(|| vec![directory_filter(&[])]),
                );
            }
        }
    }

    fn collect_task_inputs(&self, task_name: &str, inputs: &mut PipelineInputs) {
        if task_name.starts_with('#') {
            self.collect_external_inputs(None, task_name, inputs);
            return;
        }
        if !inputs.visited.insert(task_name.to_string()) {
            return;
        }
        match self.find_task_node(task_name) {
            Some(node) => self.collect_inputs_from_node(
                WalkedNode {
                    owner: &WalkOwner::Compiled,
                    name: task_name,
                    node,
                },
                inputs,
            ),
            // Nothing is known about what an unresolved task reads.
            None => inputs.whole_project = true,
        }
    }

    /// Follow a dependency on a task of another project (`#project:task`),
    /// written in the project at `from` (`None` for the project being
    /// compiled), into that project: what it reads triggers the pipeline as
    /// it would select the task at runtime. The project's name is bound
    /// among what the project at `from` imports.
    fn collect_external_inputs(
        &self,
        from: Option<&Path>,
        dependency: &str,
        inputs: &mut PipelineInputs,
    ) {
        let Some((project, task)) = dependency
            .strip_prefix('#')
            .and_then(|reference| reference.split_once(':'))
        else {
            inputs.whole_project = true;
            return;
        };
        let Some(projects) = self.options.module_projects.as_ref() else {
            // Nothing is known about what the other project reads.
            inputs.whole_project = true;
            return;
        };
        let located = self.bind_project(from, project).and_then(|directory| {
            projects
                .get(&directory)
                .map(|found| (directory.clone(), found))
                .ok_or_else(|| {
                    format!(
                        "project '{project}' at `{}` is not among the projects of this module",
                        directory.display()
                    )
                })
        });
        let (directory, found) = match located {
            Ok(located) => located,
            Err(problem) => {
                inputs
                    .problems
                    .push(format!("dependency '{dependency}': {problem}"));
                return;
            }
        };
        let producer = Producer {
            name: project,
            directory: &directory,
            project: found,
        };
        self.collect_producer_task(&producer, task, inputs);
    }

    /// Walk the task called `task` of another project: the one a dependency
    /// names, or one of that project's own dependencies, which its tasks
    /// name without a project.
    fn collect_producer_task(
        &self,
        producer: &Producer<'_>,
        task: &str,
        inputs: &mut PipelineInputs,
    ) {
        let Producer { name, project, .. } = *producer;
        let node = TaskIndex::build(&project.tasks).ok().and_then(|index| {
            index
                .resolve(task)
                .ok()
                .map(|entry| (entry.name.clone(), entry.node.clone()))
        });
        let Some((resolved, node)) = node else {
            inputs.problems.push(format!(
                "dependency '#{name}:{task}': project '{name}' has no task '{task}'"
            ));
            return;
        };
        // Project names are unique in a module: the name and the task say
        // which task of which directory this is.
        if !inputs.visited.insert(format!("#{name}:{resolved}")) {
            return;
        }
        self.collect_inputs_from_node(
            WalkedNode {
                owner: &WalkOwner::External(*producer),
                name: &resolved,
                node: &node,
            },
            inputs,
        );
    }

    fn collect_inputs_from_node(&self, walked: WalkedNode<'_>, inputs: &mut PipelineInputs) {
        let WalkedNode { owner, name, node } = walked;
        let project = match owner {
            WalkOwner::Compiled => &self.project,
            WalkOwner::External(producer) => producer.project,
        };
        inputs.problems.extend(
            project
                .diagnostics
                .task(name)
                .iter()
                .map(|problem| owner.worded(problem)),
        );
        for dep in node.depends_on() {
            self.collect_dependency(owner, dep.task_name(), inputs);
        }
        match node {
            TaskNode::Task(task) => {
                self.collect_task_patterns(WalkedTask { owner, name, task }, inputs);
            }
            TaskNode::Group(group) => {
                for (child, child_node) in &group.children {
                    self.collect_inputs_from_node(
                        WalkedNode {
                            owner,
                            name: &format!("{name}.{child}"),
                            node: child_node,
                        },
                        inputs,
                    );
                }
            }
            TaskNode::Sequence(steps) => {
                for (index, child_node) in steps.iter().enumerate() {
                    self.collect_inputs_from_node(
                        WalkedNode {
                            owner,
                            name: &format!("{name}[{index}]"),
                            node: child_node,
                        },
                        inputs,
                    );
                }
            }
        }
    }

    /// Follow one dependency of a node of `owner`: a task of `owner` by its
    /// own name, a task of a project `owner` imports as `#project:task`,
    /// whose name is bound among what `owner` imports.
    fn collect_dependency(
        &self,
        owner: &WalkOwner<'_>,
        dependency: &str,
        inputs: &mut PipelineInputs,
    ) {
        match owner {
            WalkOwner::Compiled => self.collect_task_inputs(dependency, inputs),
            WalkOwner::External(producer) if dependency.starts_with('#') => {
                self.collect_external_inputs(Some(producer.directory), dependency, inputs);
            }
            WalkOwner::External(producer) => {
                self.collect_producer_task(producer, dependency, inputs);
            }
        }
    }

    /// The patterns one task of `owner` reads, each in the module-relative
    /// frame of trigger paths.
    fn collect_task_patterns(&self, walked: WalkedTask<'_>, inputs: &mut PipelineInputs) {
        let WalkedTask { owner, name, task } = walked;
        let mut declared = 0_usize;
        for pattern in task.input_patterns() {
            declared += 1;
            match (pattern, owner) {
                (InputPattern::Project(path), WalkOwner::Compiled) => {
                    inputs.patterns.insert(path.to_owned());
                }
                (InputPattern::Project(path), WalkOwner::External(producer)) => {
                    inputs
                        .anchored
                        .insert((forward_slashes(producer.directory), path.to_owned()));
                }
                (InputPattern::Anchored { anchor, path }, _) => {
                    match self.bind(owner.directory(), anchor, path) {
                        Ok(directory) => {
                            inputs.anchored.insert((directory, path.to_owned()));
                        }
                        Err(problem) => {
                            inputs.problems.push(owner.worded(&for_task(
                                name,
                                task.source.as_ref(),
                                &problem,
                            )));
                        }
                    }
                }
            }
        }
        // A task without inputs always runs. A task that reads other tasks'
        // outputs is triggered through those tasks, its dependencies.
        if declared == 0 && task.iter_task_output_names().next().is_none() {
            match owner {
                WalkOwner::Compiled => inputs.whole_project = true,
                WalkOwner::External(producer) => {
                    inputs
                        .anchored
                        .insert((forward_slashes(producer.directory), String::new()));
                }
            }
        }
    }

    /// The module-relative directory one path of a file reference of the
    /// project at `from` (`None` for the project being compiled) starts
    /// from, once the path is known to follow the rules every reference
    /// path follows.
    fn bind(
        &self,
        from: Option<&Path>,
        anchor: &FilesAnchor,
        path: &str,
    ) -> Result<String, String> {
        if let Some(problem) = anchored_path_problem(path) {
            return Err(path_problem(anchor, path, problem));
        }
        match anchor {
            FilesAnchor::Module => Ok(String::new()),
            // Bound among what the project imports, as everywhere else; no
            // working tree is read.
            FilesAnchor::Project(name) => self
                .bind_project(from, name)
                .map(|directory| forward_slashes(&directory)),
        }
    }
}

/// The project that owns a node walked for trigger paths.
enum WalkOwner<'owner> {
    /// The project being compiled.
    Compiled,
    /// Another project, reached through a dependency on one of its tasks.
    External(Producer<'owner>),
}

/// Another project whose tasks a pipeline reaches through a dependency.
#[derive(Clone, Copy)]
struct Producer<'producer> {
    /// Its name.
    name: &'producer str,
    /// Its directory relative to the module root.
    directory: &'producer Path,
    project: &'producer cuenv_core::manifest::Project,
}

impl WalkOwner<'_> {
    /// The project's directory relative to the module root; `None` for the
    /// project being compiled.
    fn directory(&self) -> Option<&Path> {
        match self {
            Self::Compiled => None,
            Self::External(producer) => Some(producer.directory),
        }
    }

    /// A problem of a node of this project, saying which project it is.
    fn worded(&self, problem: &str) -> String {
        match self {
            Self::Compiled => problem.to_string(),
            Self::External(producer) => format!("project '{}': {problem}", producer.name),
        }
    }
}

/// A node walked for trigger paths, and its project.
#[derive(Clone, Copy)]
struct WalkedNode<'walked> {
    owner: &'walked WalkOwner<'walked>,
    /// Its name within its project.
    name: &'walked str,
    node: &'walked TaskNode,
}

/// A task walked for trigger paths, and its project.
#[derive(Clone, Copy)]
struct WalkedTask<'walked> {
    owner: &'walked WalkOwner<'walked>,
    /// Its name within its project.
    name: &'walked str,
    task: &'walked cuenv_core::tasks::Task,
}

fn forward_slashes(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Everything beneath the project's directory, cut where GitHub would read a
/// segment as a pattern.
fn add_project_fallback_path(project_path: Option<&str>, paths: &mut HashSet<String>) {
    paths.extend(
        trigger_paths_for_input(project_path, "").unwrap_or_else(|| vec![directory_filter(&[])]),
    );
}

/// The path filters under which one input, read from `directory` (relative
/// to the module root; `None` or empty for the root), can change.
///
/// `cuenv ci` selects a task with an absolute input or an invalid glob on
/// any change, whichever directory the input is read from, and no narrower
/// filter covers what such an input reads; nor does one cover an input that
/// leaves the repository.
pub fn input_filters(directory: Option<&str>, input: &str) -> Vec<String> {
    let matches_anything = matches!(
        cuenv_core::unmatchable_pattern(input),
        Some(
            cuenv_core::UnmatchablePattern::Absolute | cuenv_core::UnmatchablePattern::InvalidGlob
        )
    );
    match trigger_paths_for_input(directory, input) {
        Some(derived) if !matches_anything => derived,
        _ => vec![directory_filter(&[])],
    }
}

/// The path filters one input of a project contributes; `None` when the
/// input is absolute or leaves the repository.
///
/// Only two shapes are ever emitted:
///
/// - a path that is not a glob, as itself and as `<path>/**`, since at
///   runtime it stands for that file or for everything beneath that
///   directory;
/// - a glob as the directory it is rooted in, `<literal prefix>/**`.
///
/// A segment that holds a character GitHub's filter syntax gives a meaning
/// to cannot be emitted literally, so the path is cut at its parent, which
/// becomes a `/**` filter. The same goes for the project's own directory.
fn trigger_paths_for_input(project_path: Option<&str>, input: &str) -> Option<Vec<String>> {
    let input = cuenv_vcs::pattern::normalize(input);
    let project = project_path.filter(|path| !path.is_empty() && *path != ".");

    // Module-relative segments of the input. `..` is resolved lexically
    // until such inputs are rejected.
    let mut joined = PathBuf::new();
    if let Some(project) = project
        && !push_relative_components(&mut joined, Path::new(project))
    {
        return None;
    }
    if !push_relative_components(&mut joined, Path::new(&input)) {
        return None;
    }
    let segments: Vec<String> = joined
        .components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();

    let literal: Vec<&str> = segments
        .iter()
        .map(String::as_str)
        .take_while(|segment| {
            !cuenv_vcs::pattern::is_glob(segment) && !is_special_in_github_filter(segment)
        })
        .collect();
    let is_plain_path = literal.len() == segments.len() && !input.is_empty();

    if is_plain_path {
        let path = literal.join("/");
        return Some(vec![format!("{path}/**"), path]);
    }
    Some(vec![directory_filter(&literal)])
}

fn push_relative_components(path: &mut PathBuf, input: &Path) -> bool {
    for component in input.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => path.push(part),
            Component::ParentDir => {
                if !path.pop() {
                    return false;
                }
            }
            Component::RootDir | Component::Prefix(_) => return false,
        }
    }

    true
}
