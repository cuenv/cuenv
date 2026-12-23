//! The CUE text the rewrite writes: `vars`, `environments` and the pulls.

use super::legacy::{Arm, Context, Segment, TaskInfo};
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
            Some(Context::When(_)) => Ok(Some(name.clone())),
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

/// Whether the arm is a context cell limited to an environment, which a
/// scoped value cannot express.
pub(super) fn is_context_cell(arm: &Arm, contexts: &BTreeMap<String, Context>) -> bool {
    matches!(
        arm,
        Arm::Context { name, environment: Some(_) }
            if matches!(contexts.get(name), Some(Context::When(_)))
    )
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
                let key = match (render.infra.get(name), arm) {
                    (Some(InfraPlan::Context(context)), Arm::Base) => Ok(Some(context.clone())),
                    (Some(InfraPlan::Unsupported(message)), _) => Err(message.clone()),
                    _ => key_of(arm, render.contexts),
                };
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
                        if is_context_cell(arm, render.contexts) {
                            notes.push(Problem {
                                line: *line,
                                message: format!(
                                    "`{name}` was set only when both the context and the environment matched; it is now set whenever the context is active"
                                ),
                            });
                        }
                        if !order.contains(name) {
                            order.push(name.clone());
                        }
                        by_name.entry(name.clone()).or_default().push((key, leaf));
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

/// The `env` field of a consumer: the names written out, or the shared set.
fn env_field(pulls: &Pulls, shared: &Shared, depth: usize, lines: &mut Vec<String>) {
    let pad = "\t".repeat(depth);
    if let Some(name) = shared.get(pulls) {
        lines.push(format!("{pad}env: {name}"));
    } else {
        lines.push(format!("{pad}env: {{"));
        lines.extend(pull_lines(pulls, depth + 1));
        lines.push(format!("{pad}}}"));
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
pub(super) fn tasks_block(tasks: &[(&TaskInfo, Pulls)], shared: &Shared, indent: &str) -> String {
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
    let mut lines = vec!["tasks: {".to_string()];
    for (name, child) in &root.children {
        render_field(name, child, shared, 1, &mut lines);
    }
    lines.push("}".to_string());
    lines.join(&format!("\n{indent}"))
}

fn render_field(name: &str, node: &Node, shared: &Shared, depth: usize, lines: &mut Vec<String>) {
    let pad = "\t".repeat(depth);
    if node.list_len.is_some() {
        lines.push(format!("{pad}{}: [", label(name)));
        render_items(node, shared, depth + 1, lines);
        lines.push(format!("{pad}]"));
    } else if node.children.is_empty() && !node.env.is_empty() {
        // A task with nothing below it: `name: env: ...`.
        if let Some(set) = shared.get(&node.env) {
            lines.push(format!("{pad}{}: env: {set}", label(name)));
        } else {
            lines.push(format!("{pad}{}: env: {{", label(name)));
            lines.extend(pull_lines(&node.env, depth + 1));
            lines.push(format!("{pad}}}"));
        }
    } else {
        lines.push(format!("{pad}{}: {{", label(name)));
        render_body(node, shared, depth + 1, lines);
        lines.push(format!("{pad}}}"));
    }
}

fn render_items(node: &Node, shared: &Shared, depth: usize, lines: &mut Vec<String>) {
    let pad = "\t".repeat(depth);
    for index in 0..node.list_len.unwrap_or(0) {
        match node.items.get(&index) {
            Some(item) if item.list_len.is_some() => {
                lines.push(format!("{pad}["));
                render_items(item, shared, depth + 1, lines);
                lines.push(format!("{pad}],"));
            }
            Some(item) => {
                lines.push(format!("{pad}{{"));
                render_body(item, shared, depth + 1, lines);
                lines.push(format!("{pad}}},"));
            }
            None => lines.push(format!("{pad}_,")),
        }
    }
}

fn render_body(node: &Node, shared: &Shared, depth: usize, lines: &mut Vec<String>) {
    if !node.env.is_empty() {
        env_field(&node.env, shared, depth, lines);
    }
    for (name, child) in &node.children {
        render_field(name, child, shared, depth, lines);
    }
}

/// `NAME: vars.NAME` for each name.
pub(super) fn pull_lines(names: &[String], depth: usize) -> Vec<String> {
    let pad = "\t".repeat(depth);
    names
        .iter()
        .map(|name| {
            let reference = format!("vars.{}", label(name));
            format!("{pad}{}: {reference}", label(name))
        })
        .collect()
}

/// A top-level declaration of one consumer kind: `shell: env: {...}` or
/// `infrastructure: env: {...}`.
pub(super) fn env_block(prefix: &str, names: &Pulls, shared: &Shared, indent: &str) -> String {
    let mut lines = vec![format!("{prefix}: {{")];
    env_field(names, shared, 1, &mut lines);
    lines.push("}".to_string());
    lines.join(&format!("\n{indent}"))
}

/// `services: {a: env: {...}}` or `exec: {"cmd": env: {...}}`.
pub(super) fn named_block(
    prefix: &str,
    entries: &[(String, Pulls)],
    shared: &Shared,
    indent: &str,
) -> String {
    let mut lines = vec![format!("{prefix}: {{")];
    for (name, pulls) in entries {
        lines.push(format!("\t{}: {{", label(name)));
        env_field(pulls, shared, 2, &mut lines);
        lines.push("\t}".to_string());
    }
    lines.push("}".to_string());
    lines.join(&format!("\n{indent}"))
}

#[cfg(test)]
#[path = "render_tests.rs"]
mod tests;
