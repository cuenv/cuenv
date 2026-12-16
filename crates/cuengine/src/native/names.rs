//! Names for the tasks that sit in sequences.
//!
//! A task derives its name from the label it is stored under. A sequence has
//! no labels for its items (CUE has no aliases on list elements yet), so the
//! name of an item that is a task is filled in after evaluation: a second
//! evaluation unifies each such item with its position, such as
//! `release-check[0]`, as the hidden `_name` field the schema package
//! declares.

use std::collections::HashSet;

use rscue_core::{ValueKind, ValueView, ValueViewExt};

use super::paths::{Lookup, lookup, parse_path};

/// The package that declares the hidden `_name` field of a task.
pub(crate) const SCHEMA_PACKAGE: &str = "github.com/cuenv/cuenv/schema";

/// Fields of a task group that hold no tasks.
const GROUP_FIELDS: [&str; 4] = ["type", "dependsOn", "maxConcurrency", "description"];

/// Where names are filled in: the structure above each item to name.
enum Fill {
    /// A task item: gets this name.
    Name(String),
    /// Fields with something to fill below them.
    Struct(Vec<(String, Fill)>),
    /// A list of as many elements as the evaluated one.
    List(Vec<Option<Fill>>),
}

/// The CUE that names the sequence items of the task graph below `field` of
/// `value`, or `None` when no sequence holds a task.
pub(crate) fn name_overlay(value: &dyn ValueView, field: &str) -> Option<String> {
    let path = parse_path(&quote(field)).ok()?;
    let Lookup::Found(tasks) = lookup(value, &path) else {
        return None;
    };
    let mut seen = HashSet::new();
    let fill = walk(tasks, "", &mut seen)?;
    let mut source = String::new();
    source.push_str(&quote(field));
    source.push_str(": ");
    render(&fill, &mut source);
    source.push('\n');
    Some(source)
}

fn walk(node: &dyn ValueView, prefix: &str, seen: &mut HashSet<usize>) -> Option<Fill> {
    let node = node.default_view().unwrap_or(node);
    match node.kind() {
        ValueKind::Struct => {
            if is_task(node) {
                // A task that appears under more than one name keeps the
                // name it was given the first time.
                let first = seen.insert(identity(node));
                return (first && prefix.contains('[')).then(|| Fill::Name(prefix.to_owned()));
            }
            let group = is_group(node);
            let children: Vec<(String, Fill)> = node
                .iter_fields()
                .filter(|(info, _)| info.is_exported_data())
                .filter(|(info, _)| !group || !GROUP_FIELDS.contains(&info.label.as_str()))
                .filter_map(|(info, child)| {
                    let child_prefix = if prefix.is_empty() {
                        info.label.clone()
                    } else {
                        format!("{prefix}.{}", info.label)
                    };
                    walk(child, &child_prefix, seen).map(|fill| (info.label, fill))
                })
                .collect();
            (!children.is_empty()).then_some(Fill::Struct(children))
        }
        ValueKind::List => {
            let items: Vec<Option<Fill>> = node
                .iter_list()
                .enumerate()
                .map(|(index, child)| walk(child, &format!("{prefix}[{index}]"), seen))
                .collect();
            items
                .iter()
                .any(Option::is_some)
                .then_some(Fill::List(items))
        }
        _ => None,
    }
}

/// Whether `node` looks like a task: it has a `command` or `script` field.
fn is_task(node: &dyn ValueView) -> bool {
    ["command", "script"].iter().any(|label| {
        parse_path(label).is_ok_and(|path| match lookup(node, &path) {
            Lookup::Found(field) => field.kind() != ValueKind::Bottom,
            Lookup::Absent => false,
        })
    })
}

/// Whether `node` is a task group: its `type` is `"group"`.
fn is_group(node: &dyn ValueView) -> bool {
    parse_path("type").is_ok_and(|path| match lookup(node, &path) {
        Lookup::Found(field) => field.as_str() == Some("group"),
        Lookup::Absent => false,
    })
}

fn identity(value: &dyn ValueView) -> usize {
    std::ptr::from_ref::<dyn ValueView>(value).cast::<()>() as usize
}

fn quote(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_owned())
}

fn render(fill: &Fill, output: &mut String) {
    match fill {
        Fill::Name(name) => {
            output.push_str("{_name: ");
            output.push_str(&quote(name));
            output.push('}');
        }
        Fill::Struct(children) => {
            output.push('{');
            for (index, (label, child)) in children.iter().enumerate() {
                if index > 0 {
                    output.push_str(", ");
                }
                output.push_str(&quote(label));
                output.push_str(": ");
                render(child, output);
            }
            output.push('}');
        }
        Fill::List(items) => {
            output.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    output.push_str(", ");
                }
                match item {
                    Some(child) => render(child, output),
                    None => output.push('_'),
                }
            }
            output.push(']');
        }
    }
}
