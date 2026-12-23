//! The pulls that keep each consumer receiving what the old `env` gave it.

use super::legacy::{
    self, Consumer, ConsumerKind, LegacyEnv, Scope, TaskInfo, leaf_tasks, parse_contexts,
};
use super::render::{self, Pulls};
use super::source::{Anchor, Problem};
use super::{FileState, Instance};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;

/// What each consumer of a project has to pull.
#[derive(Debug, Default)]
pub(super) struct Plan {
    tasks: Vec<(TaskInfo, Pulls)>,
    services: Vec<(String, Pulls)>,
    exec: Vec<(String, Pulls)>,
    shell: Pulls,
    infrastructure: Pulls,
    /// What the rewrite cannot keep exactly.
    pub(super) notes: Vec<Problem>,
}

type Emitted = HashMap<(String, Consumer), BTreeSet<String>>;

/// The file of an instance's own directory that gets its pulls: the one that
/// declares its `env`, else the one that declares the project.
pub(super) fn anchor_file(
    instance: &Instance,
    files: &BTreeMap<String, FileState>,
) -> Option<String> {
    let own: Vec<&String> = instance
        .files
        .iter()
        .filter(|file| super::dir_of(file) == instance.dir)
        .collect();
    own.iter()
        .find(|file| !files[**file].findings.env_decls.is_empty())
        .or_else(|| own.iter().find(|file| files[**file].findings.is_project))
        .map(|file| (*file).clone())
}

/// What the project's pipelines select with `-e` that no arm declares.
pub(super) fn undeclared_environments(
    instance: &Instance,
    files: &BTreeMap<String, FileState>,
) -> Vec<String> {
    let mut used: BTreeSet<String> = BTreeSet::new();
    if let Some(pipelines) = instance
        .json
        .pointer("/ci/pipelines")
        .and_then(Value::as_object)
    {
        for pipeline in pipelines.values() {
            if let Some(name) = pipeline.get("environment").and_then(Value::as_str) {
                used.insert(name.to_string());
            }
        }
    }
    let declared: BTreeSet<String> = instance
        .files
        .iter()
        .flat_map(|file| files[file].findings.env_decls.iter())
        .flat_map(|decl| decl.leaves.iter())
        .filter_map(|leaf| match leaf {
            super::source::Leaf::Variable { arm, .. } => match arm {
                legacy::Arm::Environment(name)
                | legacy::Arm::Context {
                    environment: Some(name),
                    ..
                } => Some(name.clone()),
                _ => None,
            },
            super::source::Leaf::WholeContext { .. } => None,
        })
        .collect();
    used.difference(&declared).cloned().collect()
}

/// Work out the pulls of one project.
pub(super) fn plan(instance: &Instance, ancestors: &[String], emitted: &mut Emitted) -> Plan {
    let mut plan = Plan::default();
    let Some(env) = instance.json.get("env") else {
        return plan;
    };
    let Ok(legacy) = LegacyEnv::parse(env) else {
        return plan;
    };
    let contexts = parse_contexts(instance.json.get("contexts"));
    let tasks = leaf_tasks(instance.json.get("tasks"));
    let scope = Scope {
        env: &legacy,
        contexts: &contexts,
        tasks: &tasks,
    };
    let splits = legacy.splits(&contexts);
    let mut note = |label: &str, message: String| {
        plan.notes.push(Problem {
            line: 0,
            message: format!("{label}: {message}"),
        });
    };
    let mut decide = |consumer: Consumer, own: &[String], notes: &mut Vec<(String, String)>| {
        let delivery = scope.delivery(&consumer);
        let inherited: BTreeSet<String> = ancestors
            .iter()
            .filter_map(|dir| emitted.get(&(dir.clone(), consumer.clone())))
            .flatten()
            .cloned()
            .collect();
        let pulls: Pulls = delivery
            .pulls
            .into_iter()
            .filter(|name| !own.contains(name) && !inherited.contains(name))
            .map(|name| match splits.get(&name) {
                Some(split) if consumer.kind != ConsumerKind::Infrastructure => {
                    render::aliased(&name, &split.alias)
                }
                _ => name,
            })
            .collect();
        for message in delivery.notes {
            notes.push((describe(&consumer), message));
        }
        emitted
            .entry((instance.dir.clone(), consumer))
            .or_default()
            .extend(
                pulls
                    .iter()
                    .map(|pull| render::pulled_name(pull).to_string()),
            );
        pulls
    };

    let mut pending: Vec<(String, String)> = Vec::new();
    let mut task_pulls = Vec::new();
    for task in &tasks {
        let consumer = Consumer {
            kind: ConsumerKind::Task,
            name: task.name.clone(),
        };
        let pulls = decide(consumer, &task.own_env, &mut pending);
        if !pulls.is_empty() {
            task_pulls.push((task.clone(), pulls));
        }
    }
    let mut service_pulls = Vec::new();
    if let Some(services) = instance.json.get("services").and_then(Value::as_object) {
        for (name, service) in services {
            let own: Vec<String> = service
                .get("env")
                .and_then(Value::as_object)
                .map_or_default(|env| env.keys().cloned().collect());
            let consumer = Consumer {
                kind: ConsumerKind::Service,
                name: name.clone(),
            };
            let pulls = decide(consumer, &own, &mut pending);
            if !pulls.is_empty() {
                service_pulls.push((name.clone(), pulls));
            }
        }
    }
    let mut exec_pulls = Vec::new();
    for command in legacy.exec_commands() {
        let consumer = Consumer {
            kind: ConsumerKind::Exec,
            name: command.clone(),
        };
        let pulls = decide(consumer, &[], &mut pending);
        if !pulls.is_empty() {
            exec_pulls.push((command, pulls));
        }
    }
    let any_exec = scope.delivery(&Consumer {
        kind: ConsumerKind::Exec,
        name: String::new(),
    });
    let shell = decide(
        Consumer {
            kind: ConsumerKind::Shell,
            name: String::new(),
        },
        &[],
        &mut pending,
    );
    let infrastructure = if instance.json.get("infrastructure").is_some() {
        decide(
            Consumer {
                kind: ConsumerKind::Infrastructure,
                name: String::new(),
            },
            &[],
            &mut pending,
        )
    } else {
        Vec::new()
    };
    for (label, message) in pending {
        note(&label, message);
    }
    if !any_exec.pulls.is_empty() {
        note(
            "exec",
            format!(
                "`cuenv exec -- COMMAND` no longer receives {} variable(s) it used to get: {}. Commands are named in `exec` now; add `exec: <command>: env: {{NAME: vars.NAME}}` for each command that needs them",
                any_exec.pulls.len(),
                any_exec.pulls.join(", ")
            ),
        );
    }
    plan.tasks = task_pulls;
    plan.services = service_pulls;
    plan.exec = exec_pulls;
    plan.shell = shell;
    plan.infrastructure = infrastructure;
    plan
}

fn describe(consumer: &Consumer) -> String {
    match consumer.kind {
        ConsumerKind::Task => format!("task {}", consumer.name),
        ConsumerKind::Service => format!("service {}", consumer.name),
        ConsumerKind::Exec => format!("exec {}", consumer.name),
        ConsumerKind::Shell => "shell".to_string(),
        ConsumerKind::Infrastructure => "infrastructure".to_string(),
    }
}

/// The text to insert at the anchor.
pub(super) fn insertion(plan: &Plan, environments: &[String], anchor: &Anchor) -> String {
    let indent = &anchor.indent;
    // A set that two or more consumers pull is written once.
    let mut counts: BTreeMap<&Pulls, usize> = BTreeMap::new();
    let all = plan
        .tasks
        .iter()
        .map(|(_, pulls)| pulls)
        .chain(plan.services.iter().map(|(_, pulls)| pulls))
        .chain(plan.exec.iter().map(|(_, pulls)| pulls))
        .chain((!plan.shell.is_empty()).then_some(&plan.shell))
        .chain((!plan.infrastructure.is_empty()).then_some(&plan.infrastructure));
    for pulls in all {
        *counts.entry(pulls).or_default() += 1;
    }
    let mut shared = render::Shared::new();
    let mut lets: Vec<(String, Pulls)> = Vec::new();
    for (pulls, count) in counts {
        if count >= 2 && pulls.len() >= 2 {
            let name = format!("_pulls{}", lets.len() + 1);
            lets.push((name.clone(), pulls.clone()));
            shared.insert(pulls.clone(), name);
        }
    }
    let mut blocks: Vec<String> = Vec::new();
    if !environments.is_empty() {
        let names: Vec<String> = environments
            .iter()
            .map(|name| format!("{}: {{}}", render::label(name)))
            .collect();
        blocks.push(format!("environments: {{{}}}", names.join(", ")));
    }
    for (name, pulls) in &lets {
        blocks.push(render::let_block(name, pulls, indent));
    }
    let style = render::BlockStyle {
        shared: &shared,
        indent,
    };
    if !plan.tasks.is_empty() {
        let refs: Vec<(&TaskInfo, Pulls)> = plan
            .tasks
            .iter()
            .map(|(task, pulls)| (task, pulls.clone()))
            .collect();
        blocks.push(render::tasks_block(&refs, &style));
    }
    if !plan.services.is_empty() {
        blocks.push(render::named_block(&style, "services", &plan.services));
    }
    if !plan.exec.is_empty() {
        blocks.push(render::named_block(&style, "exec", &plan.exec));
    }
    if !plan.shell.is_empty() {
        blocks.push(render::env_block(&style, "shell", &plan.shell));
    }
    if !plan.infrastructure.is_empty() {
        blocks.push(render::env_block(
            &style,
            "infrastructure",
            &plan.infrastructure,
        ));
    }
    if blocks.is_empty() {
        return String::new();
    }
    let mut text = String::new();
    if anchor.break_first {
        text.push('\n');
    }
    text.push('\n');
    let _ = writeln!(
        text,
        "{indent}// Written by `cuenv migrate env`: what the old `env` delivered, now pulled by name."
    );
    for block in blocks {
        text.push_str(indent);
        text.push_str(&block);
        text.push('\n');
    }
    text
}
