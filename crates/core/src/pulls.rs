//! Who receives what: the variables each consumer of a project pulls into its
//! own `env`.
//!
//! A pull is written `NPM_TOKEN: vars.NPM_TOKEN`; once the project is
//! evaluated, only the value is left. A consumer variable is therefore tied to
//! a `vars` entry when the two hold the identical value (the same secret
//! reference, the same scoped value). A variable that no `vars` entry
//! matches is the consumer's own literal.
//!
//! `cuenv env print` lists the pulls with [`pulls`]; `cuenv audit` reads the
//! same list.

use std::collections::{BTreeMap, HashMap};

use cuenv_manifest::environment::EnvValue;
use cuenv_manifest::manifest::Project;
use cuenv_manifest::tasks::{Task, TaskNode};
use serde_json::Value;

/// What receives variables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ConsumerKind {
    /// A task, a script (which runs as a task) or a task of a group or
    /// sequence, by its full name.
    Task,
    /// A service, by name.
    Service,
    /// A command run by `cuenv exec`, as written on the command line.
    Exec,
    /// The shell.
    Shell,
    /// The infrastructure engine.
    Infrastructure,
}

impl ConsumerKind {
    /// The kind as it is written in output.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Service => "service",
            Self::Exec => "exec",
            Self::Shell => "shell",
            Self::Infrastructure => "infrastructure",
        }
    }
}

/// One consumer: its kind and name. The shell and infrastructure have no
/// name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ConsumerName {
    /// What kind of consumer it is.
    pub kind: ConsumerKind,
    /// Its name; empty for the shell and infrastructure.
    pub name: String,
}

/// A variable a consumer receives.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pull {
    /// The variable as the consumer sees it.
    pub variable: String,
    /// The `vars` entries holding the identical value, sorted; empty for a
    /// value the consumer writes itself.
    pub from: Vec<String>,
}

/// Every consumer of the project that has an `env`, and what it receives.
#[must_use]
pub fn pulls(project: &Project) -> BTreeMap<ConsumerName, Vec<Pull>> {
    let known: HashMap<&String, Value> = project
        .vars
        .iter()
        .filter_map(|(name, value)| Some((name, serde_json::to_value(value).ok()?)))
        .collect();
    let mut consumers: BTreeMap<ConsumerName, Vec<Pull>> = BTreeMap::new();
    let mut add = |kind: ConsumerKind, name: &str, env: Vec<(String, Value)>| {
        if env.is_empty() {
            return;
        }
        let mut list: Vec<Pull> = env
            .into_iter()
            .map(|(variable, value)| {
                let mut from: Vec<String> = known
                    .iter()
                    .filter(|(_, vars_value)| **vars_value == value)
                    .map(|(name, _)| (*name).clone())
                    .collect();
                from.sort();
                Pull { variable, from }
            })
            .collect();
        list.sort();
        consumers.insert(
            ConsumerName {
                kind,
                name: name.to_string(),
            },
            list,
        );
    };

    for (task_name, task) in leaf_tasks(project) {
        let env = task
            .env
            .iter()
            .map(|(variable, value)| (variable.clone(), value.clone()))
            .collect();
        add(ConsumerKind::Task, &task_name, env);
    }
    for (name, service) in &project.services {
        add(ConsumerKind::Service, name, values(&service.env));
    }
    for (command, exec) in &project.exec {
        add(ConsumerKind::Exec, command, values(&exec.env));
    }
    if let Some(shell) = &project.shell {
        add(ConsumerKind::Shell, "", values(&shell.env));
    }
    let infrastructure_env = project
        .infrastructure
        .as_ref()
        .and_then(|infrastructure| infrastructure.get("env"))
        .and_then(Value::as_object)
        .map(|env| env.iter().map(|(k, v)| (k.clone(), v.clone())).collect());
    if let Some(env) = infrastructure_env {
        add(ConsumerKind::Infrastructure, "", env);
    }
    consumers
}

fn values(env: &HashMap<String, EnvValue>) -> Vec<(String, Value)> {
    env.iter()
        .filter_map(|(name, value)| Some((name.clone(), serde_json::to_value(value).ok()?)))
        .collect()
}

/// Every task of the project, by the name the graph gives it: `build`,
/// `deploy.staging` for a group child and `release[0]` for a sequence item.
#[must_use]
pub fn leaf_tasks(project: &Project) -> Vec<(String, &Task)> {
    let mut into = Vec::new();
    for (name, node) in &project.tasks {
        collect_tasks(name, node, &mut into);
    }
    into
}

/// The task called `name`, as [`leaf_tasks`] names them.
#[must_use]
pub fn find_task<'project>(project: &'project Project, name: &str) -> Option<&'project Task> {
    leaf_tasks(project)
        .into_iter()
        .find(|(task_name, _)| task_name == name)
        .map(|(_, task)| task)
}

fn collect_tasks<'node>(name: &str, node: &'node TaskNode, into: &mut Vec<(String, &'node Task)>) {
    match node {
        TaskNode::Task(task) => into.push((name.to_string(), task)),
        TaskNode::Group(group) => {
            for (child, node) in &group.children {
                collect_tasks(&format!("{name}.{child}"), node, into);
            }
        }
        TaskNode::Sequence(items) => {
            for (index, node) in items.iter().enumerate() {
                collect_tasks(&format!("{name}[{index}]"), node, into);
            }
        }
    }
}

/// The consumers that receive `variable` of `vars`, sorted.
#[must_use]
pub fn consumers_of(
    pulled: &BTreeMap<ConsumerName, Vec<Pull>>,
    variable: &str,
) -> Vec<(ConsumerName, String)> {
    pulled
        .iter()
        .flat_map(|(consumer, list)| {
            list.iter()
                .filter(|pull| pull.from.iter().any(|name| name == variable))
                .map(move |pull| (consumer.clone(), pull.variable.clone()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn project() -> Project {
        serde_json::from_value(json!({
            "name": "web",
            "vars": {
                "NPM_TOKEN": {"resolver": "onepassword", "ref": "op://v/i/f"},
                "API_URL": {"cuenvScopedVar": true, "default": "d", "production": "p"},
                "LEVEL": "info",
            },
            "tasks": {
                "build": {"command": "bun", "env": {
                    "NPM_TOKEN": {"resolver": "onepassword", "ref": "op://v/i/f"},
                    "MODE": "ci",
                }},
                "deploy": {"type": "group", "child": {"command": "x", "env": {
                    "URL": {"cuenvScopedVar": true, "default": "d", "production": "p"},
                }}},
            },
            "exec": {"bun": {"env": {"NPM_TOKEN": {"resolver": "onepassword", "ref": "op://v/i/f"}}}},
            "shell": {"env": {"LEVEL": "info"}},
            "infrastructure": {"env": {"URL": {"cuenvScopedVar": true, "default": "d", "production": "p"}}},
        }))
        .unwrap()
    }

    fn consumer(kind: ConsumerKind, name: &str) -> ConsumerName {
        ConsumerName {
            kind,
            name: name.to_string(),
        }
    }

    #[test]
    fn a_pulled_value_is_tied_to_the_var_that_holds_it() {
        let pulled = pulls(&project());
        let build = &pulled[&consumer(ConsumerKind::Task, "build")];
        let token = build.iter().find(|p| p.variable == "NPM_TOKEN").unwrap();
        assert_eq!(token.from, ["NPM_TOKEN"]);
        let mode = build.iter().find(|p| p.variable == "MODE").unwrap();
        assert_eq!(mode.from, [] as [String; 0]);
    }

    #[test]
    fn a_group_child_is_named_like_the_graph_names_it() {
        let pulled = pulls(&project());
        let url = &pulled[&consumer(ConsumerKind::Task, "deploy.child")];
        assert_eq!(url[0].from, ["API_URL"]);
    }

    #[test]
    fn consumers_of_a_variable_are_found_across_kinds() {
        let pulled = pulls(&project());
        let names: Vec<(ConsumerKind, String)> = consumers_of(&pulled, "NPM_TOKEN")
            .into_iter()
            .map(|(consumer, _)| (consumer.kind, consumer.name))
            .collect();
        assert_eq!(
            names,
            [
                (ConsumerKind::Task, "build".to_string()),
                (ConsumerKind::Exec, "bun".to_string()),
            ]
        );
        let url: Vec<ConsumerKind> = consumers_of(&pulled, "API_URL")
            .into_iter()
            .map(|(consumer, _)| consumer.kind)
            .collect();
        assert_eq!(url, [ConsumerKind::Task, ConsumerKind::Infrastructure]);
    }
}
