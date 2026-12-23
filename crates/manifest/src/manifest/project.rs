use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path, PathBuf};

use super::{
    CodegenConfig, ContainerImage, Formatters, NodeDiagnostics, Runtime, Service, VcsDependency,
};
use crate::ci::CI;
use crate::config::Config;
use crate::context::ContextDefinition;
use crate::environment::{ConsumerEnv, Env, EnvValue};
use crate::hook::{Hook, Hooks};
use crate::tasks::{
    Input, MappedInput, SourceLocation, Task, TaskDirectoryBase, TaskNode, TaskOutput,
    literal_path_prefix,
};

// ============================================================================
// Project Type
// ============================================================================

#[derive(Clone)]
struct DeclaredTaskOutputs {
    outputs: Vec<String>,
    base: Option<PathBuf>,
}

/// Root Project configuration structure (leaf node - cannot unify with other projects)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Project {
    /// Configuration settings
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<Config>,

    /// Project name (unique identifier, required by the CUE schema)
    pub name: String,

    /// Human-readable project group inherited from a base.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,

    /// Presentation label independent of the unique project name.
    #[serde(rename = "displayName", skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,

    /// Environment variables configuration
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<Env>,

    /// The project's variables: a dictionary that reaches no process until a
    /// consumer names an entry in its own `env`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub vars: BTreeMap<String, EnvValue>,

    /// The environments `-e` may select, and a scoped value may name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub environments: BTreeMap<String, serde_json::Value>,

    /// Named contexts, selected from the facts of an invocation
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub contexts: HashMap<String, ContextDefinition>,

    /// What `cuenv exec -- COMMAND` receives, by the command as typed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub exec: BTreeMap<String, ConsumerEnv>,

    /// What `cuenv shell` and the shell integration receive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<ConsumerEnv>,

    /// Hooks configuration
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hooks: Option<Hooks>,

    /// Cuenv-managed VCS dependencies.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub vcs: HashMap<String, VcsDependency>,

    /// CI configuration
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ci: Option<CI>,

    /// Project-level cache settings (where the cache lives).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<super::Cache>,

    /// Tasks configuration
    #[serde(default)]
    pub tasks: HashMap<String, TaskNode>,

    /// Services configuration — long-running supervised processes.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub services: HashMap<String, Service>,

    /// Container image build definitions.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub images: HashMap<String, ContainerImage>,

    /// Codegen configuration for code generation
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codegen: Option<CodegenConfig>,

    /// Runtime configuration (project-level default for all tasks)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime: Option<Runtime>,

    /// Formatters configuration
    #[serde(skip_serializing_if = "Option::is_none")]
    pub formatters: Option<Formatters>,

    /// Raw infrastructure configuration. Ordinary commands do not consume it
    /// and must tolerate unselected environments with incomplete CUE values.
    /// Infrastructure commands decode the selected configuration strictly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub infrastructure: Option<serde_json::Value>,

    /// Problems found in single nodes while the evaluated value was read,
    /// raised where a graph, affected detection or CI compilation reaches
    /// the node (see [`NodeDiagnostics`]). Written by cuenv, never by CUE.
    #[serde(
        default,
        rename = "_cuenvDiagnostics",
        skip_serializing_if = "NodeDiagnostics::is_empty"
    )]
    pub diagnostics: NodeDiagnostics,
}

/// The selected environment (`-e`) is not one the project declares.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "environment '{requested}' is not declared in project '{project}'; {}",
    declared_list(.declared)
)]
pub struct UndeclaredEnvironment {
    /// The project the environment was selected for.
    pub project: String,
    /// The name given with `-e`.
    pub requested: String,
    /// The environments the project declares, sorted.
    pub declared: Vec<String>,
}

fn declared_list(declared: &[String]) -> String {
    if declared.is_empty() {
        "declare it under `environments`".to_string()
    } else {
        format!("declared environments: {}", declared.join(", "))
    }
}

impl Project {
    /// The environments the project declares: `environments`, and the names
    /// `env.environment` has values for, sorted.
    #[must_use]
    pub fn declared_environments(&self) -> Vec<String> {
        let legacy = self
            .env
            .iter()
            .flat_map(|env| env.environment.iter().flatten())
            .map(|(name, _)| name);
        let mut declared: Vec<String> = self.environments.keys().chain(legacy).cloned().collect();
        declared.sort();
        declared.dedup();
        declared
    }

    /// Check that `name`, given with `-e`, is an environment the project
    /// declares. A project that declares none and pulls no `vars` has nothing
    /// an environment could select, and accepts any name.
    ///
    /// # Errors
    ///
    /// Returns [`UndeclaredEnvironment`] naming the declared environments.
    pub fn check_environment(&self, name: &str) -> Result<(), UndeclaredEnvironment> {
        let declared = self.declared_environments();
        if declared.iter().any(|known| known == name) {
            return Ok(());
        }
        if declared.is_empty() && self.vars.is_empty() {
            return Ok(());
        }
        Err(UndeclaredEnvironment {
            project: self.name.clone(),
            requested: name.to_string(),
            declared,
        })
    }

    /// Create a new Project configuration with a required name.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }

    /// Get hooks to execute when entering environment as a map (name -> hook)
    #[must_use]
    pub fn on_enter_hooks_map(&self) -> HashMap<String, Hook> {
        self.hooks
            .as_ref()
            .and_then(|h| h.on_enter.as_ref())
            .cloned()
            .unwrap_or_default()
    }

    /// Get hooks to execute when entering environment, sorted by (order, name)
    #[must_use]
    pub fn on_enter_hooks(&self) -> Vec<Hook> {
        let map = self.on_enter_hooks_map();
        let mut hooks: Vec<(String, Hook)> = map.into_iter().collect();
        hooks.sort_by(|a, b| a.1.order.cmp(&b.1.order).then(a.0.cmp(&b.0)));
        hooks.into_iter().map(|(_, h)| h).collect()
    }

    /// Get hooks to execute when exiting environment as a map (name -> hook)
    #[must_use]
    pub fn on_exit_hooks_map(&self) -> HashMap<String, Hook> {
        self.hooks
            .as_ref()
            .and_then(|h| h.on_exit.as_ref())
            .cloned()
            .unwrap_or_default()
    }

    /// Get hooks to execute when exiting environment, sorted by (order, name)
    #[must_use]
    pub fn on_exit_hooks(&self) -> Vec<Hook> {
        let map = self.on_exit_hooks_map();
        let mut hooks: Vec<(String, Hook)> = map.into_iter().collect();
        hooks.sort_by(|a, b| a.1.order.cmp(&b.1.order).then(a.0.cmp(&b.0)));
        hooks.into_iter().map(|(_, h)| h).collect()
    }

    /// Get hooks to execute before git push as a map (name -> hook)
    #[must_use]
    pub fn pre_push_hooks_map(&self) -> HashMap<String, Hook> {
        self.hooks
            .as_ref()
            .and_then(|h| h.pre_push.as_ref())
            .cloned()
            .unwrap_or_default()
    }

    /// Get hooks to execute before git push, sorted by (order, name)
    #[must_use]
    pub fn pre_push_hooks(&self) -> Vec<Hook> {
        let map = self.pre_push_hooks_map();
        let mut hooks: Vec<(String, Hook)> = map.into_iter().collect();
        hooks.sort_by(|a, b| a.1.order.cmp(&b.1.order).then(a.0.cmp(&b.0)));
        hooks.into_iter().map(|(_, h)| h).collect()
    }

    /// Expand task-output inputs and add the dependencies they imply.
    ///
    /// Every task-output input (`{task: "x"}`, or a task's `outputFiles`) adds
    /// a dependency on its producer. One of this project is rewritten to the
    /// files its producer declares (see [`MappedInput`]); one of another
    /// project (`#project:task`) is rewritten once that project is loaded.
    ///
    /// `instance_path` is the project's directory relative to the CUE module
    /// root (`.` or empty for the root): an explicit `map` places its `to`
    /// below it, and a task without source metadata is taken to run there.
    pub fn expand_cross_project_references(&mut self, instance_path: &Path) {
        let project_path = normalize_relative(instance_path).unwrap_or_default();
        let declared_outputs = self.declared_outputs_by_task(&project_path);
        let expansion = TaskExpansion {
            declared_outputs: &declared_outputs,
            project_path: &project_path,
        };
        for task_node in self.tasks.values_mut() {
            expansion.expand_node(task_node);
        }
    }

    /// Map every task's dotted path to the outputs it declares.
    ///
    /// Consuming a task's output is resolved against this: the consumer's
    /// inputs become the producer's output paths, so the consumer's cache key
    /// is a function of what the producer actually built.
    fn declared_outputs_by_task(
        &self,
        project_path: &Path,
    ) -> HashMap<String, DeclaredTaskOutputs> {
        let mut declared = HashMap::new();
        for (name, node) in &self.tasks {
            collect_declared_outputs(
                DeclaredNode {
                    path: name,
                    node,
                    project_path,
                },
                &mut declared,
            );
        }
        declared
    }
}

/// A node of the task tree while its declared outputs are collected.
#[derive(Clone, Copy)]
struct DeclaredNode<'node> {
    /// The node's dotted path.
    path: &'node str,
    node: &'node TaskNode,
    /// The project's directory, relative to the CUE module root.
    project_path: &'node Path,
}

fn collect_declared_outputs(
    declared_node: DeclaredNode<'_>,
    declared: &mut HashMap<String, DeclaredTaskOutputs>,
) {
    let DeclaredNode {
        path,
        node,
        project_path,
    } = declared_node;
    match node {
        TaskNode::Task(task) => {
            declared.insert(
                path.to_string(),
                DeclaredTaskOutputs {
                    outputs: task.outputs.clone(),
                    base: task_output_base(task, project_path),
                },
            );
        }
        TaskNode::Group(group) => {
            for (child, sub_node) in &group.children {
                collect_declared_outputs(
                    DeclaredNode {
                        path: &format!("{path}.{child}"),
                        node: sub_node,
                        project_path,
                    },
                    declared,
                );
            }
        }
        TaskNode::Sequence(steps) => {
            for (index, sub_node) in steps.iter().enumerate() {
                collect_declared_outputs(
                    DeclaredNode {
                        path: &format!("{path}[{index}]"),
                        node: sub_node,
                        project_path,
                    },
                    declared,
                );
            }
        }
    }
}

/// What rewriting a project's inputs reads: the outputs its tasks declare
/// and where the project lies in its CUE module.
#[derive(Clone, Copy)]
struct TaskExpansion<'expansion> {
    declared_outputs: &'expansion HashMap<String, DeclaredTaskOutputs>,
    project_path: &'expansion Path,
}

impl TaskExpansion<'_> {
    fn expand_node(self, node: &mut TaskNode) {
        match node {
            TaskNode::Task(task) => self.expand_task(task),
            TaskNode::Group(group) => {
                for sub_node in group.children.values_mut() {
                    self.expand_node(sub_node);
                }
            }
            TaskNode::Sequence(steps) => {
                for sub_node in steps {
                    self.expand_node(sub_node);
                }
            }
        }
    }

    fn expand_task(self, task: &mut Task) {
        let mut new_inputs = Vec::new();
        let mut implicit_deps = Vec::new();

        // Process existing inputs
        for input in &task.inputs {
            match input {
                Input::Task(task_output) => {
                    // Consuming a task's output is a dependency on it. Bazel
                    // and buck2 both derive the edge from the reference rather
                    // than making you declare it twice; without this the
                    // consumer can be scheduled alongside its producer. A
                    // task of another project (`#project:task`) is expanded
                    // once that project is loaded.
                    implicit_deps.push(task_output.task.clone());
                    match self.mapped_task_output(task_output) {
                        Some(mapped) => new_inputs.extend(mapped.into_iter().map(Input::Mapped)),
                        // An unresolvable reference is left alone rather than
                        // silently dropped: the cache layer reports it.
                        None => new_inputs.push(input.clone()),
                    }
                }
                // An ordinary path input, already concrete. Files of another
                // project or of the module are no task's output, so they add
                // no dependency; they are bound to a directory once the
                // projects they name are known.
                Input::Path(_) | Input::Mapped(_) | Input::Files(_) => {
                    new_inputs.push(input.clone());
                }
            }
        }

        task.inputs = new_inputs;

        // Add unique implicit dependencies
        for dep in implicit_deps {
            if !task.depends_on.iter().any(|d| d.task_name() == dep) {
                task.depends_on
                    .push(crate::tasks::TaskDependency::from_name(dep));
            }
        }
    }

    /// The files a task-output input stands for, or `None` when its producer
    /// is unknown or runs outside the module.
    ///
    /// Rewriting to the producer's concrete output paths makes the consumer's
    /// cache key a function of what the producer built. Hashing the produced
    /// *content* rather than the producer's own key is what gives early
    /// cutoff: a producer that reruns and emits identical bytes leaves every
    /// consumer's key unchanged.
    ///
    /// Without `map` each output is staged where the producer writes it. An
    /// explicit `map` stages `from` at `to` below the consumer's project.
    fn mapped_task_output(self, task_output: &TaskOutput) -> Option<Vec<MappedInput>> {
        let declared = self.declared_outputs.get(&task_output.task)?;
        let base = declared.base.as_ref()?;
        let mapped = |source: &str, destination: PathBuf| MappedInput {
            source: path_to_forward_slashes(&base.join(source)),
            destination: path_to_forward_slashes(&destination),
            producer_task: Some(task_output.task.clone()),
            anchor: None,
        };
        Some(match &task_output.map {
            Some(mappings) => mappings
                .iter()
                .map(|mapping| mapped(&mapping.from, self.project_path.join(&mapping.to)))
                .collect(),
            None => declared
                .outputs
                .iter()
                .map(|output| mapped(output, base.join(literal_path_prefix(output))))
                .collect(),
        })
    }
}

impl Task {
    /// Every file this task declares in `outputs`, as the input of a task
    /// that reads them through `outputFiles`: each staged where this task
    /// writes it, with `producer` (the name the reader's graph gives this
    /// task) as its producer. Paths are relative to the root of the CUE
    /// module, in which this task's project lies at `project_path`.
    ///
    /// `None` when the task writes outside the module.
    #[must_use]
    pub fn output_file_inputs(
        &self,
        project_path: &Path,
        producer: &str,
    ) -> Option<Vec<MappedInput>> {
        let project_path = normalize_relative(project_path)?;
        let base = task_output_base(self, &project_path)?;
        Some(
            self.outputs
                .iter()
                .map(|output| MappedInput {
                    source: path_to_forward_slashes(&base.join(output)),
                    destination: path_to_forward_slashes(&base.join(literal_path_prefix(output))),
                    producer_task: Some(producer.to_string()),
                    anchor: None,
                })
                .collect(),
        )
    }
}

/// The directory a task writes its outputs below, relative to the CUE module
/// root: its `dir`, else the directory of the file that defines it, else the
/// project's own directory. `None` when it lies outside the module.
fn task_output_base(task: &Task, project_path: &Path) -> Option<PathBuf> {
    let directory_of = |source: Option<&SourceLocation>| {
        source.map_or_else(
            || project_path.to_path_buf(),
            |location| {
                location
                    .directory()
                    .map_or_else(PathBuf::new, PathBuf::from)
            },
        )
    };

    let joined = match &task.directory {
        Some(directory) => {
            let base = match directory.from {
                TaskDirectoryBase::Definition => directory_of(task.source.as_ref()),
                TaskDirectoryBase::Caller => directory_of(task.caller_source.as_ref()),
                TaskDirectoryBase::Module => PathBuf::new(),
            };
            base.join(&directory.path)
        }
        None => directory_of(task.source.as_ref()),
    };
    normalize_relative(&joined)
}

fn normalize_relative(path: &Path) -> Option<PathBuf> {
    let mut normalized = PathBuf::new();
    for component in path.components() {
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
    }
    Some(normalized)
}

fn path_to_forward_slashes(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

#[cfg(test)]
#[path = "project_tests.rs"]
mod tests;
