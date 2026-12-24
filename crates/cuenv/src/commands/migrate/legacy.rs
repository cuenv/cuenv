//! The 0.x project `env`, read from the evaluated project.
//!
//! The command reads the exported JSON of a project and not the manifest
//! types, so it keeps working after the old forms leave them. What it needs
//! from the old `env` is who received each variable: that decides which pulls
//! the rewritten project has to write for it to deliver the same variables.

use regex::Regex;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Where a value of the old `env` sits.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Arm {
    /// `env.NAME`.
    Base,
    /// `env.environment.E.NAME`.
    Environment(String),
    /// `env.context.C.NAME`, or `env.context.C.environment.E.NAME`.
    Context {
        /// The context.
        name: String,
        /// The environment the cell is limited to.
        environment: Option<String>,
    },
}

/// Who a policy lets receive a variable.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Access {
    restricted: bool,
    tasks: Vec<String>,
    exec: Vec<String>,
    infrastructure: Vec<String>,
}

impl Access {
    /// Whether no policy limits who receives the variable.
    fn is_open(&self) -> bool {
        !self.restricted
    }

    fn from_policies(policies: Option<&Value>) -> Self {
        let Some(list) = policies.and_then(Value::as_array).filter(|l| !l.is_empty()) else {
            return Self::default();
        };
        let mut access = Self {
            restricted: true,
            ..Self::default()
        };
        let strings = |policy: &Value, key: &str| -> Vec<String> {
            policy
                .get(key)
                .and_then(Value::as_array)
                .map_or_default(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_string))
                        .collect()
                })
        };
        for policy in list {
            access.tasks.extend(strings(policy, "allowTasks"));
            access.exec.extend(strings(policy, "allowExec"));
            access
                .infrastructure
                .extend(strings(policy, "allowInfrastructure"));
        }
        access
    }

    /// Whether the variable reaches `consumer`.
    fn allows(&self, consumer: &Consumer) -> bool {
        if !self.restricted {
            return true;
        }
        match consumer.kind {
            ConsumerKind::Task => self
                .tasks
                .iter()
                .any(|listed| names_task(listed, &consumer.name)),
            ConsumerKind::Exec => self.exec.contains(&consumer.name),
            ConsumerKind::Infrastructure => !self.infrastructure.is_empty(),
            // A policy names no service and not the shell.
            ConsumerKind::Service | ConsumerKind::Shell => false,
        }
    }

    /// Whether the variable reaches the infrastructure action.
    pub(super) fn allows_action(&self, action: &str) -> bool {
        !self.restricted || self.infrastructure.iter().any(|listed| listed == action)
    }

    /// The actions, when the variable reaches only the infrastructure engine
    /// and only for these.
    fn infrastructure_only(&self) -> Option<Vec<String>> {
        if !self.restricted
            || !self.tasks.is_empty()
            || !self.exec.is_empty()
            || self.infrastructure.is_empty()
        {
            return None;
        }
        let mut actions = self.infrastructure.clone();
        actions.sort();
        actions.dedup();
        Some(actions)
    }

    /// Whether the variable is limited to some infrastructure actions rather
    /// than all of them.
    pub(super) fn limits_infrastructure_actions(&self) -> bool {
        self.restricted
            && !self.infrastructure.is_empty()
            && self.infrastructure.len() < INFRASTRUCTURE_ACTIONS
    }
}

/// How many actions `allowInfrastructure` can name.
const INFRASTRUCTURE_ACTIONS: usize = 13;

/// Every infrastructure action `allowInfrastructure` can name.
pub(super) const ACTIONS: [&str; INFRASTRUCTURE_ACTIONS] = [
    "plan",
    "apply",
    "import",
    "destroy",
    "state-list",
    "state-remove",
    "state-recover",
    "state-adopt",
    "state-pull",
    "state-restore",
    "state-migrate",
    "state-rename",
    "unlock",
];

/// How a variable reaches the infrastructure engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum InfrastructureLimit {
    /// Every action receives it, or none does and no pull is written.
    Open,
    /// Only these actions receive it, and nothing else does.
    Only(Vec<String>),
    /// A limit that the new form cannot express; the reason.
    Unsupported(String),
}

/// Whether a name listed under `allowTasks` covers a task: the task itself,
/// or a group (`name.child`) or sequence (`name[0]`) it is part of.
fn names_task(listed: &str, task: &str) -> bool {
    task.strip_prefix(listed)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['.', '[']))
}

/// One variable of the old `env`, in one arm.
#[derive(Debug, Clone)]
pub(super) struct Entry {
    /// Where it sits.
    pub(super) arm: Arm,
    /// The variable.
    pub(super) name: String,
    /// The value, without the policies around it.
    pub(super) value: Value,
    /// Who may receive it.
    pub(super) access: Access,
}

/// The old project `env`.
#[derive(Debug, Clone, Default)]
pub(super) struct LegacyEnv {
    /// Every value, in every arm.
    pub(super) entries: Vec<Entry>,
}

impl LegacyEnv {
    /// Read the exported `env` of a project.
    ///
    /// # Errors
    ///
    /// Returns a message when `env` has a shape the old schema never had.
    pub(super) fn parse(env: &Value) -> Result<Self, String> {
        let object = env
            .as_object()
            .ok_or_else(|| "`env` is not a struct".to_string())?;
        let mut entries = Vec::new();
        for (key, value) in object {
            match key.as_str() {
                "environment" => {
                    for (environment, names) in object_of(value, "env.environment")? {
                        for (name, value) in object_of(names, "env.environment")? {
                            entries.push(entry(
                                Arm::Environment(environment.clone()),
                                name.clone(),
                                value,
                            ));
                        }
                    }
                }
                "context" => {
                    for (context, body) in object_of(value, "env.context")? {
                        for (key, value) in object_of(body, "env.context")? {
                            if key == "environment" {
                                for (environment, names) in object_of(value, "env.context")? {
                                    for (name, value) in object_of(names, "env.context")? {
                                        entries.push(entry(
                                            Arm::Context {
                                                name: context.clone(),
                                                environment: Some(environment.clone()),
                                            },
                                            name.clone(),
                                            value,
                                        ));
                                    }
                                }
                            } else {
                                entries.push(entry(
                                    Arm::Context {
                                        name: context.clone(),
                                        environment: None,
                                    },
                                    key.clone(),
                                    value,
                                ));
                            }
                        }
                    }
                }
                name => entries.push(entry(Arm::Base, name.to_string(), value)),
            }
        }
        Ok(Self { entries })
    }

    /// The entries of one variable.
    pub(super) fn arms<'env>(&'env self, name: &'env str) -> impl Iterator<Item = &'env Entry> {
        self.entries.iter().filter(move |entry| entry.name == name)
    }

    /// The variables a context that is active for every consumer but the
    /// infrastructure engine sets in some environments only, which a scoped
    /// value cannot say for a context. Each becomes a second variable that
    /// holds those environments, pulled by every other consumer under the
    /// first's name, while the infrastructure engine keeps the first.
    pub(super) fn splits(&self, contexts: &BTreeMap<String, Context>) -> BTreeMap<String, Split> {
        let taken: BTreeSet<String> = self.names().into_iter().collect();
        let mut found: BTreeMap<String, Split> = BTreeMap::new();
        for name in self.names() {
            if !matches!(self.infrastructure_limit(&name), InfrastructureLimit::Open) {
                continue;
            }
            let mut cells: BTreeSet<&str> = BTreeSet::new();
            let mut fits = true;
            for entry in self.arms(&name) {
                match &entry.arm {
                    Arm::Context {
                        name: context,
                        environment: Some(_),
                    } if entry.access.is_open()
                        && matches!(
                            contexts.get(context),
                            Some(Context::When(reach)) if reach.outside_infrastructure
                        ) =>
                    {
                        cells.insert(context);
                    }
                    Arm::Context {
                        name: context,
                        environment: None,
                    } if matches!(
                        contexts.get(context),
                        Some(Context::When(reach)) if reach.infrastructure.is_some()
                    ) => {}
                    _ => fits = false,
                }
            }
            let (true, Some(context)) = (fits, cells.iter().next()) else {
                continue;
            };
            if cells.len() != 1 {
                continue;
            }
            let base: String = format!("{name}_{context}")
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '_' {
                        c.to_ascii_uppercase()
                    } else {
                        '_'
                    }
                })
                .collect();
            let mut alias = base.clone();
            let mut count = 1;
            while taken.contains(&alias) || found.values().any(|split| split.alias == alias) {
                count += 1;
                alias = format!("{base}_{count}");
            }
            found.insert(
                name.clone(),
                Split {
                    context: (*context).to_string(),
                    alias,
                },
            );
        }
        found
    }

    /// How the infrastructure engine receives `name`.
    pub(super) fn infrastructure_limit(&self, name: &str) -> InfrastructureLimit {
        let arms: Vec<&Entry> = self.arms(name).collect();
        if !arms
            .iter()
            .any(|entry| entry.access.limits_infrastructure_actions())
        {
            return InfrastructureLimit::Open;
        }
        if arms.len() > 1 {
            return InfrastructureLimit::Unsupported(format!(
                "`{name}` is limited to some infrastructure actions and also has environment or context values; a scoped value cannot hold both"
            ));
        }
        match arms[0].access.infrastructure_only() {
            Some(actions) => InfrastructureLimit::Only(actions),
            None => InfrastructureLimit::Unsupported(format!(
                "`{name}` is limited to some infrastructure actions and also allowed to tasks or `cuenv exec` commands; a scoped value cannot keep both limits"
            )),
        }
    }

    /// Every command a policy names under `allowExec`, sorted.
    pub(super) fn exec_commands(&self) -> Vec<String> {
        let mut commands: Vec<String> = self
            .entries
            .iter()
            .flat_map(|entry| entry.access.exec.iter().cloned())
            .collect();
        commands.sort();
        commands.dedup();
        commands
    }

    /// Every variable name, sorted.
    pub(super) fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.entries.iter().map(|e| e.name.clone()).collect();
        names.sort();
        names.dedup();
        names
    }

    /// Every environment the arms name.
    pub(super) fn environments(&self) -> Vec<String> {
        let mut found: Vec<String> = self
            .entries
            .iter()
            .filter_map(|entry| match &entry.arm {
                Arm::Environment(environment)
                | Arm::Context {
                    environment: Some(environment),
                    ..
                } => Some(environment.clone()),
                _ => None,
            })
            .collect();
        found.sort();
        found.dedup();
        found
    }
}

fn object_of<'value>(
    value: &'value Value,
    what: &str,
) -> Result<&'value serde_json::Map<String, Value>, String> {
    value
        .as_object()
        .ok_or_else(|| format!("`{what}` holds something that is not a struct"))
}

fn entry(arm: Arm, name: String, value: &Value) -> Entry {
    let policies_form = value.as_object().is_some_and(|fields| {
        (fields.contains_key("value") || fields.contains_key("policies"))
            && !fields.contains_key("resolver")
    });
    if policies_form {
        Entry {
            arm,
            name,
            value: value.get("value").cloned().unwrap_or(Value::Null),
            access: Access::from_policies(value.get("policies")),
        }
    } else {
        Entry {
            arm,
            name,
            value: value.clone(),
            access: Access::default(),
        }
    }
}

// =============================================================================
// Contexts
// =============================================================================

/// What a named context is.
#[derive(Debug, Clone)]
pub(super) enum Context {
    /// `schema.#When`: facts of the invocation. Kept in the new schema.
    When(WhenReach),
    /// `schema.#TaskFilter`: matches tasks by name. Gone in the new schema; a
    /// task the filter matches pulls what the context set.
    TaskFilter(TaskFilter),
}

/// The consumers a `#When` context can be active for.
#[derive(Debug, Clone)]
pub(super) struct WhenReach {
    kinds: Vec<ConsumerKind>,
    /// The `infrastructure` pattern, when it is the only fact the context
    /// reads besides `consumer`; then the context is active exactly for the
    /// infrastructure actions it matches.
    infrastructure: Option<String>,
    /// The only fact is `infrastructure: null`: the context is active for
    /// every consumer except the infrastructure engine.
    outside_infrastructure: bool,
}

/// A variable that is split in two; see `LegacyEnv::splits`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Split {
    /// The context whose environments move to the second variable.
    pub(super) context: String,
    /// The second variable.
    pub(super) alias: String,
}

/// What a consumer is checked under: the selected environment, for the
/// infrastructure engine the action, and a `#When` context taken as active.
#[derive(Clone, Copy, Default)]
pub(super) struct Selection<'a> {
    pub(super) environment: Option<&'a str>,
    pub(super) action: Option<&'a str>,
    pub(super) context: Option<&'a str>,
    /// The contexts that are active whatever else is selected.
    pub(super) always: &'a [String],
}

impl WhenReach {
    /// Whether the context can be active for a consumer.
    fn reaches(&self, kind: ConsumerKind) -> bool {
        self.kinds.contains(&kind) && kind != ConsumerKind::Service
    }

    /// Whether the context is active for every consumer that is not the
    /// infrastructure engine, whatever else is selected.
    fn always_outside_infrastructure(&self, kind: ConsumerKind) -> bool {
        self.outside_infrastructure && self.reaches(kind) && kind != ConsumerKind::Infrastructure
    }

    /// Whether the context is active for an infrastructure action.
    fn active_for_action(&self, action: &str) -> bool {
        self.infrastructure
            .as_deref()
            .is_some_and(|pattern| matches_whole(pattern, action))
    }
}

/// A `#TaskFilter`.
#[derive(Debug, Clone)]
pub(super) struct TaskFilter {
    /// The task name, a pattern that must match all of it.
    pub(super) name: Option<String>,
    /// The program, a pattern that must match all of it.
    pub(super) command: Option<String>,
    /// Patterns, each of which must match one label.
    pub(super) labels: Vec<String>,
}

/// The `contexts` of a project, by name.
pub(super) fn parse_contexts(contexts: Option<&Value>) -> BTreeMap<String, Context> {
    let mut found = BTreeMap::new();
    let Some(object) = contexts.and_then(Value::as_object) else {
        return found;
    };
    for (name, body) in object {
        let Some(fields) = body.as_object() else {
            continue;
        };
        let filter_keys = ["name", "command", "labels"];
        let is_filter =
            !fields.is_empty() && fields.keys().all(|k| filter_keys.contains(&k.as_str()));
        if is_filter {
            found.insert(
                name.clone(),
                Context::TaskFilter(TaskFilter {
                    name: fields
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    command: fields
                        .get("command")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    labels: fields
                        .get("labels")
                        .and_then(Value::as_array)
                        .map_or_default(|l| {
                            l.iter()
                                .filter_map(|v| v.as_str().map(str::to_string))
                                .collect()
                        }),
                }),
            );
        } else {
            found.insert(name.clone(), Context::When(when_reach(fields)));
        }
    }
    found
}

fn when_reach(fields: &serde_json::Map<String, Value>) -> WhenReach {
    use ConsumerKind::{Exec, Infrastructure, Service, Shell, Task};
    let mut kinds = vec![Task, Service, Exec, Shell, Infrastructure];
    if let Some(kind) = fields.get("consumer").and_then(Value::as_str) {
        kinds.retain(|candidate| match kind {
            "task" => *candidate == Task,
            "exec" => *candidate == Exec,
            "shell" => *candidate == Shell,
            "infrastructure" => *candidate == Infrastructure,
            _ => true,
        });
    }
    match fields.get("exec") {
        Some(Value::String(_)) => kinds.retain(|k| *k == Exec),
        Some(Value::Null) => kinds.retain(|k| *k != Exec),
        _ => {}
    }
    match fields.get("infrastructure") {
        Some(Value::String(_)) => kinds.retain(|k| *k == Infrastructure),
        Some(Value::Null) => kinds.retain(|k| *k != Infrastructure),
        _ => {}
    }
    let only_infrastructure = fields
        .keys()
        .all(|key| key == "infrastructure" || key == "consumer");
    let infrastructure = fields
        .get("infrastructure")
        .and_then(Value::as_str)
        .filter(|_| only_infrastructure)
        .map(str::to_string);
    let outside_infrastructure =
        fields.len() == 1 && matches!(fields.get("infrastructure"), Some(Value::Null));
    WhenReach {
        kinds,
        infrastructure,
        outside_infrastructure,
    }
}

// =============================================================================
// Consumers
// =============================================================================

/// What receives variables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum ConsumerKind {
    /// A task, by its full name.
    Task,
    /// A service.
    Service,
    /// A command of `cuenv exec`.
    Exec,
    /// The shell.
    Shell,
    /// The infrastructure engine.
    Infrastructure,
}

/// One consumer.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct Consumer {
    /// What it is.
    pub(super) kind: ConsumerKind,
    /// Its name; empty for the shell and infrastructure.
    pub(super) name: String,
}

/// One step of the way to a task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Segment {
    /// A field of a struct or group.
    Key(String),
    /// An item of a sequence, which has `len` items.
    Index {
        /// The item.
        index: usize,
        /// How many items the sequence has.
        len: usize,
    },
}

/// A task of the project.
#[derive(Debug, Clone)]
pub(super) struct TaskInfo {
    /// Where the task is under `tasks`.
    pub(super) path: Vec<Segment>,
    /// The full name: `build`, `deploy.staging` for a group child,
    /// `release[0]` for a sequence item.
    pub(super) name: String,
    /// The program the task runs.
    pub(super) command: Option<String>,
    /// The arguments it passes to the program, as exported.
    pub(super) args: Value,
    /// The task's labels.
    pub(super) labels: Vec<String>,
    /// The names its own `env` sets.
    pub(super) own_env: Vec<String>,
    /// Its own `env`, as exported.
    pub(super) env: serde_json::Map<String, Value>,
}

/// Every task of the project, as the graph names them.
pub(super) fn leaf_tasks(tasks: Option<&Value>) -> Vec<TaskInfo> {
    let mut collector = TaskCollector { found: Vec::new() };
    if let Some(object) = tasks.and_then(Value::as_object) {
        for (name, node) in object {
            collector.collect(name, &[Segment::Key(name.clone())], node);
        }
    }
    let mut found = collector.found;
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found
}

/// A task written inline in a pipeline (`ci.pipelines.<p>.tasks`), which is a
/// copy of the task and does not see what the project's own tasks pull.
#[derive(Debug, Clone)]
pub(super) struct InlineTask {
    /// The environment the pipeline selects.
    pub(super) environment: Option<String>,
    /// Where it is in the exported project, as a JSON pointer.
    pub(super) pointer: String,
    /// What the task is, for the scope to match contexts against.
    pub(super) info: TaskInfo,
}

/// The tasks written inline in the pipelines of an exported project: entries
/// of `ci.pipelines.<p>.tasks` that are task structs and not references to a
/// task of the project.
pub(super) fn inline_pipeline_tasks(project: &Value) -> Vec<InlineTask> {
    let mut found = Vec::new();
    let Some(pipelines) = project.pointer("/ci/pipelines").and_then(Value::as_object) else {
        return found;
    };
    for (pipeline, body) in pipelines {
        let environment = body
            .get("environment")
            .and_then(Value::as_str)
            .map(str::to_string);
        let Some(entries) = body.get("tasks").and_then(Value::as_array) else {
            continue;
        };
        for (index, node) in entries.iter().enumerate() {
            let Some(fields) = node.as_object() else {
                continue;
            };
            let referenced = fields
                .get("cuenvRef")
                .and_then(|reference| reference.get("name"))
                .and_then(Value::as_str)
                .is_some_and(|name| !name.is_empty());
            if referenced || fields.get("type").and_then(Value::as_str) == Some("group") {
                continue;
            }
            let label = format!("ci.pipelines.{pipeline}.tasks[{index}]");
            let mut collector = TaskCollector { found: Vec::new() };
            collector.collect(&label, &[], node);
            if let Some(info) = collector.found.pop() {
                found.push(InlineTask {
                    environment: environment.clone(),
                    pointer: format!("/ci/pipelines/{pipeline}/tasks/{index}"),
                    info,
                });
            }
        }
    }
    found
}

/// Walks the exported tasks and collects the leaves.
struct TaskCollector {
    found: Vec<TaskInfo>,
}

impl TaskCollector {
    fn collect(&mut self, name: &str, path: &[Segment], node: &Value) {
        match node {
            Value::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    let mut next = path.to_vec();
                    next.push(Segment::Index {
                        index,
                        len: items.len(),
                    });
                    self.collect(&format!("{name}[{index}]"), &next, item);
                }
            }
            Value::Object(fields)
                if fields.get("type").and_then(Value::as_str) == Some("group") =>
            {
                for (child, value) in fields {
                    if matches!(value, Value::Object(_) | Value::Array(_))
                        && child != "cuenvRef"
                        && child != "dependsOn"
                    {
                        let mut next = path.to_vec();
                        next.push(Segment::Key(child.clone()));
                        self.collect(&format!("{name}.{child}"), &next, value);
                    }
                }
            }
            Value::Object(fields) => self.found.push(TaskInfo {
                path: path.to_vec(),
                name: name.to_string(),
                command: fields
                    .get("command")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                args: fields.get("args").cloned().unwrap_or(Value::Null),
                labels: fields
                    .get("labels")
                    .and_then(Value::as_array)
                    .map_or_default(|l| {
                        l.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect()
                    }),
                own_env: fields
                    .get("env")
                    .and_then(Value::as_object)
                    .map_or_default(|env| env.keys().cloned().collect()),
                env: fields
                    .get("env")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default(),
            }),
            _ => {}
        }
    }
}

fn matches_whole(pattern: &str, value: &str) -> bool {
    Regex::new(&format!("^(?:{pattern})$")).is_ok_and(|regex| regex.is_match(value))
}

impl TaskFilter {
    fn matches(&self, task: &TaskInfo) -> bool {
        self.name
            .as_deref()
            .is_none_or(|pattern| matches_whole(pattern, &task.name))
            && self.command.as_deref().is_none_or(|pattern| {
                task.command
                    .as_deref()
                    .is_some_and(|command| matches_whole(pattern, command))
            })
            && self.labels.iter().all(|pattern| {
                task.labels
                    .iter()
                    .any(|label| matches_whole(pattern, label))
            })
    }
}

/// What the old `env` delivered to one consumer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Delivery {
    /// The variables it received and now has to pull.
    pub(super) pulls: Vec<String>,
    /// What the rewrite cannot keep exactly, for the report.
    pub(super) notes: Vec<String>,
}

/// The project a delivery is computed for.
pub(super) struct Scope<'project> {
    /// The old `env`.
    pub(super) env: &'project LegacyEnv,
    /// The named contexts.
    pub(super) contexts: &'project BTreeMap<String, Context>,
    /// The tasks, to match a `#TaskFilter` against.
    pub(super) tasks: &'project [TaskInfo],
}

impl Scope<'_> {
    /// What the old `env` delivered to `consumer`, as the pulls that keep it.
    pub(super) fn delivery(&self, consumer: &Consumer) -> Delivery {
        let task = (consumer.kind == ConsumerKind::Task)
            .then(|| self.tasks.iter().find(|t| t.name == consumer.name))
            .flatten();
        let mut delivery = Delivery::default();
        for name in self.env.names() {
            let mut applies = false;
            let mut denied = false;
            for entry in self.env.arms(&name) {
                if !self.arm_applies(entry, consumer, task) {
                    continue;
                }
                applies = true;
                if !entry.access.allows(consumer) {
                    denied = true;
                }
            }
            if !applies {
                continue;
            }
            if denied {
                if self.env.arms(&name).any(|entry| {
                    self.arm_applies(entry, consumer, task) && entry.access.allows(consumer)
                }) {
                    delivery.notes.push(format!(
                        "`{name}` is withheld from this consumer in some environments and delivered in others; it is not pulled"
                    ));
                }
                continue;
            }
            delivery.pulls.push(name);
        }
        delivery
    }

    /// What the old `env` delivered to `consumer` under `-e environment`, by
    /// name, and for one infrastructure action when `action` is given. A
    /// `#When` context is taken as inactive; a `#TaskFilter` context is
    /// active for the tasks it matches.
    pub(super) fn resolve(
        &self,
        consumer: &Consumer,
        selection: &Selection,
    ) -> BTreeMap<String, Value> {
        let Selection {
            environment,
            action,
            context: active,
            ..
        } = *selection;
        let task = (consumer.kind == ConsumerKind::Task)
            .then(|| self.tasks.iter().find(|t| t.name == consumer.name))
            .flatten();
        let mut found = BTreeMap::new();
        for name in self.env.names() {
            let mut winner: Option<(u8, &Entry)> = None;
            for entry in self.env.arms(&name) {
                let layer = match &entry.arm {
                    Arm::Base => Some(0),
                    Arm::Environment(e) if Some(e.as_str()) == environment => Some(1),
                    Arm::Environment(_) => None,
                    Arm::Context {
                        name: context,
                        environment: cell,
                    } => match (self.contexts.get(context), task) {
                        (Some(Context::TaskFilter(filter)), Some(task)) if filter.matches(task) => {
                            match cell {
                                None => Some(2),
                                Some(e) if Some(e.as_str()) == environment => Some(3),
                                Some(_) => None,
                            }
                        }
                        (Some(Context::When(reach)), _)
                            if action.is_some_and(|action| reach.active_for_action(action))
                                || reach.always_outside_infrastructure(consumer.kind)
                                || (active == Some(context.as_str())
                                    && reach.reaches(consumer.kind)) =>
                        {
                            match cell {
                                None => Some(2),
                                Some(e) if Some(e.as_str()) == environment => Some(3),
                                Some(_) => None,
                            }
                        }
                        _ => None,
                    },
                };
                if let Some(layer) = layer
                    && winner.is_none_or(|(best, _)| layer >= best)
                {
                    winner = Some((layer, entry));
                }
            }
            if let Some((_, entry)) = winner
                && entry.access.allows(consumer)
                && action.is_none_or(|action| entry.access.allows_action(action))
            {
                found.insert(name.clone(), entry.value.clone());
            }
        }
        found
    }

    /// The contexts that are active for every consumer of a kind.
    pub(super) fn always_active(&self, kind: ConsumerKind) -> Vec<String> {
        self.contexts
            .iter()
            .filter(|(_, context)| {
                matches!(context, Context::When(reach) if reach.always_outside_infrastructure(kind))
            })
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// The `#When` contexts that set a variable and can be active for a kind
    /// of consumer.
    pub(super) fn when_contexts(&self, kind: ConsumerKind) -> Vec<String> {
        let mut names = BTreeSet::new();
        // The action decides which contexts are active for the infrastructure
        // engine; it is not combined with others.
        if kind == ConsumerKind::Infrastructure {
            return Vec::new();
        }
        for name in self.env.names() {
            for entry in self.env.arms(&name) {
                if let Arm::Context { name: context, .. } = &entry.arm
                    && let Some(Context::When(reach)) = self.contexts.get(context)
                    && reach.reaches(kind)
                    && !reach.always_outside_infrastructure(kind)
                {
                    names.insert(context.clone());
                }
            }
        }
        names.into_iter().collect()
    }

    fn arm_applies(&self, entry: &Entry, consumer: &Consumer, task: Option<&TaskInfo>) -> bool {
        match &entry.arm {
            Arm::Base | Arm::Environment(_) => true,
            Arm::Context { name, .. } => match self.contexts.get(name) {
                Some(Context::When(reach)) => reach.reaches(consumer.kind),
                Some(Context::TaskFilter(filter)) => task.is_some_and(|task| filter.matches(task)),
                None => false,
            },
        }
    }
}

#[cfg(test)]
#[path = "legacy_tests.rs"]
mod tests;
