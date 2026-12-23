//! The JSON `cuenv query` prints.
//!
//! This is a public contract: scripts and agents read it, so a field is
//! never renamed or removed within a `version`, and every entry has the same
//! fields (`null` where one does not apply). Add fields freely; anything
//! else bumps [`QUERY_VERSION`] and ships a new JSON Schema beside the old.

use cuenv_core::tasks::{FilesAnchor, Input, Task, TaskCacheMode, TaskNode};
use cuenv_task_exec::IndexedTask;
use serde::Serialize;

/// The contract version both outputs carry.
pub const QUERY_VERSION: u32 = 1;

/// What `cuenv query projects` prints.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct ProjectsOutput {
    /// The contract version, [`QUERY_VERSION`].
    pub version: u32,
    /// Matching projects, ordered by name and then path.
    pub projects: Vec<ProjectEntry>,
}

/// What `cuenv query tasks` prints.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct TasksOutput {
    /// The contract version, [`QUERY_VERSION`].
    pub version: u32,
    /// Matching tasks, ordered by project and then task name.
    pub tasks: Vec<TaskEntry>,
}

/// One project of the module.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct ProjectEntry {
    /// The project's `name`.
    pub name: String,
    /// The project's directory, relative to the module root (`.` for the
    /// root itself), written with `/`.
    pub path: String,
    /// The project's `displayName`, if it has one.
    #[serde(rename = "displayName")]
    pub display_name: Option<String>,
    /// The project's `group`, if it has one.
    pub group: Option<String>,
}

/// One task, group or sequence of a project.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct TaskEntry {
    /// The `name` of the project the task belongs to.
    pub project: String,
    /// The task's name within the project: `build`, or `checks.lint` for a
    /// member of a group.
    pub name: String,
    /// The project's directory, relative to the module root.
    pub path: String,
    /// What the entry is.
    pub kind: TaskKind,
    /// The task's `labels`; empty for a group or a sequence.
    pub labels: Vec<String>,
    /// What the task waits for, by name (`#project:task` for a task of
    /// another project).
    #[serde(rename = "dependsOn")]
    pub depends_on: Vec<String>,
    /// What the task reads; empty for a group or a sequence.
    pub inputs: Vec<InputEntry>,
    /// The paths the task declares as outputs.
    pub outputs: Vec<String>,
    /// How the task uses the result cache, or `null` for a group or a
    /// sequence.
    #[serde(rename = "cacheMode")]
    pub cache_mode: Option<CacheMode>,
    /// Whether the task runs hermetically, or `null` for a group or a
    /// sequence.
    pub hermetic: Option<bool>,
    /// Whether the task cannot run without arguments (a parameter is
    /// required and has no default).
    #[serde(rename = "requiresArguments")]
    pub requires_arguments: bool,
    /// The task's `description`, if it has one.
    pub description: Option<String>,
}

/// What a task entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum TaskKind {
    /// A command or an inline script.
    Task,
    /// A set of tasks that run together.
    Group,
    /// Tasks that run one after another.
    Sequence,
    /// A script file cuenv discovered in a script directory.
    Script,
}

/// How a task uses the result cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "kebab-case")]
pub enum CacheMode {
    /// Never read or write the cache.
    Never,
    /// Read only.
    Read,
    /// Write only.
    Write,
    /// Read and write.
    ReadWrite,
}

impl From<TaskCacheMode> for CacheMode {
    fn from(mode: TaskCacheMode) -> Self {
        match mode {
            TaskCacheMode::Never => Self::Never,
            TaskCacheMode::Read => Self::Read,
            TaskCacheMode::Write => Self::Write,
            TaskCacheMode::ReadWrite => Self::ReadWrite,
        }
    }
}

/// One input of a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum InputEntry {
    /// A file or glob of the task's own project.
    Path {
        /// The path or glob, as written.
        path: String,
    },
    /// Files of another project, or of the module.
    Files {
        /// The project the paths start from, or `null` for the module root.
        project: Option<String>,
        /// Paths and globs below that anchor.
        paths: Vec<String>,
    },
    /// The declared outputs of another task.
    TaskOutput {
        /// The task: a name of this project, or `#project:task`.
        task: String,
    },
    /// Outputs of another task, placed at another path.
    Mapped {
        /// The path or glob that task produced, relative to the module root.
        source: String,
        /// Where it is placed, relative to the module root.
        destination: String,
        /// The task that produced it, when there is one.
        task: Option<String>,
    },
}

impl InputEntry {
    fn from_input(input: &Input) -> Self {
        match input {
            Input::Path(path) => Self::Path { path: path.clone() },
            Input::Files(files) => Self::Files {
                project: match &files.anchor {
                    FilesAnchor::Project(name) => Some(name.clone()),
                    FilesAnchor::Module => None,
                },
                paths: files.paths.clone(),
            },
            Input::Task(output) => Self::TaskOutput {
                task: output.task.clone(),
            },
            Input::Mapped(mapped) => Self::Mapped {
                source: mapped.source.clone(),
                destination: mapped.destination.clone(),
                task: mapped.producer_task.clone(),
            },
        }
    }
}

/// Where a task is, for [`task_entry`].
pub struct TaskPlace<'place> {
    /// The project's name.
    pub project: &'place str,
    /// The project's directory, relative to the module root.
    pub path: &'place str,
}

/// Describe one entry of a project's task index.
#[must_use]
pub fn task_entry(place: &TaskPlace<'_>, entry: &IndexedTask) -> TaskEntry {
    let mut described = TaskEntry {
        project: place.project.to_owned(),
        name: entry.name.clone(),
        path: place.path.to_owned(),
        kind: TaskKind::Task,
        labels: Vec::new(),
        depends_on: Vec::new(),
        inputs: Vec::new(),
        outputs: Vec::new(),
        cache_mode: None,
        hermetic: None,
        requires_arguments: entry.needs_arguments(),
        description: None,
    };
    match &entry.node {
        TaskNode::Task(task) => describe_task(&mut described, task),
        TaskNode::Group(group) => {
            described.kind = TaskKind::Group;
            described.depends_on = group
                .depends_on
                .iter()
                .map(|dependency| dependency.name.clone())
                .collect();
            described.description.clone_from(&group.description);
        }
        TaskNode::Sequence(_) => described.kind = TaskKind::Sequence,
    }
    described
}

fn describe_task(described: &mut TaskEntry, task: &Task) {
    if task.script_file.is_some() {
        described.kind = TaskKind::Script;
    }
    described.labels.clone_from(&task.labels);
    described.depends_on = task
        .depends_on
        .iter()
        .map(|dependency| dependency.name.clone())
        .collect();
    described.inputs = task.inputs.iter().map(InputEntry::from_input).collect();
    described.outputs.clone_from(&task.outputs);
    described.cache_mode = Some(task.cache_policy().mode.into());
    described.hermetic = Some(task.is_hermetic());
    described.description.clone_from(&task.description);
}
