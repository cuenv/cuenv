//! Dependencies between the children of one group.
//!
//! A group runs its children together, except that a child which depends on
//! a sibling, through `dependsOn`, waits for it. The graph a dry run prints
//! has those edges, and the run must honour the same ones.

use super::{TaskGroup, TaskNode};
use std::collections::{BTreeSet, HashMap};

/// For each child of `group`, the names of the siblings it waits for.
///
/// A child waits for a sibling when it, or anything inside it, depends on the
/// sibling or on a task inside the sibling. `prefix` is the group's own name.
pub fn sibling_dependencies(prefix: &str, group: &TaskGroup) -> HashMap<String, BTreeSet<String>> {
    group
        .children
        .iter()
        .map(|(name, node)| {
            let mut named = Vec::new();
            dependency_names(node, &mut named);
            let siblings = named
                .iter()
                .filter_map(|dependency| {
                    group
                        .children
                        .keys()
                        .find(|sibling| is_inside(dependency, &format!("{prefix}.{sibling}")))
                })
                .filter(|sibling| *sibling != name)
                .cloned()
                .collect();
            (name.clone(), siblings)
        })
        .collect()
}

/// Whether `name` is `task` or something inside it: a child of a group
/// (`task.child`) or a step of a sequence (`task[0]`).
fn is_inside(name: &str, task: &str) -> bool {
    name.strip_prefix(task)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['.', '[']))
}

/// Every `dependsOn` name of `node` and of what it holds.
fn dependency_names<'node>(node: &'node TaskNode, names: &mut Vec<&'node str>) {
    match node {
        TaskNode::Task(task) => names.extend(task.dependency_names()),
        TaskNode::Group(group) => {
            names.extend(
                group
                    .depends_on
                    .iter()
                    .map(|dependency| dependency.task_name()),
            );
            for child in group.children.values() {
                dependency_names(child, names);
            }
        }
        TaskNode::Sequence(steps) => {
            for step in steps {
                dependency_names(step, names);
            }
        }
    }
}
