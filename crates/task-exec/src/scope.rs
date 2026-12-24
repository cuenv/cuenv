//! The tasks one run can reach.
//!
//! A run is asked for tasks of one project. A task there may depend on a task
//! of another project, reached through that project's import
//! (`dependsOn: [content.tasks.build]`, or reading
//! `content.tasks.build.outputFiles`), which loading names `#content:build`.
//! A [`TaskScope`] holds the project's own tasks, which a run is asked for by
//! name or by label, and loads the projects their dependencies lead to as it
//! follows them. The tasks of those projects are part of the graph only: they
//! run as dependencies, in their own project's directory, environment and
//! cache identity, and cannot be selected.
//!
//! `cuenv task`, `cuenv ci` and `cuenv up` all build their graphs here, so a
//! dependency on another project means the same thing to each of them. Where
//! the projects come from is a [`ProjectSource`]: a project name means the
//! directory that declares it among what the referring project imports.

use crate::workspace::find_workspace_root;
use crate::{
    FilesAnchor, FilesReference, Input, MappedInput, SourceLocation, Task, TaskGraph, TaskIndex,
    TaskNode, TaskOutput, Tasks,
};
use cuenv_core::contributors::CONTRIBUTOR_TASK_PREFIX;
use cuenv_core::manifest::Project;
use cuenv_core::tasks::file_references::{BoundPath, ReferenceChecks, anchored_pattern, for_task};
use cuenv_core::tasks::output_refs::{OutputRefDep, TaskOutputRef};
use cuenv_core::{Error, Result};
use cuenv_task_graph::{TaskResolution, TaskResolver};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

/// The name of a task of another project, as a graph spells it:
/// `#project:task`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExternalTaskName<'name> {
    /// What the project's tasks are qualified with.
    pub project: &'name str,
    /// The task's name within its project.
    pub task: &'name str,
}

impl<'name> ExternalTaskName<'name> {
    /// Read a task name; `None` for a task of the project a run was asked
    /// for, whose names are not qualified.
    #[must_use]
    pub fn parse(name: &'name str) -> Option<Self> {
        let (project, task) = name.strip_prefix('#')?.split_once(':')?;
        (!project.is_empty() && !task.is_empty()).then_some(Self { project, task })
    }

    /// The name as a graph spells it.
    #[must_use]
    pub fn qualified(self) -> String {
        format!("#{}:{}", self.project, self.task)
    }
}

/// A project whose tasks are part of a [`TaskScope`]: what each of its tasks
/// runs with.
#[derive(Debug, Clone)]
pub struct ScopeProject {
    /// The project's directory.
    pub root: PathBuf,
    /// Root of the CUE module the project was evaluated in.
    pub module_root: PathBuf,
    /// The evaluated project: its `env`, `contexts`, `runtime` and hooks.
    pub manifest: Arc<Project>,
}

/// The project a run was asked for.
#[derive(Debug, Clone)]
pub struct RootProject {
    /// The project itself.
    pub project: ScopeProject,
    /// Its tasks by canonical name: what the run can select.
    pub tasks: Tasks,
    /// Dependencies inferred from its tasks' output references.
    pub output_ref_deps: Vec<OutputRefDep>,
}

/// A project as a [`ProjectSource`] evaluated it.
#[derive(Debug, Clone)]
pub struct SourcedProject {
    /// The project's directory.
    pub root: PathBuf,
    /// Root of the CUE module the project was evaluated in.
    pub module_root: PathBuf,
    /// The evaluated project, with whatever contributors the command applies.
    pub manifest: Project,
    /// Dependencies inferred from its tasks' output references.
    pub output_ref_deps: Vec<OutputRefDep>,
}

/// Where the projects that tasks refer to come from.
///
/// A task of another project is reached through an import: its value
/// carries that project's name (`#content:build` once loaded), and so does a
/// file reference (`content.#Files`). A source answers which directory such
/// a name means to the project that wrote it, and what the project in a
/// directory is.
pub trait ProjectSource {
    /// The directory of the project called `name`, as the project in
    /// `origin` means it: the directory that declares that name among the
    /// packages the project in `origin` imports. Only an import can stamp a
    /// value with a project's name, so the module's other projects are
    /// never looked at, and no project is evaluated to answer.
    ///
    /// # Errors
    ///
    /// Returns what to do when the name binds to no directory: the project
    /// is not imported, is imported from a directory that only inherits its
    /// name, lies in another package or module, or the imports cannot be
    /// listed.
    fn imported_project(&self, origin: &Path, name: &str) -> std::result::Result<PathBuf, String>;

    /// The directory the files of a reference made in `origin` are checked
    /// against: the VCS workspace, or the CUE module where there is none.
    fn workspace_root(&self, origin: &Path) -> PathBuf;

    /// The project in the directory `root`.
    ///
    /// # Errors
    ///
    /// Returns an error when the directory holds no project or it does not
    /// evaluate.
    fn project_at(&self, root: &Path) -> Result<SourcedProject>;
}

/// The project that owns a task of a [`TaskScope`].
#[derive(Debug, Clone, Copy)]
pub struct TaskOwner<'scope> {
    /// What the project's tasks are qualified with; `None` for the project
    /// the run was asked for.
    pub key: Option<&'scope str>,
    /// The project.
    pub project: &'scope ScopeProject,
    /// The task's name within its project, which is what the project's
    /// contexts and policies match.
    pub task: &'scope str,
}

/// A loaded project other than the one the run was asked for.
#[derive(Debug, Clone)]
struct ExternalProject {
    project: ScopeProject,
    /// Its tasks by their name within the project. The output references
    /// and producers inside them are qualified when the project is loaded,
    /// and the dependencies of each task when the walk reaches it.
    tasks: Tasks,
    /// Contributor steps another loaded project already runs: the name of
    /// each within this project, and the task that runs it.
    shared: BTreeMap<String, String>,
}

/// What a reference to a project resolved to.
#[derive(Debug, Clone)]
struct ResolvedProject {
    /// What its tasks are qualified with; `None` for the run's own project.
    key: Option<String>,
    /// Its directory.
    root: PathBuf,
}

impl ResolvedProject {
    fn task(&self, task: &str) -> String {
        match &self.key {
            Some(project) => ExternalTaskName { project, task }.qualified(),
            None => task.to_string(),
        }
    }
}

/// The tasks a run can reach: see the module documentation.
#[derive(Debug, Clone)]
pub struct TaskScope {
    root: ScopeProject,
    local: Tasks,
    external: BTreeMap<String, ExternalProject>,
    /// What the tasks of the project in a directory are qualified with.
    keys: BTreeMap<PathBuf, String>,
    /// What a reference means as written in a project's directory. A path
    /// means a different project in each directory it is written in.
    declared: BTreeMap<(PathBuf, String), ResolvedProject>,
    output_ref_deps: Vec<OutputRefDep>,
    /// References that could not be followed, as written (`content`), and
    /// why. The tasks that make them fail when a graph reaches them.
    unresolved: BTreeMap<String, String>,
    /// The task that runs a workspace contributor's step, by the workspace
    /// it runs in and the step's name.
    contributors: BTreeMap<(PathBuf, String), String>,
    /// Task names whose dependencies have been followed.
    walked: BTreeSet<String>,
    /// Task names whose node has had its references resolved: on its own,
    /// or with the group or sequence that holds it. A node is resolved
    /// once, while every reference in it is still as its project wrote it.
    resolved: BTreeSet<String>,
    /// Why references of a task could not be followed (a file reference
    /// that does not bind, a dependency on a project that does not bind
    /// where the task's project writes it), by the task's name in the
    /// graph. A graph that reaches the task fails with them.
    reference_problems: BTreeMap<String, Vec<String>>,
    /// Checks of file reference paths against the repository each lies in,
    /// by its root, remembered for the run.
    reference_checks: BTreeMap<PathBuf, ReferenceChecks>,
    /// The result cache's store, which no file reference matches into (see
    /// [`Self::excluding_cache_store`]).
    cache_store: Option<PathBuf>,
}

impl TaskScope {
    /// The scope of a run in `root`, before any dependency is followed.
    #[must_use]
    pub fn new(root: RootProject) -> Self {
        let RootProject {
            project,
            tasks,
            output_ref_deps,
        } = root;
        let mut scope = Self {
            // Directories are compared, and expressed relative to one
            // another, in their canonical spelling.
            root: ScopeProject {
                root: canonical(project.root),
                module_root: canonical(project.module_root),
                manifest: project.manifest,
            },
            local: tasks,
            external: BTreeMap::new(),
            keys: BTreeMap::new(),
            declared: BTreeMap::new(),
            output_ref_deps,
            unresolved: BTreeMap::new(),
            contributors: BTreeMap::new(),
            walked: BTreeSet::new(),
            resolved: BTreeSet::new(),
            reference_problems: BTreeMap::new(),
            reference_checks: BTreeMap::new(),
            cache_store: None,
        };
        if let Some(workspace) = contributor_workspace(&scope.root.root) {
            for name in scope.local.tasks.keys().filter(|name| is_contributor(name)) {
                scope
                    .contributors
                    .insert((workspace.clone(), name.clone()), name.clone());
            }
        }
        scope
    }

    /// Leave the result cache's store at `store` out of what the file
    /// references of this run match, as hashing leaves it out of their
    /// inputs: a glob that would select only the store's own files is a
    /// reference that matches nothing.
    #[must_use]
    pub fn excluding_cache_store(mut self, store: PathBuf) -> Self {
        self.cache_store = Some(store);
        self
    }

    /// Follow the dependencies of the tasks named `names`, loading every
    /// project they lead to.
    ///
    /// A project that cannot be loaded does not fail here: it would stop
    /// tasks that never touch it. The task that refers to it fails when a
    /// graph is built for it (see [`Self::graph`]), with the reason.
    pub fn reach<'name>(
        &mut self,
        names: impl IntoIterator<Item = &'name str>,
        source: &dyn ProjectSource,
    ) {
        let mut pending: Vec<String> = names.into_iter().map(str::to_string).collect();
        while let Some(name) = pending.pop() {
            if !self.walked.insert(name.clone()) {
                continue;
            }
            self.resolve_references(&name, source);
            let Some(node) = self.node(&name) else {
                continue;
            };
            pending.extend(next_names(node, &name));
            pending.extend(
                self.output_ref_deps
                    .iter()
                    .filter(|dependency| dependency.task == name)
                    .map(|dependency| dependency.depends_on.clone()),
            );
        }
    }

    /// Resolve every reference to a project in the node called `name` and
    /// below it, and spell each dependency the one way the graph knows it.
    ///
    /// A node is resolved once, the first time the walk reaches it, on its
    /// own or as part of a group or sequence: every reference in it is then
    /// exactly what its project wrote.
    fn resolve_references(&mut self, name: &str, source: &dyn ProjectSource) {
        let Some(owner) = self.owner_frame(name) else {
            return;
        };
        let Some(survey) = self.survey(name) else {
            return;
        };
        // Each name is bound where the owner writes it. One that does not
        // bind there fails the tasks that use it, whatever another project
        // of the run bound under the same name.
        let mut projects: BTreeMap<String, ResolvedProject> = BTreeMap::new();
        let mut unbound: BTreeMap<String, String> = BTreeMap::new();
        for project in &survey.declared {
            match self.resolve_project(&owner, project, source) {
                Ok(target) => {
                    projects.insert(project.clone(), target);
                }
                Err(reason) => {
                    unbound.insert(project.clone(), reason);
                }
            }
        }
        // A task of another project read through its `outputFiles` stands
        // for the files it declares, where it writes them.
        let outputs: BTreeMap<String, OutputFiles> = survey
            .outputs
            .iter()
            .filter_map(|written| {
                let external = ExternalTaskName::parse(written)?;
                let target = projects.get(external.project)?;
                let files = self.output_files(&owner, target, external.task)?;
                Some((written.clone(), files))
            })
            .collect();
        // A file reference needs only the directory its anchor means: the
        // project it names is not loaded, and no task of it runs.
        let anchors: BTreeMap<FilesAnchor, std::result::Result<PathBuf, String>> = survey
            .anchors
            .iter()
            .map(|anchor| (anchor.clone(), bind_anchor(&owner, anchor, source)))
            .collect();
        // Paths are checked against the repository they lie in, which is
        // only looked up for a node that reads files through a reference.
        let workspace =
            (!anchors.is_empty()).then(|| canonical(source.workspace_root(&owner.root)));
        let mut checks = workspace.as_ref().map(|workspace| {
            self.reference_checks.remove(workspace).unwrap_or_else(|| {
                let checks = ReferenceChecks::new(workspace);
                match &self.cache_store {
                    Some(store) => checks.excluding(store),
                    None => checks,
                }
            })
        });
        let mut reference_problems = BTreeMap::new();
        if let Some(node) = self.node_mut(name) {
            Rewrite {
                owner: &owner,
                projects: &projects,
                unbound: &unbound,
                outputs: &outputs,
                resolved: &survey.resolved,
                files: FileBinding {
                    anchors: &anchors,
                    checks: checks.as_mut(),
                    problems: &mut reference_problems,
                },
            }
            .node(name, node);
            self.resolved.extend(survey.resolving);
        }
        if let (Some(workspace), Some(checks)) = (workspace, checks) {
            self.reference_checks.insert(workspace, checks);
        }
        for (task, problems) in reference_problems {
            self.reference_problems
                .entry(task)
                .or_default()
                .extend(problems);
        }
    }

    /// What resolving the node called `name` has to do: which nodes below
    /// it are still as written, and which projects those refer to.
    fn survey(&self, name: &str) -> Option<Survey> {
        let (tasks, local) = match ExternalTaskName::parse(name) {
            Some(external) => (&self.external.get(external.project)?.tasks, external.task),
            None => (&self.local, name),
        };
        let mut survey = Survey::default();
        self.survey_node(
            SurveyedNode {
                tasks,
                local: local.to_string(),
                name: name.to_string(),
                node: tasks.node(local)?,
            },
            &mut survey,
        );
        Some(survey)
    }

    fn survey_node(&self, surveyed: SurveyedNode<'_>, survey: &mut Survey) {
        let SurveyedNode {
            tasks,
            local,
            name,
            node,
        } = surveyed;
        // A group's children are also indexed under their own names, as
        // copies. The name means the copy; the child inside the group is
        // reached only through the group, and resolved with it.
        let named = tasks
            .node(&local)
            .is_some_and(|by_name| std::ptr::eq(by_name, node));
        if named && self.resolved.contains(&name) {
            survey.resolved.insert(name);
            return;
        }
        if named {
            survey.resolving.push(name.clone());
        }
        let child = |suffix: String, node| SurveyedNode {
            tasks,
            local: format!("{local}{suffix}"),
            name: format!("{name}{suffix}"),
            node,
        };
        match node {
            TaskNode::Task(task) => {
                survey
                    .declared
                    .extend(projects_in_dependencies(&task.depends_on));
                survey
                    .declared
                    .extend(projects_in_dependencies(&task.cleanup));
                // A task output of another project is also a dependency, so
                // its project is among those above.
                survey.outputs.extend(
                    task.iter_task_outputs()
                        .filter(|output| ExternalTaskName::parse(&output.task).is_some())
                        .map(|output| output.task.clone()),
                );
                survey.anchors.extend(
                    task.inputs
                        .iter()
                        .filter_map(Input::as_files)
                        .map(|reference| reference.anchor.clone()),
                );
            }
            TaskNode::Group(group) => {
                survey
                    .declared
                    .extend(projects_in_dependencies(&group.depends_on));
                for (child_name, child_node) in &group.children {
                    self.survey_node(child(format!(".{child_name}"), child_node), survey);
                }
            }
            TaskNode::Sequence(steps) => {
                for (index, step) in steps.iter().enumerate() {
                    self.survey_node(child(format!("[{index}]"), step), survey);
                }
            }
        }
    }

    /// The graph that runs the tasks named `names` after everything they
    /// depend on, in this project or another.
    ///
    /// # Errors
    ///
    /// Returns an error when a dependency is missing or cyclic, or when a
    /// name was never passed to [`Self::reach`]. A dependency on a project
    /// that could not be loaded is reported with the reason.
    pub fn graph<'name>(&self, names: impl IntoIterator<Item = &'name str>) -> Result<TaskGraph> {
        let names: Vec<&str> = names.into_iter().collect();
        let problems = self.reached_problems(&names);
        if !problems.is_empty() {
            return Err(Error::configuration(problems.join("\n")));
        }
        let mut graph = TaskGraph::new();
        for name in names {
            // Only a task the walk reached has its dependencies spelled the
            // way the graph knows them.
            if !self.walked.contains(name) {
                return Err(Error::configuration(format!(
                    "Task '{name}' is outside the scope of this run"
                )));
            }
            graph
                .build_for_task(name, self)
                .map_err(|error| self.explain(error))?;
        }
        graph
            .add_output_ref_deps(&self.output_ref_deps, self)
            .map_err(|error| self.explain(error))?;
        Ok(graph)
    }

    /// Why the nodes a graph of `names` reaches cannot run: the problems
    /// found in them when their project's value was read, and the file
    /// references of theirs that could not be bound. Nodes no graph of
    /// `names` reaches never fail it.
    fn reached_problems(&self, names: &[&str]) -> Vec<String> {
        let mut pending: Vec<String> = names.iter().map(ToString::to_string).collect();
        let mut seen = BTreeSet::new();
        let mut problems = Vec::new();
        while let Some(name) = pending.pop() {
            if !seen.insert(name.clone()) {
                continue;
            }
            if let Some(owner) = self.owner(&name) {
                problems.extend_from_slice(owner.project.manifest.diagnostics.task(owner.task));
            }
            if let Some(found) = self.reference_problems.get(&name) {
                problems.extend_from_slice(found);
            }
            if let Some(node) = self.node(&name) {
                pending.extend(next_names(node, &name));
            }
            pending.extend(
                self.output_ref_deps
                    .iter()
                    .filter(|dependency| dependency.task == name)
                    .map(|dependency| dependency.depends_on.clone()),
            );
        }
        problems
    }

    /// The tasks of the project the run was asked for: the only ones a run
    /// can select, by name or by label.
    #[must_use]
    pub const fn local(&self) -> &Tasks {
        &self.local
    }

    /// The project the run was asked for.
    #[must_use]
    pub const fn root(&self) -> &ScopeProject {
        &self.root
    }

    /// The other projects loaded so far, by what their tasks are qualified
    /// with.
    pub fn external_projects(&self) -> impl Iterator<Item = (&str, &ScopeProject)> {
        self.external
            .iter()
            .map(|(key, external)| (key.as_str(), &external.project))
    }

    /// The project that owns the task a graph calls `name`; `None` for a
    /// task of a project this scope never loaded.
    #[must_use]
    pub fn owner<'scope>(&'scope self, name: &'scope str) -> Option<TaskOwner<'scope>> {
        match ExternalTaskName::parse(name) {
            Some(external) => {
                let (key, loaded) = self.external.get_key_value(external.project)?;
                Some(TaskOwner {
                    key: Some(key.as_str()),
                    project: &loaded.project,
                    task: external.task,
                })
            }
            None => Some(TaskOwner {
                key: None,
                project: &self.root,
                task: name,
            }),
        }
    }

    /// The node a graph calls `name`, in this project or another.
    #[must_use]
    pub fn node(&self, name: &str) -> Option<&TaskNode> {
        match ExternalTaskName::parse(name) {
            Some(external) => self
                .external
                .get(external.project)?
                .tasks
                .node(external.task),
            None => self.local.node(name),
        }
    }

    /// Dependencies inferred from output references, in every loaded
    /// project.
    #[must_use]
    pub fn output_ref_deps(&self) -> &[OutputRefDep] {
        &self.output_ref_deps
    }

    fn node_mut(&mut self, name: &str) -> Option<&mut TaskNode> {
        match ExternalTaskName::parse(name) {
            Some(external) => self
                .external
                .get_mut(external.project)?
                .tasks
                .node_mut(external.task),
            None => self.local.node_mut(name),
        }
    }

    fn owner_frame(&self, name: &str) -> Option<OwnerFrame> {
        let owner = self.owner(name)?;
        Some(OwnerFrame {
            key: owner.key.map(str::to_string),
            root: owner.project.root.clone(),
            module_root: owner.project.module_root.clone(),
            shared: owner
                .key
                .and_then(|key| self.external.get(key))
                .map_or_default(|external| external.shared.clone()),
        })
    }

    /// The project a task of `owner` means by `declared`, loading it when it
    /// is new, or why it means none.
    fn resolve_project(
        &mut self,
        owner: &OwnerFrame,
        declared: &str,
        source: &dyn ProjectSource,
    ) -> std::result::Result<ResolvedProject, String> {
        let written = (owner.root.clone(), declared.to_string());
        if let Some(known) = self.declared.get(&written) {
            return Ok(known.clone());
        }
        match self.locate_and_load(owner, declared, source) {
            Ok(target) => {
                self.declared.insert(written, target.clone());
                Ok(target)
            }
            Err(error) => {
                tracing::debug!(project = declared, %error, "cross-project reference not followed");
                // The reason, without the kind of error a run reports it as.
                let reason = match &error {
                    Error::Configuration(configuration) => configuration.message.clone(),
                    other => other.to_string(),
                };
                self.unresolved.insert(declared.to_string(), reason.clone());
                Err(reason)
            }
        }
    }

    fn locate_and_load(
        &mut self,
        owner: &OwnerFrame,
        declared: &str,
        source: &dyn ProjectSource,
    ) -> Result<ResolvedProject> {
        let root = locate_project(owner, declared, source)?;
        if root == self.root.root {
            return Ok(ResolvedProject { key: None, root });
        }
        let key = if let Some(key) = self.keys.get(&root) {
            key.clone()
        } else {
            let key = self.key_for(declared);
            self.merge(source.project_at(&root)?, &key)?;
            key
        };
        Ok(ResolvedProject {
            key: Some(key),
            root,
        })
    }

    /// Add a project's tasks to the graph-only part of the scope, qualified
    /// with `key`.
    fn merge(&mut self, sourced: SourcedProject, key: &str) -> Result<()> {
        let SourcedProject {
            root,
            module_root,
            manifest,
            output_ref_deps,
        } = sourced;
        let root = canonical(root);
        let module_root = canonical(module_root);
        let mut tasks = TaskIndex::build(&manifest.tasks)?.to_tasks();

        // A workspace's install step belongs to the workspace, not to each
        // member: two members of one workspace share the task that runs it.
        let mut shared = BTreeMap::new();
        if let Some(workspace) = contributor_workspace(&root) {
            for name in tasks.tasks.keys().filter(|name| is_contributor(name)) {
                let step = (workspace.clone(), name.clone());
                if let Some(owner) = self.contributors.get(&step) {
                    shared.insert(name.clone(), owner.clone());
                } else {
                    let task = ExternalTaskName {
                        project: key,
                        task: name,
                    };
                    self.contributors.insert(step, task.qualified());
                }
            }
        }
        tasks.tasks.retain(|name, _| !shared.contains_key(name));

        let qualifier = Qualifier {
            key,
            root: &root,
            shared: &shared,
        };
        for node in tasks.tasks.values_mut() {
            qualifier.node(node);
        }
        self.output_ref_deps
            .extend(output_ref_deps.iter().map(|dependency| {
                OutputRefDep::new(
                    qualifier.name(&dependency.task),
                    qualifier.name(&dependency.depends_on),
                )
            }));
        self.keys.insert(root.clone(), key.to_string());
        self.external.insert(
            key.to_string(),
            ExternalProject {
                project: ScopeProject {
                    root,
                    module_root,
                    manifest: Arc::new(manifest),
                },
                tasks,
                shared,
            },
        );
        Ok(())
    }

    /// What to qualify a newly located project's tasks with: the name that
    /// means it. Project names are unique in a module, so a second project
    /// under one name can only come from another module.
    fn key_for(&self, declared: &str) -> String {
        if !self.external.contains_key(declared) {
            return declared.to_string();
        }
        // `declared` is taken, so at most `len - 1` suffixed names are: one
        // of these `len` candidates is always free.
        (2..=self.external.len() + 1)
            .map(|attempt| format!("{declared}~{attempt}"))
            .find(|candidate| !self.external.contains_key(candidate))
            .unwrap_or_else(|| declared.to_string())
    }

    /// The files a task of another project declares, as the input of a task
    /// of `owner` that reads its `outputFiles`; `None` while the project
    /// has no such task, which the dependency on it reports.
    fn output_files(
        &self,
        owner: &OwnerFrame,
        target: &ResolvedProject,
        task: &str,
    ) -> Option<OutputFiles> {
        let producer = target.task(task);
        let node = self.node(&producer)?;
        let TaskNode::Task(declared) = node else {
            return Some(OutputFiles::Problem(format!(
                "reads the `outputFiles` of '{producer}', which is not a single task: a group or \
                 a sequence declares no outputs of its own; read its tasks' `outputFiles`"
            )));
        };
        if declared.outputs.is_empty() {
            return Some(OutputFiles::Problem(format!(
                "reads the `outputFiles` of '{producer}', which declares no `outputs`: a task \
                 read through `outputFiles` lists the files it builds in `outputs`"
            )));
        }
        let project_path = relative_from(&owner.module_root, &target.root);
        let files = declared
            .output_file_inputs(&project_path, &producer)
            .filter(|_| {
                project_path
                    .components()
                    .all(|component| matches!(component, Component::Normal(_)))
            });
        Some(match files {
            Some(files) => OutputFiles::Files(files.into_iter().map(Input::Mapped).collect()),
            None => OutputFiles::Problem(format!(
                "reads the `outputFiles` of '{producer}', which writes them outside this CUE \
                 module: tasks of the same module only can be read this way"
            )),
        })
    }

    /// Add to a graph error why the project a missing dependency names
    /// could not be loaded.
    fn explain(&self, error: Error) -> Error {
        let message = error.to_string();
        let reasons: Vec<String> = self
            .unresolved
            .iter()
            .filter(|(project, _)| message.contains(&format!("#{project}:")))
            .map(|(project, reason)| format!("Project '{project}' could not be loaded: {reason}"))
            .collect();
        if reasons.is_empty() {
            return error;
        }
        Error::configuration(format!("{message}\n\n{}", reasons.join("\n")))
    }
}

impl TaskResolver<Task> for TaskScope {
    fn resolve(&self, name: &str) -> Option<TaskResolution<Task>> {
        self.node(name).map(|node| node.resolution(name))
    }
}

/// The project that owns a task being resolved: what its references are
/// relative to, what its mapped inputs are relative to, and what the names
/// of its own tasks are qualified with.
#[derive(Debug, Clone)]
struct OwnerFrame {
    /// What the project's tasks are qualified with; `None` for the run's own
    /// project, whose names are not qualified.
    key: Option<String>,
    root: PathBuf,
    module_root: PathBuf,
    /// Contributor steps another loaded project already runs, by name.
    shared: BTreeMap<String, String>,
}

impl OwnerFrame {
    /// The name the graph knows a task of this project by.
    fn task(&self, local: &str) -> String {
        let Some(key) = &self.key else {
            return local.to_string();
        };
        self.shared.get(local).cloned().unwrap_or_else(|| {
            ExternalTaskName {
                project: key,
                task: local,
            }
            .qualified()
        })
    }
}

/// What resolving one node has to do.
#[derive(Debug, Default)]
struct Survey {
    /// The projects the nodes still as written refer to.
    declared: BTreeSet<String>,
    /// Where the file references of those nodes start from.
    anchors: BTreeSet<FilesAnchor>,
    /// The tasks of other projects whose `outputFiles` those nodes read, as
    /// written (`#content:build`).
    outputs: BTreeSet<String>,
    /// Nodes below the surveyed one that are already resolved.
    resolved: BTreeSet<String>,
    /// Names that mean a node this resolves.
    resolving: Vec<String>,
}

/// What reading the `outputFiles` of a task of another project stands for.
#[derive(Debug, Clone)]
enum OutputFiles {
    /// The files the task declares, staged where it writes them.
    Files(Vec<Input>),
    /// Why they cannot be read.
    Problem(String),
}

/// A node of the tree being surveyed.
struct SurveyedNode<'node> {
    /// The tasks of the project that owns the node.
    tasks: &'node Tasks,
    /// The node's name within its project.
    local: String,
    /// The node's name in the graph.
    name: String,
    node: &'node TaskNode,
}

/// The directory of the project a task of `owner` calls `declared`: the
/// directory that declares that name among what the owner imports. A name
/// that is not imported binds nothing, even when another project of the
/// module carries it.
fn locate_project(
    owner: &OwnerFrame,
    declared: &str,
    source: &dyn ProjectSource,
) -> Result<PathBuf> {
    let directory = source
        .imported_project(&owner.root, declared)
        .map_err(Error::configuration)?;
    std::fs::canonicalize(&directory)
        .map_err(|error| Error::io_with_path("canonicalize referenced project", directory, error))
}

/// The directory a file reference's anchor means for a task of `owner`:
/// the directory that declares the named project among what the owner
/// imports, or the root of the owner's CUE module.
fn bind_anchor(
    owner: &OwnerFrame,
    anchor: &FilesAnchor,
    source: &dyn ProjectSource,
) -> std::result::Result<PathBuf, String> {
    match anchor {
        FilesAnchor::Module => Ok(owner.module_root.clone()),
        FilesAnchor::Project(name) => source.imported_project(&owner.root, name).map(canonical),
    }
}

/// The projects a list of dependencies names (`#project:task`).
fn projects_in_dependencies(dependencies: &[crate::TaskDependency]) -> Vec<String> {
    dependencies
        .iter()
        .filter_map(|dependency| ExternalTaskName::parse(dependency.task_name()))
        .map(|external| external.project.to_string())
        .collect()
}

/// The names a graph follows from the node called `name`: its dependencies
/// and the tasks that clean up after it, or the children of a group or
/// sequence.
fn next_names(node: &TaskNode, name: &str) -> Vec<String> {
    match node.resolution(name) {
        TaskResolution::Single(task) => task
            .dependency_names()
            .chain(task.cleanup_names())
            .map(str::to_string)
            .collect(),
        TaskResolution::Sequential { children } => children,
        TaskResolution::Parallel {
            mut children,
            depends_on,
            ..
        } => {
            children.extend(depends_on);
            children
        }
    }
}

/// Resolves the references of one node, and of everything below it that is
/// still as its project wrote it.
struct Rewrite<'rewrite> {
    owner: &'rewrite OwnerFrame,
    /// What each project the nodes refer to resolved to.
    projects: &'rewrite BTreeMap<String, ResolvedProject>,
    /// Why each project the nodes refer to that resolved to nothing does
    /// not bind where the owner writes it.
    unbound: &'rewrite BTreeMap<String, String>,
    /// What reading each task output of another project stands for, by the
    /// task as written (`#content:build`).
    outputs: &'rewrite BTreeMap<String, OutputFiles>,
    /// Nodes that are already resolved, by their name in the graph.
    resolved: &'rewrite BTreeSet<String>,
    /// How the nodes' file references are bound.
    files: FileBinding<'rewrite>,
}

/// What binding the file references of the nodes being resolved needs.
struct FileBinding<'binding> {
    /// The directory each anchor the nodes use means, or why it means none.
    anchors: &'binding BTreeMap<FilesAnchor, std::result::Result<PathBuf, String>>,
    /// Checks every bound path against the files of its repository; `None`
    /// when the nodes read no file reference.
    checks: Option<&'binding mut ReferenceChecks>,
    /// Why a reference of a node could not be followed, by the node's name
    /// in the graph.
    problems: &'binding mut BTreeMap<String, Vec<String>>,
}

/// A task whose file references are being bound.
#[derive(Clone, Copy)]
struct BindingTask<'task> {
    /// Its name in the graph.
    name: &'task str,
    /// Where it is declared.
    source: Option<&'task SourceLocation>,
}

impl Rewrite<'_> {
    fn node(&mut self, name: &str, node: &mut TaskNode) {
        if self.resolved.contains(name) {
            return;
        }
        match node {
            TaskNode::Task(task) => self.task(name, task),
            TaskNode::Group(group) => {
                let group_node = BindingTask { name, source: None };
                self.dependencies(group_node, &mut group.depends_on);
                for (child_name, child) in &mut group.children {
                    self.node(&format!("{name}.{child_name}"), child);
                }
            }
            TaskNode::Sequence(steps) => {
                for (index, step) in steps.iter_mut().enumerate() {
                    self.node(&format!("{name}[{index}]"), step);
                }
            }
        }
    }

    fn task(&mut self, name: &str, task: &mut Task) {
        let source = task.source.clone();
        let binding = BindingTask {
            name,
            source: source.as_ref(),
        };
        self.dependencies(binding, &mut task.depends_on);
        self.dependencies(binding, &mut task.cleanup);
        let mut inputs = Vec::with_capacity(task.inputs.len());
        for input in std::mem::take(&mut task.inputs) {
            match input {
                Input::Files(reference) => inputs.extend(self.files(binding, reference)),
                Input::Task(output) => inputs.extend(self.task_output(binding, output)),
                other @ (Input::Path(_) | Input::Mapped(_)) => inputs.push(other),
            }
        }
        task.inputs = inputs;
    }

    /// The files a task output of another project stands for (a task's
    /// `outputFiles` read through an import), staged where that task writes
    /// them. Any other task output was expanded when its project loaded. A
    /// task output that cannot be read is left as written, and the task
    /// fails when a graph reaches it.
    fn task_output(&mut self, task: BindingTask<'_>, output: TaskOutput) -> Vec<Input> {
        if output.map.is_some() && ExternalTaskName::parse(&output.task).is_some() {
            // Nothing relocates another project's outputs: a `map` on one
            // would be silently ignored.
            let problem = format!(
                "maps the outputs of '{}', a task of another project: they are read where that \
                 task builds them; `map` applies to tasks of this project only",
                output.task
            );
            self.files
                .problems
                .entry(task.name.to_string())
                .or_default()
                .push(for_task(task.name, task.source, &problem));
            return vec![Input::Task(output)];
        }
        match self.outputs.get(&output.task) {
            Some(OutputFiles::Files(files)) => files.clone(),
            Some(OutputFiles::Problem(problem)) => {
                self.files
                    .problems
                    .entry(task.name.to_string())
                    .or_default()
                    .push(for_task(task.name, task.source, problem));
                vec![Input::Task(output)]
            }
            None => vec![Input::Task(output)],
        }
    }

    /// The files a file reference names, each path bound to its anchor's
    /// directory and staged where it lies. A reference that cannot be bound
    /// is left as written, and the task fails when a graph reaches it.
    fn files(&mut self, task: BindingTask<'_>, reference: FilesReference) -> Vec<Input> {
        match self.bind_files(task, &reference) {
            Ok(bound) => bound,
            Err(problems) => {
                let worded = problems
                    .iter()
                    .map(|problem| for_task(task.name, task.source, problem));
                self.files
                    .problems
                    .entry(task.name.to_string())
                    .or_default()
                    .extend(worded);
                vec![Input::Files(reference)]
            }
        }
    }

    fn bind_files(
        &mut self,
        task: BindingTask<'_>,
        reference: &FilesReference,
    ) -> std::result::Result<Vec<Input>, Vec<String>> {
        let anchor = &reference.anchor;
        let anchors = self.files.anchors;
        let directory = match anchors.get(anchor) {
            Some(Ok(directory)) => directory,
            Some(Err(problem)) => return Err(vec![problem.clone()]),
            None => {
                return Err(vec![format!(
                    "{anchor} was not looked up for task '{}'",
                    task.name
                )]);
            }
        };
        // Mapped inputs are relative to the root of the owner's module, and
        // a file reference names files of that module only.
        let relative = relative_from(&self.owner.module_root, directory);
        if relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
        {
            return Err(vec![format!(
                "{anchor} lies at {}, outside the CUE module at {}: file references name files \
                 of the same module only",
                directory.display(),
                self.owner.module_root.display()
            )]);
        }
        let relative = forward_slashes(&relative);
        let Some(checks) = self.files.checks.as_deref_mut() else {
            return Err(vec![format!(
                "{anchor} was not looked up for task '{}'",
                task.name
            )]);
        };
        let mut bound = Vec::with_capacity(reference.paths.len());
        let mut problems = Vec::new();
        for path in &reference.paths {
            let checked = checks.check(BoundPath {
                anchor,
                directory,
                path,
            });
            if let Err(problem) = checked {
                problems.push(problem);
                continue;
            }
            let normal = cuenv_vcs::pattern::normalize(path);
            bound.push(Input::Mapped(MappedInput {
                source: anchored_pattern(Path::new(&relative), &normal),
                destination: anchored_pattern(
                    Path::new(&relative),
                    &cuenv_vcs::pattern::literal_prefix(&normal),
                ),
                producer_task: None,
                anchor: Some(relative.clone()),
            }));
        }
        if problems.is_empty() {
            Ok(bound)
        } else {
            Err(problems)
        }
    }

    /// Spell every dependency of `node` the one way the graph knows it: a
    /// task of another project by what that project is qualified with,
    /// however the reference was written, and a task of the owner's project
    /// by what the owner is qualified with. A dependency on a project that
    /// does not bind where the owner writes it is a problem of `node`, even
    /// when another project of the run bound that name: it is left as
    /// written, and a graph that reaches `node` fails.
    fn dependencies(&mut self, node: BindingTask<'_>, dependencies: &mut [crate::TaskDependency]) {
        for dependency in dependencies {
            let spelled = match ExternalTaskName::parse(&dependency.name) {
                Some(external) => {
                    if let Some(target) = self.projects.get(external.project) {
                        Some(target.task(external.task))
                    } else {
                        let reason = self
                            .unbound
                            .get(external.project)
                            .map_or("it was not looked up for this task", String::as_str);
                        let problem = format!(
                            "depends on '{}', but project '{}' does not bind here: {reason}",
                            dependency.name, external.project
                        );
                        self.files
                            .problems
                            .entry(node.name.to_string())
                            .or_default()
                            .push(for_task(node.name, node.source, &problem));
                        None
                    }
                }
                None => Some(self.owner.task(&dependency.name)),
            };
            if let Some(spelled) = spelled {
                dependency.name = spelled;
            }
        }
    }
}

/// Marks the tasks of a project other than the run's own as that project's,
/// and qualifies the task names inside them that are not dependencies, so
/// that none can be read as a task of the run's project. Dependencies are
/// spelled when the walk reaches the task that declares them.
struct Qualifier<'qualifier> {
    key: &'qualifier str,
    root: &'qualifier Path,
    /// Contributor steps another loaded project already runs, by name.
    shared: &'qualifier BTreeMap<String, String>,
}

impl Qualifier<'_> {
    fn name(&self, local: &str) -> String {
        if local.starts_with('#') {
            return local.to_string();
        }
        self.shared.get(local).cloned().unwrap_or_else(|| {
            ExternalTaskName {
                project: self.key,
                task: local,
            }
            .qualified()
        })
    }

    fn node(&self, node: &mut TaskNode) {
        match node {
            TaskNode::Task(task) => self.task(task),
            TaskNode::Group(group) => {
                for child in group.children.values_mut() {
                    self.node(child);
                }
            }
            TaskNode::Sequence(steps) => {
                for step in steps {
                    self.node(step);
                }
            }
        }
    }

    fn task(&self, task: &mut Task) {
        for argument in &mut task.args {
            if let Some(qualified) = self.output_reference(argument) {
                *argument = qualified;
            }
        }
        for value in task.env.values_mut() {
            if let Some(qualified) = value.as_str().and_then(|text| self.output_reference(text)) {
                *value = serde_json::Value::String(qualified);
            }
        }
        for input in &mut task.inputs {
            if let Input::Mapped(mapping) = input
                && let Some(producer) = &mapping.producer_task
            {
                mapping.producer_task = Some(self.name(producer));
            }
        }
        task.project_root = Some(self.root.to_path_buf());
    }

    /// An output-reference placeholder with its task qualified; `None` for
    /// any other string.
    fn output_reference(&self, value: &str) -> Option<String> {
        let mut reference = TaskOutputRef::parse(value)?;
        reference.task = self.name(&reference.task);
        Some(reference.to_placeholder())
    }
}

/// Whether a task, by its canonical name, is a workspace contributor's.
fn is_contributor(name: &str) -> bool {
    name.starts_with(&CONTRIBUTOR_TASK_PREFIX.replace(':', "."))
}

/// The workspace a project's contributor steps run in: the root of the
/// package-manager workspace the project is a member of.
fn contributor_workspace(project_root: &Path) -> Option<PathBuf> {
    let manager = *cuenv_workspaces::detect_package_managers(project_root)
        .ok()?
        .first()?;
    Some(find_workspace_root(manager, project_root))
}

/// `target` as a path from `base`, with `..` where it lies outside. Both are
/// absolute.
fn relative_from(base: &Path, target: &Path) -> PathBuf {
    let base: Vec<Component<'_>> = base.components().collect();
    let target: Vec<Component<'_>> = target.components().collect();
    let shared = base
        .iter()
        .zip(&target)
        .take_while(|(left, right)| left == right)
        .count();
    base[shared..]
        .iter()
        .map(|_| Component::ParentDir)
        .chain(target[shared..].iter().copied())
        .collect()
}

fn forward_slashes(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// A directory in its canonical spelling, or as given when it cannot be
/// read (the commands that run in it report that).
fn canonical(path: PathBuf) -> PathBuf {
    std::fs::canonicalize(&path).unwrap_or(path)
}

#[cfg(test)]
#[path = "scope_tests.rs"]
mod tests;
