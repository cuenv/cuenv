//! Cleanup tasks: tasks that run after others have ended, whatever happened
//! to them.
//!
//! A task names its cleanups with [`TaskNodeData::cleanup_names`]. A cleanup
//! is a node of the graph with no edges: it is not a dependency of anything,
//! and [`TaskGraph::parallel_groups`] leaves it out. [`TaskGraph::cleanup_plan`]
//! says when each one is due, and the walker runs it then.

use super::TaskGraph;
use crate::{Error, Result, TaskNodeData};
use petgraph::Direction::{Incoming, Outgoing};
use petgraph::graph::NodeIndex;
use std::collections::{BTreeSet, HashMap, HashSet};

/// When a cleanup task runs, and what has to have started for it to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupPlan {
    /// The cleanup task.
    pub name: String,
    /// The tasks that name it: it runs after every one of them has ended.
    pub users: Vec<String>,
    /// The dependency level of the last of its users: the cleanup is due
    /// once that level has finished, and before the next one starts.
    pub due_level: usize,
    /// The users and everything they depend on. The cleanup runs when any of
    /// these started: a user skipped because a sibling dependency failed
    /// still tears down what an earlier dependency set up, and when nothing
    /// started there is nothing to tear down.
    pub watch: Vec<String>,
}

impl<T: TaskNodeData> TaskGraph<T> {
    /// The names of the tasks that other tasks name as their cleanup.
    #[must_use]
    pub fn cleanup_names(&self) -> BTreeSet<&str> {
        self.graph
            .node_weights()
            .flat_map(|node| node.task.cleanup_names())
            .collect()
    }

    /// Whether any task of the graph names a cleanup.
    #[must_use]
    pub fn has_cleanups(&self) -> bool {
        self.graph
            .node_weights()
            .any(|node| node.task.cleanup_names().next().is_some())
    }

    /// When each cleanup of the graph is due, by name.
    ///
    /// # Errors
    ///
    /// Returns an error when a cleanup is not a task of the graph, depends on
    /// other tasks, has a cleanup of its own, is also a dependency of a task,
    /// or would have to run after a task that depends on one of its users.
    pub fn cleanup_plan(&self) -> Result<Vec<CleanupPlan>> {
        let names = self.cleanup_names();
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let levels = self.levels()?;

        let mut plans = Vec::with_capacity(names.len());
        for name in names {
            let users: Vec<NodeIndex> = self
                .graph
                .node_indices()
                .filter(|&index| {
                    self.graph[index]
                        .task
                        .cleanup_names()
                        .any(|cleanup| cleanup == name)
                })
                .collect();
            let first_user = users
                .first()
                .map_or_else(String::new, |&index| self.graph[index].name.clone());
            let invalid = |reason: String| Error::InvalidCleanup {
                task: first_user.clone(),
                cleanup: name.to_string(),
                reason,
            };

            let Some(cleanup) = self.node_index(name) else {
                return Err(invalid(
                    "it is not a task of this run (a group or a sequence cannot be a cleanup)"
                        .to_string(),
                ));
            };
            let node = &self.graph[cleanup];
            if node.task.dependency_names().next().is_some()
                || self
                    .graph
                    .neighbors_directed(cleanup, Incoming)
                    .next()
                    .is_some()
            {
                return Err(invalid(
                    "a cleanup runs on its own and cannot depend on other tasks".to_string(),
                ));
            }
            if node.task.cleanup_names().next().is_some() {
                return Err(invalid(
                    "a cleanup cannot have a cleanup of its own".to_string(),
                ));
            }
            if let Some(dependent) = self.graph.neighbors_directed(cleanup, Outgoing).next() {
                return Err(invalid(format!(
                    "task '{}' depends on it, and a cleanup is not a dependency",
                    self.graph[dependent].name
                )));
            }

            let due_level = users
                .iter()
                .filter_map(|index| levels.get(index).copied())
                .max()
                .unwrap_or(0);
            // Whatever depends on a user starts after the cleanup, so a
            // dependent that sits at or before the level of the last user
            // would start first. A dependent that names the cleanup itself
            // is one of those users: the cleanup waits for it instead.
            for &user in &users {
                for dependent in self.graph.neighbors_directed(user, Outgoing) {
                    if users.contains(&dependent) {
                        continue;
                    }
                    let level = levels.get(&dependent).copied().unwrap_or(0);
                    if level <= due_level {
                        return Err(invalid(format!(
                            "task '{}' depends on '{}', which names it, but another task that \
                             names it runs after '{}'; give each its own cleanup",
                            self.graph[dependent].name,
                            self.graph[user].name,
                            self.graph[dependent].name,
                        )));
                    }
                }
            }

            let mut watch: BTreeSet<String> = BTreeSet::new();
            let mut pending: Vec<NodeIndex> = users.clone();
            let mut seen: HashSet<NodeIndex> = HashSet::new();
            while let Some(index) = pending.pop() {
                if !seen.insert(index) {
                    continue;
                }
                watch.insert(self.graph[index].name.clone());
                pending.extend(self.graph.neighbors_directed(index, Incoming));
            }

            let mut user_names: Vec<String> = users
                .iter()
                .map(|&index| self.graph[index].name.clone())
                .collect();
            user_names.sort();
            plans.push(CleanupPlan {
                name: name.to_string(),
                users: user_names,
                due_level,
                watch: watch.into_iter().collect(),
            });
        }
        plans.sort_by(|left, right| {
            (left.due_level, &left.name).cmp(&(right.due_level, &right.name))
        });
        Ok(plans)
    }

    /// The dependency level of every node that is not a cleanup.
    pub(super) fn levels(&self) -> Result<HashMap<NodeIndex, usize>> {
        let cleanups = self.cleanup_names();
        let mut levels: HashMap<NodeIndex, usize> = HashMap::with_capacity(self.graph.node_count());
        for index in self.topological_indices()? {
            if cleanups.contains(self.graph[index].name.as_str()) {
                continue;
            }
            let level = self
                .graph
                .neighbors_directed(index, Incoming)
                .filter_map(|dependency| levels.get(&dependency).copied())
                .map(|dependency_level| dependency_level + 1)
                .max()
                .unwrap_or(0);
            levels.insert(index, level);
        }
        Ok(levels)
    }
}
