//! Task graph operations over cuenv task data.

use super::super::Task;
#[cfg(test)]
use super::super::Tasks;
use cuenv_core::Result;
use cuenv_task_graph::GraphNode;
use petgraph::graph::NodeIndex;

/// A node in the task graph containing a task name and the task itself.
pub type TaskGraphNode = GraphNode<Task>;

/// Task graph for dependency resolution and execution ordering.
///
/// This wraps `cuenv_task_graph::TaskGraph` with cuenv-core specific
/// functionality for building graphs from `TaskNode`, `TaskGroup`, etc.
pub struct TaskGraph {
    /// The underlying generic task graph.
    pub(super) inner: cuenv_task_graph::TaskGraph<Task>,
}

impl TaskGraph {
    /// Create a new empty task graph.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: cuenv_task_graph::TaskGraph::new(),
        }
    }

    /// Borrow the underlying generic graph. Use this to hand the graph
    /// to walkers / algorithms that operate on
    /// `cuenv_task_graph::TaskGraph<T>` directly.
    #[must_use]
    pub const fn inner(&self) -> &cuenv_task_graph::TaskGraph<Task> {
        &self.inner
    }

    /// Add a single task to the graph.
    ///
    /// Adding a task whose name is already in the graph returns the existing
    /// node.
    ///
    /// # Errors
    ///
    /// Returns an error when `name` is already taken by a graph node that is
    /// not a task.
    pub fn add_task(&mut self, name: &str, task: Task) -> Result<NodeIndex> {
        self.inner
            .add_task(name, task)
            .map_err(|e| cuenv_core::Error::configuration(e.to_string()))
    }

    /// Add dependency edges after all tasks have been added.
    /// This ensures proper cycle detection and missing dependency validation.
    ///
    /// # Errors
    ///
    /// Returns an error when a task depends on a task or group that is not in
    /// the graph.
    pub fn add_dependency_edges(&mut self) -> Result<()> {
        self.inner
            .add_dependency_edges()
            .map_err(|e| cuenv_core::Error::configuration(e.to_string()))
    }

    /// Check if the graph has cycles.
    #[must_use]
    pub fn has_cycles(&self) -> bool {
        self.inner.has_cycles()
    }

    /// Get topologically sorted list of tasks.
    ///
    /// # Errors
    ///
    /// Returns an error when the graph contains a dependency cycle.
    pub fn topological_sort(&self) -> Result<Vec<TaskGraphNode>> {
        self.inner
            .topological_sort()
            .map_err(|e| cuenv_core::Error::configuration(e.to_string()))
    }

    /// Get all tasks that can run in parallel (no dependencies between them).
    ///
    /// # Errors
    ///
    /// Returns an error when the graph contains a dependency cycle.
    pub fn parallel_groups(&self) -> Result<Vec<Vec<TaskGraphNode>>> {
        self.inner
            .parallel_groups()
            .map_err(|e| cuenv_core::Error::configuration(e.to_string()))
    }

    /// Every ordering edge, as `(task that runs first, task that waits)`.
    ///
    /// These are the edges the executor walks: a task's own `dependsOn`
    /// (groups expanded to their tasks), the order of a sequence's steps,
    /// and the edges output references add. A task's `dependsOn` alone holds
    /// only some of them.
    pub fn dependency_edges(&self) -> impl Iterator<Item = (&str, &str)> {
        self.inner.dependency_edges()
    }

    /// Get the number of tasks in the graph.
    #[must_use]
    pub fn task_count(&self) -> usize {
        self.inner.task_count()
    }

    /// Check if a task exists in the graph.
    #[must_use]
    pub fn contains_task(&self, name: &str) -> bool {
        self.inner.contains_task(name)
    }
}

impl Default for TaskGraph {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::output_refs::OutputRefDep;
    use crate::{TaskGroup, TaskNode, test_utils};
    use cuenv_task_graph::TaskNodeData;
    use std::collections::HashMap;

    #[test]
    fn test_task_graph_new() {
        let graph = TaskGraph::new();
        assert_eq!(graph.task_count(), 0);
    }

    #[test]
    fn test_add_single_task() {
        let mut graph = TaskGraph::new();
        let task = test_utils::create_task("test", vec![], vec![]);

        let node = graph.add_task("test", task).unwrap();
        assert!(graph.contains_task("test"));
        assert_eq!(graph.task_count(), 1);

        // Adding same task again should return same node
        let task2 = test_utils::create_task("test", vec![], vec![]);
        let node2 = graph.add_task("test", task2).unwrap();
        assert_eq!(node, node2);
        assert_eq!(graph.task_count(), 1);
    }

    #[test]
    fn test_task_dependencies() {
        let mut graph = TaskGraph::new();

        // Add tasks with dependencies
        let task1 = test_utils::create_task("task1", vec![], vec![]);
        let task2 = test_utils::create_task("task2", vec!["task1"], vec![]);
        let task3 = test_utils::create_task("task3", vec!["task1", "task2"], vec![]);

        graph.add_task("task1", task1).unwrap();
        graph.add_task("task2", task2).unwrap();
        graph.add_task("task3", task3).unwrap();
        graph.add_dependency_edges().unwrap();

        assert_eq!(graph.task_count(), 3);
        assert!(!graph.has_cycles());

        let sorted = graph.topological_sort().unwrap();
        assert_eq!(sorted.len(), 3);

        // task1 should come before task2 and task3
        let positions: HashMap<String, usize> = sorted
            .iter()
            .enumerate()
            .map(|(i, node)| (node.name.clone(), i))
            .collect();

        assert!(positions["task1"] < positions["task2"]);
        assert!(positions["task1"] < positions["task3"]);
        assert!(positions["task2"] < positions["task3"]);
    }

    #[test]
    fn test_cycle_detection() {
        let mut graph = TaskGraph::new();

        // Create a cycle: task1 -> task2 -> task3 -> task1
        let task1 = test_utils::create_task("task1", vec!["task3"], vec![]);
        let task2 = test_utils::create_task("task2", vec!["task1"], vec![]);
        let task3 = test_utils::create_task("task3", vec!["task2"], vec![]);

        graph.add_task("task1", task1).unwrap();
        graph.add_task("task2", task2).unwrap();
        graph.add_task("task3", task3).unwrap();
        graph.add_dependency_edges().unwrap();

        assert!(graph.has_cycles());
        assert!(graph.topological_sort().is_err());
    }

    #[test]
    fn test_parallel_groups() {
        let mut graph = TaskGraph::new();

        // Create tasks that can run in parallel
        // Level 0: task1, task2 (no dependencies)
        // Level 1: task3 (depends on task1), task4 (depends on task2)
        // Level 2: task5 (depends on task3 and task4)

        let task1 = test_utils::create_task("task1", vec![], vec![]);
        let task2 = test_utils::create_task("task2", vec![], vec![]);
        let task3 = test_utils::create_task("task3", vec!["task1"], vec![]);
        let task4 = test_utils::create_task("task4", vec!["task2"], vec![]);
        let task5 = test_utils::create_task("task5", vec!["task3", "task4"], vec![]);

        graph.add_task("task1", task1).unwrap();
        graph.add_task("task2", task2).unwrap();
        graph.add_task("task3", task3).unwrap();
        graph.add_task("task4", task4).unwrap();
        graph.add_task("task5", task5).unwrap();
        graph.add_dependency_edges().unwrap();

        let groups = graph.parallel_groups().unwrap();

        // Should have 3 levels
        assert_eq!(groups.len(), 3);

        // Level 0 should have 2 tasks
        assert_eq!(groups[0].len(), 2);

        // Level 1 should have 2 tasks
        assert_eq!(groups[1].len(), 2);

        // Level 2 should have 1 task
        assert_eq!(groups[2].len(), 1);
        assert_eq!(groups[2][0].name, "task5");
    }

    #[test]
    fn test_build_from_sequential_group() {
        let mut graph = TaskGraph::new();
        let tasks = Tasks::new();

        let first_step = test_utils::create_task("t1", vec![], vec![]);
        let second_step = test_utils::create_task("t2", vec![], vec![]);

        let node = TaskNode::Sequence(vec![
            TaskNode::Task(Box::new(first_step)),
            TaskNode::Task(Box::new(second_step)),
        ]);
        let nodes = graph.build_from_node("seq", &node, &tasks).unwrap();
        assert_eq!(nodes.len(), 2);

        // Sequential tasks should have dependency chain
        let sorted = graph.topological_sort().unwrap();
        assert_eq!(sorted.len(), 2);
        assert_eq!(sorted[0].name, "seq[0]");
        assert_eq!(sorted[1].name, "seq[1]");
    }

    #[test]
    fn test_build_from_parallel_group() {
        let mut graph = TaskGraph::new();
        let tasks = Tasks::new();

        let first_child = test_utils::create_task("t1", vec![], vec![]);
        let second_child = test_utils::create_task("t2", vec![], vec![]);

        let mut parallel_tasks = HashMap::new();
        parallel_tasks.insert("first".to_string(), TaskNode::Task(Box::new(first_child)));
        parallel_tasks.insert("second".to_string(), TaskNode::Task(Box::new(second_child)));

        let group = TaskGroup {
            type_: "group".to_string(),
            children: parallel_tasks,
            depends_on: vec![],
            description: None,
            max_concurrency: None,
        };

        let node = TaskNode::Group(group);
        let nodes = graph.build_from_node("par", &node, &tasks).unwrap();
        assert_eq!(nodes.len(), 2);

        // Parallel tasks should not have dependencies between them
        assert!(!graph.has_cycles());

        let groups = graph.parallel_groups().unwrap();
        assert_eq!(groups.len(), 1); // All in same level
        assert_eq!(groups[0].len(), 2); // Both can run in parallel
    }

    #[test]
    fn test_three_way_cycle_detection() {
        let mut graph = TaskGraph::new();

        // Create cyclic dependencies: A -> B -> C -> A
        let task_a = test_utils::create_task("task_a", vec!["task_c"], vec![]);
        let task_b = test_utils::create_task("task_b", vec!["task_a"], vec![]);
        let task_c = test_utils::create_task("task_c", vec!["task_b"], vec![]);

        graph.add_task("task_a", task_a).unwrap();
        graph.add_task("task_b", task_b).unwrap();
        graph.add_task("task_c", task_c).unwrap();
        graph.add_dependency_edges().unwrap();

        // This should create a cycle
        assert!(graph.has_cycles());

        // Should fail when trying to get parallel groups
        assert!(graph.parallel_groups().is_err());
    }

    // ---------------------------------------------------------------------
    // add_output_ref_deps()
    // ---------------------------------------------------------------------

    #[test]
    fn output_ref_deps_adds_missing_target_and_edge() {
        // Build a task set where `work` has no explicit dependsOn, but at
        // runtime references output from `tmpdir`. The inferred pair is
        // (work -> tmpdir). The graph is first built only for `work`, then
        // add_output_ref_deps() should pull in `tmpdir` and add the edge.
        let mut tasks = Tasks::new();
        let tmpdir = test_utils::create_task("tmpdir", vec![], vec![]);
        let work = test_utils::create_task("work", vec![], vec![]);
        tasks
            .tasks
            .insert("tmpdir".into(), TaskNode::Task(Box::new(tmpdir)));
        tasks
            .tasks
            .insert("work".into(), TaskNode::Task(Box::new(work)));

        let mut graph = TaskGraph::new();
        graph.build_for_task("work", &tasks).unwrap();
        assert!(graph.contains_task("work"));
        assert!(!graph.contains_task("tmpdir"));

        graph
            .add_output_ref_deps(&[OutputRefDep::new("work", "tmpdir")], &tasks)
            .unwrap();

        // tmpdir should now be present and ordered before work
        assert!(graph.contains_task("tmpdir"));
        let sorted = graph.topological_sort().unwrap();
        let names: Vec<_> = sorted.iter().map(|n| n.name.as_str()).collect();
        let pos_work = names.iter().position(|&n| n == "work").unwrap();
        let pos_tmp = names.iter().position(|&n| n == "tmpdir").unwrap();
        assert!(pos_tmp < pos_work, "tmpdir must precede work");

        // "work" task data should have an implicit dependency recorded
        let work_data = graph.inner.task_mut("work").unwrap().clone();
        assert!(work_data.has_dependency("tmpdir"));
    }

    #[test]
    fn output_ref_deps_reach_the_same_closure_in_every_order() {
        // c reads b's output and b reads a's, and only c is asked for.
        // Whichever order the references are listed in, a and b are pulled
        // in and ordered before the task that reads them.
        let reads = [
            OutputRefDep::new("b", "a"),
            OutputRefDep::new("c", "b"),
            OutputRefDep::new("d", "c"),
        ];
        let orders: [[usize; 3]; 6] = [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ];
        for order in orders {
            let mut tasks = Tasks::new();
            for name in ["a", "b", "c", "d"] {
                tasks.tasks.insert(
                    name.into(),
                    TaskNode::Task(Box::new(test_utils::create_task(name, vec![], vec![]))),
                );
            }
            let mut graph = TaskGraph::new();
            graph.build_for_task("d", &tasks).unwrap();

            let listed: Vec<OutputRefDep> = order.iter().map(|&i| reads[i].clone()).collect();
            graph.add_output_ref_deps(&listed, &tasks).unwrap();

            let sorted = graph.topological_sort().unwrap();
            let names: Vec<_> = sorted.iter().map(|n| n.name.as_str()).collect();
            assert_eq!(names, ["a", "b", "c", "d"], "listed as {order:?}");
        }
    }

    #[test]
    fn output_ref_deps_skips_when_source_not_in_graph() {
        // If the source (from) task isn't in the current graph, the pair is
        // ignored (we shouldn't pull unrelated tasks into the graph).
        let mut tasks = Tasks::new();
        let a = test_utils::create_task("a", vec![], vec![]);
        let b = test_utils::create_task("b", vec![], vec![]);
        tasks.tasks.insert("a".into(), TaskNode::Task(Box::new(a)));
        tasks.tasks.insert("b".into(), TaskNode::Task(Box::new(b)));

        let mut graph = TaskGraph::new();
        graph.build_for_task("a", &tasks).unwrap();
        assert!(graph.contains_task("a"));
        assert!(!graph.contains_task("b"));

        graph
            .add_output_ref_deps(&[OutputRefDep::new("x", "b")], &tasks)
            .unwrap();

        // Graph should be unchanged
        assert!(graph.contains_task("a"));
        assert!(!graph.contains_task("b"));
    }

    #[test]
    fn output_ref_deps_no_duplicate_for_existing_dependency() {
        // If an explicit dependsOn already exists, add_output_ref_deps should
        // not duplicate the dependency or add extra edges.
        let mut tasks = Tasks::new();
        let tmpdir = test_utils::create_task("tmpdir", vec![], vec![]);
        let work = test_utils::create_task("work", vec!["tmpdir"], vec![]);
        tasks
            .tasks
            .insert("tmpdir".into(), TaskNode::Task(Box::new(tmpdir)));
        tasks
            .tasks
            .insert("work".into(), TaskNode::Task(Box::new(work)));

        let mut graph = TaskGraph::new();
        graph.build_for_task("work", &tasks).unwrap();
        // Explicit edges first
        graph.add_dependency_edges().unwrap();
        let sorted1 = graph.topological_sort().unwrap();
        let names1: Vec<_> = sorted1.iter().map(|n| n.name.as_str()).collect();
        assert!(
            names1.iter().position(|&n| n == "tmpdir").unwrap()
                < names1.iter().position(|&n| n == "work").unwrap()
        );

        // Now apply output-ref deps; should be a no-op logically
        graph
            .add_output_ref_deps(&[OutputRefDep::new("work", "tmpdir")], &tasks)
            .unwrap();
        let sorted2 = graph.topological_sort().unwrap();
        let names2: Vec<_> = sorted2.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names1, names2, "topology should remain unchanged");

        // And "work" should still report a single dependency on tmpdir
        let work_data = graph.inner.task_mut("work").unwrap().clone();
        assert!(work_data.has_dependency("tmpdir"));
    }

    #[test]
    fn test_self_dependency_cycle() {
        let mut graph = TaskGraph::new();

        // Create self-referencing task
        let task = test_utils::create_task("self_ref", vec!["self_ref"], vec![]);
        graph.add_task("self_ref", task).unwrap();
        graph.add_dependency_edges().unwrap();

        assert!(graph.has_cycles());
        assert!(graph.parallel_groups().is_err());
    }

    #[test]
    fn test_complex_dependency_graph() {
        let mut graph = TaskGraph::new();

        // Create a diamond dependency pattern:
        //     A
        //    / \
        //   B   C
        //    \ /
        //     D
        let task_a = test_utils::create_task("a", vec![], vec![]);
        let task_b = test_utils::create_task("b", vec!["a"], vec![]);
        let task_c = test_utils::create_task("c", vec!["a"], vec![]);
        let task_d = test_utils::create_task("d", vec!["b", "c"], vec![]);

        graph.add_task("a", task_a).unwrap();
        graph.add_task("b", task_b).unwrap();
        graph.add_task("c", task_c).unwrap();
        graph.add_task("d", task_d).unwrap();
        graph.add_dependency_edges().unwrap();

        assert!(!graph.has_cycles());
        assert_eq!(graph.task_count(), 4);

        let groups = graph.parallel_groups().unwrap();

        // Should have 3 levels: [A], [B,C], [D]
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0].len(), 1); // A
        assert_eq!(groups[1].len(), 2); // B and C can run in parallel
        assert_eq!(groups[2].len(), 1); // D
    }

    #[test]
    fn test_missing_dependency() {
        let mut graph = TaskGraph::new();

        // Create task with dependency that doesn't exist
        let task = test_utils::create_task("dependent", vec!["missing"], vec![]);
        graph.add_task("dependent", task).unwrap();

        // Should fail to get parallel groups due to missing dependency
        assert!(graph.add_dependency_edges().is_err());
    }

    #[test]
    fn test_empty_graph() {
        let graph = TaskGraph::new();

        assert_eq!(graph.task_count(), 0);
        assert!(!graph.has_cycles());

        let groups = graph.parallel_groups().unwrap();
        assert!(groups.is_empty());
    }

    #[test]
    fn test_single_task_no_deps() {
        let mut graph = TaskGraph::new();

        let task = test_utils::create_task("solo", vec![], vec![]);
        graph.add_task("solo", task).unwrap();

        assert_eq!(graph.task_count(), 1);
        assert!(!graph.has_cycles());

        let groups = graph.parallel_groups().unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].len(), 1);
    }

    #[test]
    fn test_linear_chain() {
        let mut graph = TaskGraph::new();

        // Create linear chain: A -> B -> C -> D
        let task_a = test_utils::create_task("a", vec![], vec![]);
        let task_b = test_utils::create_task("b", vec!["a"], vec![]);
        let task_c = test_utils::create_task("c", vec!["b"], vec![]);
        let task_d = test_utils::create_task("d", vec!["c"], vec![]);

        graph.add_task("a", task_a).unwrap();
        graph.add_task("b", task_b).unwrap();
        graph.add_task("c", task_c).unwrap();
        graph.add_task("d", task_d).unwrap();
        graph.add_dependency_edges().unwrap();

        assert!(!graph.has_cycles());
        assert_eq!(graph.task_count(), 4);

        let groups = graph.parallel_groups().unwrap();

        // Should be 4 sequential groups
        assert_eq!(groups.len(), 4);
        for group in &groups {
            assert_eq!(group.len(), 1);
        }
    }

    #[test]
    fn test_group_as_dependency_parallel() {
        let mut graph = TaskGraph::new();
        let tasks = Tasks::new();

        // Create a parallel group "build" with two children
        let deps_task = test_utils::create_task("deps", vec![], vec![]);
        let compile_task = test_utils::create_task("compile", vec![], vec![]);

        let mut parallel_tasks = HashMap::new();
        parallel_tasks.insert("deps".to_string(), TaskNode::Task(Box::new(deps_task)));
        parallel_tasks.insert(
            "compile".to_string(),
            TaskNode::Task(Box::new(compile_task)),
        );

        let build_group = TaskGroup {
            type_: "group".to_string(),
            children: parallel_tasks,
            depends_on: vec![],
            description: None,
            max_concurrency: None,
        };

        // Build the group first
        let build_node = TaskNode::Group(build_group);
        graph.build_from_node("build", &build_node, &tasks).unwrap();

        // Add a task that depends on the group name "build"
        let test_task = test_utils::create_task("test", vec!["build"], vec![]);
        graph.add_task("test", test_task).unwrap();

        // This should succeed - "build" should expand to ["build.deps", "build.compile"]
        graph.add_dependency_edges().unwrap();

        assert!(!graph.has_cycles());
        assert_eq!(graph.task_count(), 3);

        // test should come after both build.deps and build.compile
        let sorted = graph.topological_sort().unwrap();
        let positions: HashMap<String, usize> = sorted
            .iter()
            .enumerate()
            .map(|(i, node)| (node.name.clone(), i))
            .collect();

        assert!(positions["build.deps"] < positions["test"]);
        assert!(positions["build.compile"] < positions["test"]);
    }

    #[test]
    fn test_group_as_dependency_sequential() {
        let mut graph = TaskGraph::new();
        let tasks = Tasks::new();

        // Create a sequential group "setup" with two children
        let first_setup_step = test_utils::create_task("s1", vec![], vec![]);
        let second_setup_step = test_utils::create_task("s2", vec![], vec![]);

        // Build the sequence first
        let setup_node = TaskNode::Sequence(vec![
            TaskNode::Task(Box::new(first_setup_step)),
            TaskNode::Task(Box::new(second_setup_step)),
        ]);
        graph.build_from_node("setup", &setup_node, &tasks).unwrap();

        // Add a task that depends on the group name "setup"
        let run_task = test_utils::create_task("run", vec!["setup"], vec![]);
        graph.add_task("run", run_task).unwrap();

        // This should succeed - "setup" should expand to ["setup[0]", "setup[1]"]
        graph.add_dependency_edges().unwrap();

        assert!(!graph.has_cycles());
        assert_eq!(graph.task_count(), 3);

        // run should come after both setup[0] and setup[1]
        let sorted = graph.topological_sort().unwrap();
        let positions: HashMap<String, usize> = sorted
            .iter()
            .enumerate()
            .map(|(i, node)| (node.name.clone(), i))
            .collect();

        assert!(positions["setup[0]"] < positions["run"]);
        assert!(positions["setup[1]"] < positions["run"]);
    }

    #[test]
    fn test_nested_group_as_dependency() {
        let mut graph = TaskGraph::new();
        let tasks = Tasks::new();

        // Create a nested structure:
        // build (parallel)
        //   ├── frontend (sequential)
        //   │   ├── frontend[0]
        //   │   └── frontend[1]
        //   └── backend (single task)

        let frontend_t1 = test_utils::create_task("fe1", vec![], vec![]);
        let frontend_t2 = test_utils::create_task("fe2", vec![], vec![]);
        let frontend_seq = TaskNode::Sequence(vec![
            TaskNode::Task(Box::new(frontend_t1)),
            TaskNode::Task(Box::new(frontend_t2)),
        ]);

        let backend_task = test_utils::create_task("be", vec![], vec![]);

        let mut parallel_tasks = HashMap::new();
        parallel_tasks.insert("frontend".to_string(), frontend_seq);
        parallel_tasks.insert(
            "backend".to_string(),
            TaskNode::Task(Box::new(backend_task)),
        );

        let build_group = TaskGroup {
            type_: "group".to_string(),
            children: parallel_tasks,
            depends_on: vec![],
            description: None,
            max_concurrency: None,
        };

        // Build the nested group
        let build_node = TaskNode::Group(build_group);
        graph.build_from_node("build", &build_node, &tasks).unwrap();

        // Add a task that depends on "build"
        let deploy_task = test_utils::create_task("deploy", vec!["build"], vec![]);
        graph.add_task("deploy", deploy_task).unwrap();

        // This should expand "build" -> ["build.frontend", "build.backend"]
        // And further expand "build.frontend" -> ["build.frontend[0]", "build.frontend[1]"]
        graph.add_dependency_edges().unwrap();

        assert!(!graph.has_cycles());
        assert_eq!(graph.task_count(), 4); // frontend[0], frontend[1], backend, deploy

        // deploy should come after all leaf tasks
        let sorted = graph.topological_sort().unwrap();
        let positions: HashMap<String, usize> = sorted
            .iter()
            .enumerate()
            .map(|(i, node)| (node.name.clone(), i))
            .collect();

        assert!(positions["build.frontend[0]"] < positions["deploy"]);
        assert!(positions["build.frontend[1]"] < positions["deploy"]);
        assert!(positions["build.backend"] < positions["deploy"]);
    }

    #[test]
    fn test_mixed_exact_and_group_dependencies() {
        let mut graph = TaskGraph::new();
        let tasks = Tasks::new();

        // Add a standalone task
        let lint_task = test_utils::create_task("lint", vec![], vec![]);
        graph.add_task("lint", lint_task).unwrap();

        // Create a parallel group
        let deps_task = test_utils::create_task("deps", vec![], vec![]);
        let compile_task = test_utils::create_task("compile", vec![], vec![]);

        let mut parallel_tasks = HashMap::new();
        parallel_tasks.insert("deps".to_string(), TaskNode::Task(Box::new(deps_task)));
        parallel_tasks.insert(
            "compile".to_string(),
            TaskNode::Task(Box::new(compile_task)),
        );

        let build_group = TaskGroup {
            type_: "group".to_string(),
            children: parallel_tasks,
            depends_on: vec![],
            description: None,
            max_concurrency: None,
        };

        let build_node = TaskNode::Group(build_group);
        graph.build_from_node("build", &build_node, &tasks).unwrap();

        // Add a task that depends on both an exact task and a group
        let test_task = test_utils::create_task("test", vec!["lint", "build"], vec![]);
        graph.add_task("test", test_task).unwrap();

        graph.add_dependency_edges().unwrap();

        assert!(!graph.has_cycles());
        assert_eq!(graph.task_count(), 4);

        // test should come after lint, build.deps, and build.compile
        let sorted = graph.topological_sort().unwrap();
        let positions: HashMap<String, usize> = sorted
            .iter()
            .enumerate()
            .map(|(i, node)| (node.name.clone(), i))
            .collect();

        assert!(positions["lint"] < positions["test"]);
        assert!(positions["build.deps"] < positions["test"]);
        assert!(positions["build.compile"] < positions["test"]);
    }

    #[test]
    fn test_cycle_with_group_expansion() {
        let mut graph = TaskGraph::new();
        let tasks = Tasks::new();

        // Create a group where a child depends on a task that depends on the group
        // This creates a cycle: setup[0] -> test, test -> setup (expands to setup[0], setup[1])

        // First, add the task that will depend on the group
        let test_task = test_utils::create_task("test", vec!["setup"], vec![]);
        graph.add_task("test", test_task).unwrap();

        // Create the group where one child depends on test
        let first_setup_step = test_utils::create_task("s1", vec!["test"], vec![]);
        let second_setup_step = test_utils::create_task("s2", vec![], vec![]);

        let setup_node = TaskNode::Sequence(vec![
            TaskNode::Task(Box::new(first_setup_step)),
            TaskNode::Task(Box::new(second_setup_step)),
        ]);
        graph.build_from_node("setup", &setup_node, &tasks).unwrap();

        graph.add_dependency_edges().unwrap();

        // This creates a cycle: test -> setup[0] -> test
        assert!(graph.has_cycles());
        assert!(graph.topological_sort().is_err());
    }

    // =========================================================================
    // Behavioral Contract Tests
    // =========================================================================
    // These tests document and verify behavioral contracts that must hold.
    // They are written to catch subtle bugs that might not break line coverage.

    #[test]
    fn contract_diamond_dependency_executes_shared_dep_once() {
        // Contract: In a diamond dependency (A -> B, A -> C, B -> D, C -> D),
        // task D should appear exactly once in the topological sort.
        let mut graph = TaskGraph::new();

        let task_d = test_utils::create_task("d", vec![], vec![]);
        let task_b = test_utils::create_task("b", vec!["d"], vec![]);
        let task_c = test_utils::create_task("c", vec!["d"], vec![]);
        let task_a = test_utils::create_task("a", vec!["b", "c"], vec![]);

        graph.add_task("d", task_d).unwrap();
        graph.add_task("b", task_b).unwrap();
        graph.add_task("c", task_c).unwrap();
        graph.add_task("a", task_a).unwrap();
        graph.add_dependency_edges().unwrap();

        let sorted = graph.topological_sort().unwrap();
        let names: Vec<&str> = sorted.iter().map(|n| n.name.as_str()).collect();

        // D should appear exactly once
        let d_count = names.iter().filter(|&&n| n == "d").count();
        assert_eq!(
            d_count, 1,
            "Diamond dependency: shared task should appear exactly once"
        );

        // D must come before B and C
        let d_pos = names.iter().position(|&n| n == "d").unwrap();
        let b_pos = names.iter().position(|&n| n == "b").unwrap();
        let c_pos = names.iter().position(|&n| n == "c").unwrap();
        let a_pos = names.iter().position(|&n| n == "a").unwrap();

        assert!(d_pos < b_pos, "D must execute before B");
        assert!(d_pos < c_pos, "D must execute before C");
        assert!(b_pos < a_pos, "B must execute before A");
        assert!(c_pos < a_pos, "C must execute before A");
    }

    #[test]
    fn contract_parallel_group_children_have_no_implicit_ordering() {
        // Contract: Children in a parallel group should NOT have implicit
        // ordering dependencies between them (they can run concurrently).
        let mut graph = TaskGraph::new();
        let tasks = Tasks::new();

        let first_child = test_utils::create_task("task1", vec![], vec![]);
        let second_child = test_utils::create_task("task2", vec![], vec![]);
        let third_child = test_utils::create_task("task3", vec![], vec![]);

        let mut parallel_tasks = HashMap::new();
        parallel_tasks.insert("task1".to_string(), TaskNode::Task(Box::new(first_child)));
        parallel_tasks.insert("task2".to_string(), TaskNode::Task(Box::new(second_child)));
        parallel_tasks.insert("task3".to_string(), TaskNode::Task(Box::new(third_child)));

        let parallel = TaskGroup {
            type_: "group".to_string(),
            children: parallel_tasks,
            depends_on: vec![],
            description: None,
            max_concurrency: None,
        };

        let parallel_node = TaskNode::Group(parallel);
        graph
            .build_from_node("parallel", &parallel_node, &tasks)
            .unwrap();
        graph.add_dependency_edges().unwrap();

        // All three tasks should be in the first (and only) parallel group
        let groups = graph.parallel_groups().unwrap();
        assert_eq!(groups.len(), 1, "All tasks should be in one parallel group");
        assert_eq!(
            groups[0].len(),
            3,
            "All three tasks should be executable in parallel"
        );
    }

    #[test]
    fn contract_sequential_group_children_have_strict_ordering() {
        // Contract: Children in a sequential group MUST execute in order,
        // with each task depending on the previous one.
        let mut graph = TaskGraph::new();
        let tasks = Tasks::new();

        let first_step = test_utils::create_task("first", vec![], vec![]);
        let second_step = test_utils::create_task("second", vec![], vec![]);
        let third_step = test_utils::create_task("third", vec![], vec![]);

        let seq_node = TaskNode::Sequence(vec![
            TaskNode::Task(Box::new(first_step)),
            TaskNode::Task(Box::new(second_step)),
            TaskNode::Task(Box::new(third_step)),
        ]);
        graph.build_from_node("seq", &seq_node, &tasks).unwrap();

        // Topological sort should maintain strict order
        let sorted = graph.topological_sort().unwrap();
        let names: Vec<&str> = sorted.iter().map(|n| n.name.as_str()).collect();

        // Strict ordering: seq[0] < seq[1] < seq[2]
        let first_pos = names.iter().position(|&n| n == "seq[0]").unwrap();
        let second_pos = names.iter().position(|&n| n == "seq[1]").unwrap();
        let third_pos = names.iter().position(|&n| n == "seq[2]").unwrap();

        assert!(first_pos < second_pos, "seq[0] must execute before seq[1]");
        assert!(second_pos < third_pos, "seq[1] must execute before seq[2]");
    }

    #[test]
    fn contract_task_with_label_is_discoverable() {
        // Contract: Tasks with labels can be found by label
        let task = test_utils::create_task("build", vec![], vec!["ci", "fast"]);
        assert!(task.labels.contains(&"ci".to_string()));
        assert!(task.labels.contains(&"fast".to_string()));
    }

    #[test]
    fn contract_topological_sort_is_deterministic() {
        // Contract: Multiple calls to topological_sort on the same graph
        // should produce the same order (deterministic for reproducibility).
        let mut graph = TaskGraph::new();

        let task_a = test_utils::create_task("a", vec![], vec![]);
        let task_b = test_utils::create_task("b", vec!["a"], vec![]);
        let task_c = test_utils::create_task("c", vec!["a"], vec![]);
        let task_d = test_utils::create_task("d", vec!["b", "c"], vec![]);

        graph.add_task("a", task_a).unwrap();
        graph.add_task("b", task_b).unwrap();
        graph.add_task("c", task_c).unwrap();
        graph.add_task("d", task_d).unwrap();
        graph.add_dependency_edges().unwrap();

        let sort1 = graph.topological_sort().unwrap();
        let sort2 = graph.topological_sort().unwrap();
        let sort3 = graph.topological_sort().unwrap();

        let names1: Vec<&str> = sort1.iter().map(|n| n.name.as_str()).collect();
        let names2: Vec<&str> = sort2.iter().map(|n| n.name.as_str()).collect();
        let names3: Vec<&str> = sort3.iter().map(|n| n.name.as_str()).collect();

        assert_eq!(names1, names2, "Topological sort should be deterministic");
        assert_eq!(names2, names3, "Topological sort should be deterministic");
    }

    #[test]
    fn contract_cycle_detection_catches_all_cycle_types() {
        // Contract: Cycle detection must work for:
        // 1. Self-cycles (A -> A)
        // 2. Two-node cycles (A -> B -> A)
        // 3. Multi-node cycles (A -> B -> C -> A)

        // Self-cycle
        let mut graph1 = TaskGraph::new();
        let self_loop = test_utils::create_task("self", vec!["self"], vec![]);
        graph1.add_task("self", self_loop).unwrap();
        graph1.add_dependency_edges().unwrap();
        assert!(graph1.has_cycles(), "Self-cycle must be detected");

        // Two-node cycle
        let mut graph2 = TaskGraph::new();
        let a_needs_b = test_utils::create_task("a", vec!["b"], vec![]);
        let b_needs_a = test_utils::create_task("b", vec!["a"], vec![]);
        graph2.add_task("a", a_needs_b).unwrap();
        graph2.add_task("b", b_needs_a).unwrap();
        graph2.add_dependency_edges().unwrap();
        assert!(graph2.has_cycles(), "Two-node cycle must be detected");

        // Three-node cycle
        let mut graph3 = TaskGraph::new();
        let x_needs_y = test_utils::create_task("x", vec!["y"], vec![]);
        let y_needs_z = test_utils::create_task("y", vec!["z"], vec![]);
        let z_needs_x = test_utils::create_task("z", vec!["x"], vec![]);
        graph3.add_task("x", x_needs_y).unwrap();
        graph3.add_task("y", y_needs_z).unwrap();
        graph3.add_task("z", z_needs_x).unwrap();
        graph3.add_dependency_edges().unwrap();
        assert!(graph3.has_cycles(), "Three-node cycle must be detected");
    }

    #[test]
    fn contract_missing_dependency_is_reported() {
        // Contract: If a task depends on a non-existent task, an error
        // should be returned with the missing task name.
        let mut graph = TaskGraph::new();
        let task = test_utils::create_task("build", vec!["nonexistent"], vec![]);
        graph.add_task("build", task).unwrap();

        let result = graph.add_dependency_edges();
        assert!(result.is_err(), "Missing dependency should be an error");

        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("nonexistent") || err.contains("not found"),
            "Error should mention the missing task name: {err}"
        );
    }
}
