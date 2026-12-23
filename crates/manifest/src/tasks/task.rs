//! A single executable [`Task`]: a command or a script.

use std::collections::HashMap;

use serde::Serialize;

use super::cache_policy::TaskCachePolicy;
use super::capture_types::TaskCapture;
use super::dependency::TaskDependency;
use super::hermetic::{Hermetic, Sandbox};
use super::inputs::{Input, InputPattern, SourceLocation, TaskDirectory, TaskOutput};
use super::lock::TaskLock;
use super::output_style::OutputStyle;
use super::params::TaskParams;
use super::retry::RetryConfig;
use super::script_file::ScriptFile;
use super::shell::{ScriptShell, Shell, ShellOptions};

fn default_hermetic() -> Hermetic {
    Hermetic::Enabled(true)
}

fn passthrough_home_source<'a>(env_name: &'a str, value: &'a serde_json::Value) -> Option<&'a str> {
    const PASSTHROUGH_PREFIX: &str = "cuenv:passthrough:";

    if let Some(name) = value
        .as_str()
        .and_then(|value| value.strip_prefix(PASSTHROUGH_PREFIX))
    {
        return name.eq_ignore_ascii_case("HOME").then_some(name);
    }

    let object = value.as_object()?;
    if object
        .get("cuenvPassthrough")
        .and_then(serde_json::Value::as_bool)
        != Some(true)
    {
        return None;
    }

    let source = object
        .get("name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or(env_name);
    source.eq_ignore_ascii_case("HOME").then_some(source)
}

// =============================================================================
// Single Executable Task
// =============================================================================

/// A single executable task
///
/// Note: Custom deserialization is used to ensure that a Task can only be
/// deserialized when it has a `command` or `script` field. This is necessary
/// because TaskNode uses untagged enum, and we need to distinguish
/// between Task, TaskGroup, and TaskList during deserialization.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Task {
    /// CI token requirements for this task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci: Option<crate::ci::TaskCI>,
    /// Shell configuration for command execution (legacy, for backwards compatibility)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<Shell>,

    /// Command to execute. Required unless 'script' is provided.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub command: String,

    /// Inline script to execute (alternative to command).
    /// When script is provided, shell defaults to bash if not specified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,

    /// Shell interpreter for script-based tasks (e.g., bash, python, node)
    /// Only used when `script` is provided.
    #[serde(
        default,
        rename = "scriptShell",
        skip_serializing_if = "Option::is_none"
    )]
    pub script_shell: Option<ScriptShell>,

    /// Shell options for bash-like shells (errexit, nounset, pipefail, xtrace)
    /// Only used when `script` is provided with a POSIX-compatible shell.
    #[serde(
        default,
        rename = "shellOptions",
        skip_serializing_if = "Option::is_none"
    )]
    pub shell_options: Option<ShellOptions>,

    /// Arguments for the command
    #[serde(default)]
    pub args: Vec<String>,

    /// Environment variables for this task
    #[serde(default)]
    pub env: HashMap<String, serde_json::Value>,

    /// Runtime override for this task (inherits from project if not set)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<crate::manifest::Runtime>,

    /// Hermeticity settings. `true` (the default) or an options struct
    /// opts the task into isolated execution; `false` runs it directly in
    /// the workspace/project root.
    #[serde(default = "default_hermetic")]
    pub hermetic: Hermetic,

    /// Task dependencies - embedded task references with _name field
    /// In CUE, users write `dependsOn: [build, test]` with direct references.
    /// The Go bridge injects _name into each embedded task for identification.
    #[serde(default, rename = "dependsOn")]
    pub depends_on: Vec<TaskDependency>,

    /// Tasks that run after this one has finished, whether it passed, failed,
    /// timed out or was interrupted: `cleanup: [tasks.dbDown]`. Each runs
    /// once, after every task that names it has ended.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cleanup: Vec<TaskDependency>,

    /// Input files/resources
    #[serde(default)]
    pub inputs: Vec<Input>,

    /// Output files/resources
    #[serde(default)]
    pub outputs: Vec<String>,

    /// Task result cache policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<TaskCachePolicy>,

    /// Description of the task
    #[serde(default)]
    pub description: Option<String>,

    /// How the CLI prints this task's output; `--output-style` overrides it.
    #[serde(
        default,
        rename = "outputStyle",
        skip_serializing_if = "Option::is_none"
    )]
    pub output_style: Option<OutputStyle>,

    /// Task parameter definitions for CLI arguments
    #[serde(default)]
    pub params: Option<TaskParams>,

    /// Labels for task discovery via TaskMatcher
    /// Example: `labels: ["projen", "codegen"]`
    #[serde(default)]
    pub labels: Vec<String>,

    /// Execution timeout (e.g., "30m", "1h")
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<String>,

    /// Retry configuration for failed tasks
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<RetryConfig>,

    /// Continue execution even if this task fails (default: false)
    #[serde(default, rename = "continueOnError")]
    pub continue_on_error: bool,

    /// Lock held while the task runs, shared by every task that names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock: Option<TaskLock>,

    /// Named regex captures extracted from task stdout/stderr after execution
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub captures: HashMap<String, TaskCapture>,

    /// If set, specifies the project root where this task should execute:
    /// a task of another project runs in that project's directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<std::path::PathBuf>,

    /// Source file location where this task was defined (from CUE metadata).
    /// Used to determine default execution directory and for task listing grouping.
    #[serde(default, rename = "_source", skip_serializing_if = "Option::is_none")]
    pub source: Option<SourceLocation>,

    /// Source file location where this task is bound in the current CUE instance.
    /// Used by object-shaped `dir` values with `from: "caller"`.
    #[serde(
        default,
        rename = "_callerSource",
        skip_serializing_if = "Option::is_none"
    )]
    pub caller_source: Option<SourceLocation>,

    /// Working directory override.
    /// Resolves relative to the task definition, caller, or module root.
    #[serde(default, rename = "dir", skip_serializing_if = "Option::is_none")]
    pub directory: Option<TaskDirectory>,

    /// The file this task was discovered from, when a project's
    /// `taskScripts` declared it rather than CUE. Written by cuenv.
    #[serde(
        default,
        rename = "_cuenvScript",
        skip_serializing_if = "Option::is_none"
    )]
    pub script_file: Option<ScriptFile>,
}

// Custom deserialization for Task to ensure either command or script is present.
// This is necessary for untagged enum deserialization in TaskNode to work correctly.
impl<'de> serde::Deserialize<'de> for Task {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        // Helper struct that mirrors Task but with all optional fields
        #[derive(serde::Deserialize)]
        struct TaskHelper {
            #[serde(default)]
            ci: Option<crate::ci::TaskCI>,
            #[serde(default)]
            shell: Option<Shell>,
            #[serde(default)]
            command: Option<String>,
            #[serde(default)]
            script: Option<String>,
            #[serde(default, rename = "scriptShell")]
            script_shell: Option<ScriptShell>,
            #[serde(default, rename = "shellOptions")]
            shell_options: Option<ShellOptions>,
            #[serde(default)]
            args: Vec<String>,
            #[serde(default)]
            env: HashMap<String, serde_json::Value>,
            #[serde(default)]
            runtime: Option<crate::manifest::Runtime>,
            #[serde(default = "default_hermetic")]
            hermetic: Hermetic,
            #[serde(default, rename = "dependsOn")]
            depends_on: Vec<TaskDependency>,
            #[serde(default)]
            cleanup: Vec<TaskDependency>,
            #[serde(default)]
            inputs: Vec<Input>,
            #[serde(default)]
            outputs: Vec<String>,
            #[serde(default)]
            cache: Option<TaskCachePolicy>,
            #[serde(default)]
            description: Option<String>,
            #[serde(default, rename = "outputStyle")]
            output_style: Option<OutputStyle>,
            #[serde(default)]
            params: Option<TaskParams>,
            #[serde(default)]
            labels: Vec<String>,
            #[serde(default)]
            timeout: Option<String>,
            #[serde(default)]
            retry: Option<RetryConfig>,
            #[serde(default, rename = "continueOnError")]
            continue_on_error: bool,
            #[serde(default)]
            lock: Option<TaskLock>,
            #[serde(default)]
            captures: HashMap<String, TaskCapture>,
            #[serde(default)]
            project_root: Option<std::path::PathBuf>,
            #[serde(default, rename = "_source")]
            source: Option<SourceLocation>,
            #[serde(default, rename = "_callerSource")]
            caller_source: Option<SourceLocation>,
            #[serde(default, rename = "dir")]
            directory: Option<TaskDirectory>,
            #[serde(default, rename = "_cuenvScript")]
            script_file: Option<ScriptFile>,
        }

        let helper = TaskHelper::deserialize(deserializer)?;

        if let Some((env_name, _)) = helper.env.iter().find_map(|(env_name, value)| {
            passthrough_home_source(env_name, value).map(|source| (env_name, source))
        }) {
            return Err(serde::de::Error::custom(format!(
                "task env '{env_name}' cannot pass through host HOME; remove the marker. Host tasks with hermetic: false inherit the caller's environment"
            )));
        }

        // Validate: either command or script must be present
        let has_command = helper.command.as_ref().is_some_and(|c| !c.is_empty());
        let has_script = helper.script.is_some();

        if !has_command && !has_script {
            return Err(serde::de::Error::custom(
                "Task must have either 'command' or 'script' field",
            ));
        }

        Ok(Self {
            ci: helper.ci,
            shell: helper.shell,
            command: helper.command.unwrap_or_default(),
            script: helper.script,
            script_shell: helper.script_shell,
            shell_options: helper.shell_options,
            args: helper.args,
            env: helper.env,
            runtime: helper.runtime,
            hermetic: helper.hermetic,
            depends_on: helper.depends_on,
            cleanup: helper.cleanup,
            inputs: helper.inputs,
            outputs: helper.outputs,
            cache: helper.cache,
            description: helper.description,
            output_style: helper.output_style,
            params: helper.params,
            labels: helper.labels,
            timeout: helper.timeout,
            retry: helper.retry,
            continue_on_error: helper.continue_on_error,
            lock: helper.lock,
            captures: helper.captures,
            project_root: helper.project_root,
            source: helper.source,
            caller_source: helper.caller_source,
            directory: helper.directory,
            script_file: helper.script_file,
        })
    }
}

impl Default for Task {
    fn default() -> Self {
        Self {
            ci: None,
            shell: None,
            command: String::new(),
            script: None,
            script_shell: None,
            shell_options: None,
            args: vec![],
            env: HashMap::new(),
            runtime: None,
            hermetic: Hermetic::Enabled(true), // Default to hermetic execution
            depends_on: vec![],
            cleanup: vec![],
            inputs: vec![],
            outputs: vec![],
            cache: None,
            description: None,
            output_style: None,
            params: None,
            labels: vec![],
            timeout: None,
            retry: None,
            continue_on_error: false,
            lock: None,
            captures: HashMap::new(),
            project_root: None,
            source: None,
            caller_source: None,
            directory: None,
            script_file: None,
        }
    }
}

impl Task {
    /// Returns an iterator over dependency task names.
    pub fn dependency_names(&self) -> impl Iterator<Item = &str> {
        self.depends_on.iter().map(TaskDependency::task_name)
    }

    /// Returns an iterator over the names of the tasks that clean up after
    /// this one.
    pub fn cleanup_names(&self) -> impl Iterator<Item = &str> {
        self.cleanup.iter().map(TaskDependency::task_name)
    }

    /// Returns the effective cache policy for this task.
    #[must_use]
    pub fn cache_policy(&self) -> TaskCachePolicy {
        self.cache.clone().unwrap_or_default()
    }

    /// Whether this task runs a script, inline or discovered from `scriptDirs`.
    ///
    /// A script pipes its own commands (`gh api | jq`), so cuenv must not
    /// change how its children print.
    #[must_use]
    pub fn runs_script(&self) -> bool {
        self.script.is_some() || self.script_file.is_some()
    }

    /// Whether this task opts into hermetic execution.
    #[must_use]
    pub fn is_hermetic(&self) -> bool {
        self.hermetic.is_enabled()
    }

    /// Whether this task explicitly passes the host `HOME` into its child.
    #[must_use]
    pub fn has_host_home_passthrough(&self) -> bool {
        self.env_passthrough()
            .iter()
            .any(|name| name.eq_ignore_ascii_case("HOME"))
            || self
                .env
                .iter()
                .any(|(env_name, value)| passthrough_home_source(env_name, value).is_some())
    }

    /// Host environment variable names this task declares as action inputs.
    #[must_use]
    pub fn env_passthrough(&self) -> &[String] {
        self.hermetic.passthrough()
    }

    /// Filesystem isolation policy this task runs under.
    #[must_use]
    pub fn sandbox(&self) -> Sandbox {
        self.hermetic.sandbox()
    }

    /// Whether the task permits network access under strict OS confinement.
    #[must_use]
    pub fn network_allowed(&self) -> bool {
        self.hermetic.network()
    }

    /// Returns the description, or a default if not set.
    #[must_use]
    pub fn description(&self) -> &str {
        self.description
            .as_deref()
            .unwrap_or("No description provided")
    }

    /// Every file pattern of this task's inputs, each with where it starts:
    /// its own project's paths and the paths of its file references (see
    /// [`Input::patterns`]).
    pub fn input_patterns(&self) -> impl Iterator<Item = InputPattern<'_>> {
        self.inputs.iter().flat_map(Input::patterns)
    }

    /// Returns an iterator over same-project task output references.
    pub fn iter_task_outputs(&self) -> impl Iterator<Item = &TaskOutput> {
        self.inputs.iter().filter_map(Input::as_task_output)
    }

    /// Returns producer task names for original and expanded task-output inputs.
    pub fn iter_task_output_names(&self) -> impl Iterator<Item = &str> {
        self.inputs.iter().filter_map(Input::task_output_name)
    }
}

// =============================================================================
// Task graph trait implementations
// =============================================================================

impl cuenv_task_graph::TaskNodeData for Task {
    fn dependency_names(&self) -> impl Iterator<Item = &str> {
        self.depends_on.iter().map(TaskDependency::task_name)
    }

    fn cleanup_names(&self) -> impl Iterator<Item = &str> {
        self.cleanup.iter().map(TaskDependency::task_name)
    }
}

impl cuenv_task_graph::MutableTaskNodeData for Task {
    fn add_dependency(&mut self, dep: String) {
        if !cuenv_task_graph::TaskNodeData::has_dependency(self, &dep) {
            self.depends_on.push(TaskDependency::from_name(dep));
        }
    }
}

#[cfg(test)]
mod runs_script_tests {
    use super::Task;
    use serde_json::json;

    fn task(value: serde_json::Value) -> Result<Task, serde_json::Error> {
        serde_json::from_value(value)
    }

    #[test]
    fn a_command_is_not_a_script() -> Result<(), serde_json::Error> {
        assert!(!task(json!({"command": "cargo"}))?.runs_script());
        Ok(())
    }

    #[test]
    fn an_inline_script_and_a_discovered_file_are_scripts() -> Result<(), serde_json::Error> {
        assert!(task(json!({"script": "echo hi"}))?.runs_script());
        assert!(
            task(json!({
                "command": "bash",
                "args": ["tools/x.sh"],
                "_cuenvScript": {"path": "tools/x.sh", "interpreter": "bash"},
            }))?
            .runs_script()
        );
        Ok(())
    }
}

#[cfg(test)]
mod cleanup_tests {
    use super::Task;
    use serde_json::json;

    #[test]
    fn a_cleanup_is_read_and_written_back() -> Result<(), serde_json::Error> {
        let task: Task = serde_json::from_value(json!({
            "command": "test",
            "cleanup": ["down", {"_name": "#other:down"}],
        }))?;
        assert_eq!(
            task.cleanup_names().collect::<Vec<_>>(),
            ["down", "#other:down"]
        );
        let written = serde_json::to_value(&task)?;
        assert_eq!(
            written["cleanup"],
            json!([{"_name": "down"}, {"_name": "#other:down"}])
        );
        Ok(())
    }

    #[test]
    fn a_task_without_a_cleanup_writes_none() -> Result<(), serde_json::Error> {
        let task: Task = serde_json::from_value(json!({"command": "test"}))?;
        assert_eq!(task.cleanup_names().count(), 0);
        assert!(serde_json::to_value(&task)?.get("cleanup").is_none());
        Ok(())
    }
}
