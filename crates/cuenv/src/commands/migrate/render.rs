//! The CUE text the rewrite writes: `vars`, `environments` and the pulls.

use super::legacy::{Arm, Context, Segment, Split, TaskInfo};
use super::source::{EnvDecl, Leaf, Problem};
use std::collections::{BTreeMap, BTreeSet};

/// A variable's arms: the key each is stored under, and the leaf.
type Arms<'leaf> = Vec<(Option<String>, &'leaf Leaf)>;

/// A label as CUE source: bare when it is an identifier, quoted otherwise.
pub(super) fn label(name: &str) -> String {
    let mut chars = name.chars();
    let bare = chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if bare {
        name.to_string()
    } else {
        format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

/// What the text of a declaration depends on.
pub(super) struct Render<'run> {
    /// The names the file imports the schema as.
    pub(super) schema: Option<&'run str>,
    /// The variables that are scoped values wherever they are declared.
    pub(super) scoped: &'run BTreeSet<String>,
    /// The contexts of the project.
    pub(super) contexts: &'run BTreeMap<String, Context>,
    /// What to do with a variable limited to infrastructure actions.
    pub(super) infra: &'run BTreeMap<String, InfraPlan>,
    /// The variables whose cells for a context that is active outside the
    /// infrastructure engine move to a second variable.
    pub(super) splits: &'run BTreeMap<String, Split>,
}

/// How a variable limited to some infrastructure actions is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum InfraPlan {
    /// A scoped value with only this context's key, so that it is delivered
    /// only while the context (the actions) is active.
    Context(String),
    /// It cannot be written; the reason.
    Unsupported(String),
}

/// The key of a `#Scoped` that holds an arm, or `None` for `default`.
fn key_of(arm: &Arm, contexts: &BTreeMap<String, Context>) -> Result<Option<String>, String> {
    match arm {
        Arm::Base => Ok(None),
        Arm::Environment(environment) => Ok(Some(environment.clone())),
        Arm::Context { name, environment } => match contexts.get(name) {
            Some(Context::When(_)) => match environment {
                None => Ok(Some(name.clone())),
                Some(environment) => Err(format!(
                    "`env.context.{name}.environment.{environment}` is set only while context `{name}` is active and environment `{environment}` is selected; `#When` has no `environment` fact, so a `{name}` key would set it in every environment. Decide by hand how it should be scoped"
                )),
            },
            Some(Context::TaskFilter(_)) => Ok(environment.clone()),
            None => Err(format!(
                "`env.context.{name}` names a context that `contexts` does not define"
            )),
        },
    }
}

/// Whether an arm makes its variable a scoped value.
pub(super) fn is_scoping(arm: &Arm, contexts: &BTreeMap<String, Context>) -> bool {
    key_of(arm, contexts).ok().flatten().is_some()
}

/// What replaces an `env` declaration.
pub(super) struct Rendered {
    /// The text, whose first line starts where the declaration did and whose
    /// other lines carry the declaration's own indentation.
    pub(super) text: String,
    /// Things the new form cannot keep exactly.
    pub(super) notes: Vec<Problem>,
    /// The contexts the scoped values use for infrastructure actions.
    pub(super) contexts: BTreeSet<String>,
}

/// The `vars` and `environments` declarations for one `env` declaration.
///
/// # Errors
///
/// Returns the problems that stop it being rewritten.
pub(super) fn vars_block(decl: &EnvDecl, render: &Render<'_>) -> Result<Rendered, Vec<Problem>> {
    let mut problems = decl.problems.clone();
    let mut notes = Vec::new();
    // name -> (key, value, comments, trailing); in order of first appearance.
    let mut order: Vec<String> = Vec::new();
    let mut by_name: BTreeMap<String, Arms<'_>> = BTreeMap::new();
    let mut environments: BTreeSet<String> = BTreeSet::new();
    let mut whole: Vec<String> = Vec::new();
    let mut used_contexts: BTreeSet<String> = BTreeSet::new();
    for leaf in &decl.leaves {
        match leaf {
            Leaf::Variable { arm, name, line, .. } => {
                let split = match (arm, render.splits.get(name)) {
                    (
                        Arm::Context {
                            name: context,
                            environment: Some(environment),
                        },
                        Some(split),
                    ) if *context == split.context => Some((environment, split)),
                    _ => None,
                };
                let key = match (render.infra.get(name), arm) {
                    _ if split.is_some() => Ok(split.map(|(environment, _)| environment.clone())),
                    (Some(InfraPlan::Context(context)), Arm::Base) => Ok(Some(context.clone())),
                    (Some(InfraPlan::Unsupported(message)), _) => Err(message.clone()),
                    _ => key_of(arm, render.contexts),
                };
                let target = split.map_or_else(|| name.clone(), |(_, split)| split.alias.clone());
                if let Some((environment, split)) = split {
                    notes.push(Problem {
                        line: *line,
                        message: format!(
                            "`{name}` set for context `{}` in environment `{environment}` is now `{}`, and every consumer except the infrastructure engine pulls it as `{name}: vars.{}`",
                            split.context, split.alias, split.alias
                        ),
                    });
                }
                match key {
                    Ok(key) => {
                        if let Some(InfraPlan::Context(context)) = render.infra.get(name) {
                            used_contexts.insert(context.clone());
                        }
                        if let Some(key) = &key
                            && matches!(arm, Arm::Environment(_)) {
                                environments.insert(key.clone());
                            }
                        if let Arm::Context { environment: Some(environment), .. } = arm {
                            environments.insert(environment.clone());
                        }
                        if !order.contains(&target) {
                            order.push(target.clone());
                        }
                        by_name.entry(target).or_default().push((key, leaf));
                    }
                    Err(message) => problems.push(Problem { line: *line, message }),
                }
            }
            Leaf::WholeContext { context, value, line } => match render.contexts.get(context) {
                Some(Context::TaskFilter(_)) => whole.push(value.clone()),
                _ => problems.push(Problem {
                    line: *line,
                    message: format!(
                        "`env.context.{context}` is set by a reference, which cannot be turned into scoped values; write its variables out"
                    ),
                }),
            },
        }
    }
    if !problems.is_empty() {
        return Err(problems);
    }

    let mut lines: Vec<String> = Vec::new();
    for comment in &decl.loose_comments {
        lines.push(comment.clone());
    }
    for value in &whole {
        lines.push(format!("vars: {value}"));
    }
    if !order.is_empty() {
        let mut body: Vec<String> = Vec::new();
        for name in &order {
            let arms = &by_name[name];
            let scoped = render.scoped.contains(name) || arms.iter().any(|(key, _)| key.is_some());
            if scoped {
                let Some(schema) = render.schema else {
                    return Err(vec![Problem {
                        line: decl.line,
                        message: "the file does not import the cuenv schema, so `schema.#Scoped` cannot be written here".to_string(),
                    }]);
                };
                if let Some(first) = arms.first()
                    && let Leaf::Variable { comments, .. } = first.1
                {
                    body.extend(comments.iter().cloned());
                }
                body.push(format!("{}: {schema}.#Scoped & {{", label(name)));
                for (key, leaf) in arms {
                    let Leaf::Variable {
                        value,
                        trailing,
                        comments,
                        ..
                    } = leaf
                    else {
                        continue;
                    };
                    if !std::ptr::eq(*leaf, arms[0].1) {
                        body.extend(comments.iter().map(|c| format!("\t{c}")));
                    }
                    let key = key.as_deref().map_or_else(|| "default".to_string(), label);
                    let comment = trailing.as_ref().map_or_default(|t| format!("  {t}"));
                    body.push(format!("\t{key}: {}{comment}", indent_tail(value, "\t")));
                }
                body.push("}".to_string());
            } else {
                for (_, leaf) in arms {
                    let Leaf::Variable {
                        value,
                        trailing,
                        comments,
                        ..
                    } = leaf
                    else {
                        continue;
                    };
                    body.extend(comments.iter().cloned());
                    let comment = trailing.as_ref().map_or_default(|t| format!("  {t}"));
                    body.push(format!("{}: {value}{comment}", label(name)));
                }
            }
        }
        lines.push("vars: {".to_string());
        lines.extend(body.into_iter().map(|line| format!("\t{line}")));
        lines.push("}".to_string());
    }
    if !environments.is_empty() {
        let names: Vec<String> = environments
            .iter()
            .map(|name| format!("{}: {{}}", label(name)))
            .collect();
        lines.push(format!("environments: {{{}}}", names.join(", ")));
    }
    if lines.is_empty() {
        lines.push("vars: {}".to_string());
    }
    Ok(Rendered {
        text: lines.join(&format!("\n{}", decl.indent)),
        notes,
        contexts: used_contexts,
    })
}

/// Keep the continuation lines of a multi-line value one tab deeper.
fn indent_tail(value: &str, by: &str) -> String {
    value.replace('\n', &format!("\n{by}"))
}

// =============================================================================
// Pulls
// =============================================================================

/// The pulls of one consumer.
pub(super) type Pulls = Vec<String>;

/// Pull sets several consumers share, each written once as a `let` binding
/// and named.
pub(super) type Shared = BTreeMap<Pulls, String>;

/// A tree of tasks that pull, for printing as nested CUE.
#[derive(Debug, Default, Clone)]
struct Node {
    env: Pulls,
    children: BTreeMap<String, Self>,
    items: BTreeMap<usize, Self>,
    list_len: Option<usize>,
}

/// Where a block is written: the shared sets it may name, and the indent of
/// the declaration that holds it.
pub(super) struct BlockStyle<'a> {
    pub(super) shared: &'a Shared,
    pub(super) indent: &'a str,
}

/// The lines of one block, printed with the shared sets in mind.
struct Writer<'a> {
    shared: &'a Shared,
    lines: Vec<String>,
}

impl<'a> Writer<'a> {
    fn new(shared: &'a Shared, first: String) -> Self {
        Self {
            shared,
            lines: vec![first],
        }
    }

    /// Close the block and join it with the declaration's indent.
    fn finish(mut self, indent: &str) -> String {
        self.lines.push("}".to_string());
        self.lines.join(&format!("\n{indent}"))
    }

    /// The `env` field of a consumer: the names written out, or the shared set.
    fn env_field(&mut self, pulls: &Pulls, depth: usize) {
        let pad = "\t".repeat(depth);
        if let Some(name) = self.shared.get(pulls) {
            self.lines.push(format!("{pad}env: {name}"));
        } else {
            self.lines.push(format!("{pad}env: {{"));
            self.lines.extend(pull_lines(pulls, depth + 1));
            self.lines.push(format!("{pad}}}"));
        }
    }

    fn field(&mut self, name: &str, node: &Node, depth: usize) {
        let pad = "\t".repeat(depth);
        if node.list_len.is_some() {
            self.lines.push(format!("{pad}{}: [", label(name)));
            self.items(node, depth + 1);
            self.lines.push(format!("{pad}]"));
        } else if node.children.is_empty() && !node.env.is_empty() {
            // A task with nothing below it: `name: env: ...`.
            if let Some(set) = self.shared.get(&node.env) {
                self.lines.push(format!("{pad}{}: env: {set}", label(name)));
            } else {
                self.lines.push(format!("{pad}{}: env: {{", label(name)));
                self.lines.extend(pull_lines(&node.env, depth + 1));
                self.lines.push(format!("{pad}}}"));
            }
        } else {
            self.lines.push(format!("{pad}{}: {{", label(name)));
            self.body(node, depth + 1);
            self.lines.push(format!("{pad}}}"));
        }
    }

    fn items(&mut self, node: &Node, depth: usize) {
        let pad = "\t".repeat(depth);
        for index in 0..node.list_len.unwrap_or(0) {
            match node.items.get(&index) {
                Some(item) if item.list_len.is_some() => {
                    self.lines.push(format!("{pad}["));
                    self.items(item, depth + 1);
                    self.lines.push(format!("{pad}],"));
                }
                Some(item) => {
                    self.lines.push(format!("{pad}{{"));
                    self.body(item, depth + 1);
                    self.lines.push(format!("{pad}}},"));
                }
                None => self.lines.push(format!("{pad}_,")),
            }
        }
    }

    fn body(&mut self, node: &Node, depth: usize) {
        if !node.env.is_empty() {
            self.env_field(&node.env, depth);
        }
        for (name, child) in &node.children {
            self.field(name, child, depth);
        }
    }
}

/// `let _pullsN = {...}` for a shared set.
pub(super) fn let_block(name: &str, pulls: &Pulls, indent: &str) -> String {
    let mut lines = vec![format!("let {name} = {{")];
    lines.extend(pull_lines(pulls, 1));
    lines.push("}".to_string());
    lines.join(&format!("\n{indent}"))
}

/// The `tasks` declaration that makes each task pull its variables.
pub(super) fn tasks_block(tasks: &[(&TaskInfo, Pulls)], style: &BlockStyle) -> String {
    let mut root = Node::default();
    for (task, pulls) in tasks {
        let mut node = &mut root;
        for segment in &task.path {
            node = match segment {
                Segment::Key(name) => node.children.entry(name.clone()).or_default(),
                Segment::Index { index, len } => {
                    node.list_len = Some(*len);
                    node.items.entry(*index).or_default()
                }
            };
        }
        node.env.clone_from(pulls);
    }
    let mut writer = Writer::new(style.shared, "tasks: {".to_string());
    for (name, child) in &root.children {
        writer.field(name, child, 1);
    }
    writer.finish(style.indent)
}

/// A pull of `name` from another variable: `NAME=SOURCE`.
pub(super) fn aliased(name: &str, source: &str) -> String {
    format!("{name}={source}")
}

/// The variable a pull names for the consumer.
pub(super) fn pulled_name(pull: &str) -> &str {
    pull.split_once('=').map_or(pull, |(name, _)| name)
}

/// `NAME: vars.NAME` for each name, and `NAME: vars.SOURCE` for an aliased one.
pub(super) fn pull_lines(names: &[String], depth: usize) -> Vec<String> {
    let pad = "\t".repeat(depth);
    names
        .iter()
        .map(|pull| {
            let (name, source) = pull.split_once('=').unwrap_or((pull, pull));
            format!("{pad}{}: vars.{}", label(name), label(source))
        })
        .collect()
}

/// A top-level declaration of one consumer kind: `shell: env: {...}` or
/// `infrastructure: env: {...}`.
pub(super) fn env_block(style: &BlockStyle, prefix: &str, names: &Pulls) -> String {
    let mut writer = Writer::new(style.shared, format!("{prefix}: {{"));
    writer.env_field(names, 1);
    writer.finish(style.indent)
}

/// `services: {a: env: {...}}` or `exec: {"cmd": env: {...}}`.
pub(super) fn named_block(style: &BlockStyle, prefix: &str, entries: &[(String, Pulls)]) -> String {
    let mut writer = Writer::new(style.shared, format!("{prefix}: {{"));
    for (name, pulls) in entries {
        writer.lines.push(format!("\t{}: {{", label(name)));
        writer.env_field(pulls, 2);
        writer.lines.push("\t}".to_string());
    }
    writer.finish(style.indent)
}

#[cfg(test)]
#[path = "render_tests.rs"]
mod tests;
