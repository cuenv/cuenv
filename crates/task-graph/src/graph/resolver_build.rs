//! Resolver-backed graph construction.

use std::collections::{HashMap, HashSet};

use tracing::debug;

use super::TaskGraph;
use crate::{MutableTaskNodeData, Result, TaskResolution, TaskResolver};

impl<T: MutableTaskNodeData> TaskGraph<T> {
    /// Build graph for a specific task using a resolver that handles group expansion.
    ///
    /// This method uses the [`TaskResolver`] trait to resolve task names, which enables
    /// unified handling of single tasks and groups (sequential/parallel).
    ///
    /// # Arguments
    ///
    /// * `task_name` - The name of the task to build the graph for
    /// * `resolver` - Implementation of [`TaskResolver`] that provides task lookup and group expansion
    ///
    /// # Errors
    ///
    /// Returns an error if dependencies cannot be resolved.
    pub fn build_for_task_with_resolver<R>(&mut self, task_name: &str, resolver: &R) -> Result<()>
    where
        R: TaskResolver<T>,
    {
        ResolverGraphBuilder::new(self, resolver).build(task_name)
    }
}

struct ResolverGraphBuilder<'graph, 'resolver, T, R>
where
    T: MutableTaskNodeData,
    R: TaskResolver<T>,
{
    graph: &'graph mut TaskGraph<T>,
    resolver: &'resolver R,
    to_process: Vec<String>,
    processed: HashSet<String>,
    sequential_orderings: Vec<Vec<String>>,
    pending_group_deps: HashMap<String, Vec<String>>,
    /// Groups whose own dependencies were looked up because a task inside
    /// them was reached, whether or not the group itself was.
    looked_up_groups: HashSet<String>,
}

impl<'graph, 'resolver, T, R> ResolverGraphBuilder<'graph, 'resolver, T, R>
where
    T: MutableTaskNodeData,
    R: TaskResolver<T>,
{
    fn new(graph: &'graph mut TaskGraph<T>, resolver: &'resolver R) -> Self {
        Self {
            graph,
            resolver,
            to_process: Vec::new(),
            processed: HashSet::new(),
            sequential_orderings: Vec::new(),
            pending_group_deps: HashMap::new(),
            looked_up_groups: HashSet::new(),
        }
    }

    fn build(mut self, task_name: &str) -> Result<()> {
        self.to_process.push(task_name.to_string());
        debug!("Building graph with resolver for '{}'", task_name);

        self.collect_tasks()?;
        self.apply_group_dependencies();
        self.add_sequential_edges();
        self.graph.add_dependency_edges()
    }

    fn collect_tasks(&mut self) -> Result<()> {
        while let Some(current_name) = self.to_process.pop() {
            if !self.processed.insert(current_name.clone()) {
                continue;
            }

            match self.resolver.resolve(&current_name) {
                Some(TaskResolution::Single(task)) => self.add_single_task(&current_name, task)?,
                Some(TaskResolution::Sequential { children }) => {
                    self.add_sequential_group(&current_name, children);
                }
                Some(TaskResolution::Parallel {
                    children,
                    depends_on,
                    max_concurrency,
                }) => {
                    self.record_limit(&current_name, max_concurrency);
                    self.add_parallel_group(&current_name, children, depends_on);
                }
                None => {
                    debug!("Task '{}' not found while building graph", current_name);
                }
            }
        }

        Ok(())
    }

    fn add_single_task(&mut self, current_name: &str, task: T) -> Result<()> {
        self.look_up_enclosing_groups(current_name);
        let deps = task
            .dependency_names()
            .chain(task.cleanup_names())
            .map(String::from)
            .collect::<Vec<_>>();

        self.graph.add_task(current_name, task)?;
        self.queue_unprocessed(deps);

        Ok(())
    }

    fn add_sequential_group(&mut self, current_name: &str, children: Vec<String>) {
        self.graph.register_group(current_name, children.clone());
        self.sequential_orderings.push(children.clone());
        self.queue_unprocessed(children);
    }

    fn add_parallel_group(
        &mut self,
        current_name: &str,
        children: Vec<String>,
        depends_on: Vec<String>,
    ) {
        self.graph.register_group(current_name, children.clone());

        if !depends_on.is_empty() {
            self.pending_group_deps
                .insert(current_name.to_string(), depends_on.clone());
            self.queue_unprocessed(depends_on);
        }

        self.queue_unprocessed(children);
    }

    /// Record what the groups around `task_name` depend on, though only the
    /// task was asked for: its siblings are not added, but what the group
    /// needs first is needed by every task inside it.
    fn look_up_enclosing_groups(&mut self, task_name: &str) {
        for group in enclosing_paths(task_name) {
            if self.pending_group_deps.contains_key(&group)
                || !self.looked_up_groups.insert(group.clone())
            {
                continue;
            }
            if let Some(TaskResolution::Parallel {
                depends_on,
                max_concurrency,
                ..
            }) = self.resolver.resolve(&group)
            {
                self.record_limit(&group, max_concurrency);
                if !depends_on.is_empty() {
                    self.queue_unprocessed(depends_on.iter().cloned());
                    self.pending_group_deps.insert(group, depends_on);
                }
            }
        }
    }

    fn record_limit(&mut self, group: &str, max_concurrency: Option<u32>) {
        if let Some(limit) = max_concurrency.and_then(|limit| usize::try_from(limit).ok()) {
            self.graph.limit_group(group, limit);
        }
    }

    /// Give every task the dependencies of the groups it sits in. This waits
    /// until every task is known, so it does not depend on whether the task
    /// or its group was reached first.
    fn apply_group_dependencies(&mut self) {
        let names: Vec<String> = self
            .graph
            .iter_nodes()
            .map(|(_, node)| node.name.clone())
            .collect();
        for name in names {
            let inherited: Vec<String> = enclosing_paths(&name)
                .iter()
                .filter_map(|group| self.pending_group_deps.get(group))
                .flatten()
                .cloned()
                .collect();
            let Some(task) = self.graph.task_mut(&name) else {
                continue;
            };
            for dependency in inherited {
                if !task
                    .dependency_names()
                    .any(|existing| existing == dependency)
                {
                    task.add_dependency(dependency);
                }
            }
        }
    }

    /// Every task of a sequence waits for every task of the step before it,
    /// so a step that is a group or a sequence of its own is a barrier.
    fn add_sequential_edges(&mut self) {
        for ordering in &self.sequential_orderings {
            let mut previous: Vec<String> = Vec::new();
            for step in ordering {
                let leaves = self.graph.leaf_task_names(step);
                if leaves.is_empty() {
                    continue;
                }
                for before in &previous {
                    for after in &leaves {
                        if let (Some(before), Some(after)) =
                            (self.graph.node_index(before), self.graph.node_index(after))
                        {
                            self.graph.add_edge(before, after);
                        }
                    }
                }
                previous = leaves;
            }
        }
    }

    fn queue_unprocessed(&mut self, names: impl IntoIterator<Item = String>) {
        self.to_process.extend(
            names
                .into_iter()
                .filter(|name| !self.processed.contains(name)),
        );
    }
}

/// The path of every group around a task, outermost first: `g`, `g.h` and
/// `g.h[0]` for `g.h[0].k`.
pub(super) fn enclosing_paths(task_name: &str) -> Vec<String> {
    task_name
        .char_indices()
        .filter(|&(position, character)| position > 0 && matches!(character, '.' | '['))
        .map(|(position, _)| task_name[..position].to_string())
        .collect()
}

#[cfg(test)]
mod enclosing_path_tests {
    use super::enclosing_paths;

    #[test]
    fn names_every_group_around_a_task() {
        assert_eq!(enclosing_paths("build"), Vec::<String>::new());
        assert_eq!(enclosing_paths("g.a"), ["g"]);
        assert_eq!(enclosing_paths("g.h[0].k"), ["g", "g.h", "g.h[0]"]);
        assert_eq!(enclosing_paths("seq[1]"), ["seq"]);
    }
}
