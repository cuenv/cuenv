//! DAG export functionality for dry-run mode
//!
//! Exports the task dependency graph in JSON format for analysis and assertions.

use cuenv_task_exec::TaskGraph;
use serde::Serialize;
use std::collections::{BTreeSet, HashMap};

/// Represents an exported task dependency graph.
#[derive(Debug, Serialize)]
pub struct DagExport {
    /// All tasks in the graph with their dependencies.
    pub tasks: Vec<TaskNode>,
    /// Tasks in topologically sorted order (respecting dependencies).
    pub execution_order: Vec<String>,
    /// Tasks grouped by execution level (tasks in same group can run in parallel).
    pub parallel_groups: Vec<Vec<String>>,
    /// Tasks that run after others have ended, whatever happened to them.
    /// They are not part of the order above: each runs once, after the
    /// execution level that holds the last task naming it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cleanups: Vec<CleanupNode>,
}

/// A task that cleans up after others.
#[derive(Debug, Serialize)]
pub struct CleanupNode {
    /// The cleanup task.
    pub name: String,
    /// The tasks that name it: it runs after every one of them has ended.
    pub after: Vec<String>,
    /// The index in `parallel_groups` of the level after which it runs.
    pub after_level: usize,
}

/// A single task node in the exported DAG.
#[derive(Debug, Serialize)]
pub struct TaskNode {
    /// Task name.
    pub name: String,
    /// Names of tasks this task depends on.
    pub dependencies: Vec<String>,
    /// Task command (if available).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Task description (if available).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl DagExport {
    /// Create a `DagExport` from a `TaskGraph`.
    ///
    /// Dependencies and levels come from the graph's own edges, the ones the
    /// executor walks, so a sequence's order, a dependency on a group and an
    /// output reference all appear.
    ///
    /// # Errors
    ///
    /// Returns an error if the graph cannot be topologically sorted (e.g., contains cycles).
    pub fn from_task_graph(graph: &TaskGraph) -> Result<Self, cuenv_core::Error> {
        let sorted_nodes = graph.topological_sort().map_err(|e| {
            cuenv_core::Error::configuration(format!("Failed to sort task graph: {e}"))
        })?;

        let mut dependencies: HashMap<&str, BTreeSet<&str>> = HashMap::new();
        for (first, waiting) in graph.dependency_edges() {
            dependencies.entry(waiting).or_default().insert(first);
        }

        let tasks: Vec<TaskNode> = sorted_nodes
            .iter()
            .map(|node| TaskNode {
                name: node.name.clone(),
                dependencies: dependencies
                    .get(node.name.as_str())
                    .into_iter()
                    .flatten()
                    .map(ToString::to_string)
                    .collect(),
                command: Some(node.task.command.clone()),
                description: node.task.description.clone(),
            })
            .collect();

        let execution_order: Vec<String> = sorted_nodes.iter().map(|n| n.name.clone()).collect();

        // The levels the executor runs, not a recomputation of them.
        let parallel_groups = graph
            .parallel_groups()
            .map_err(|e| {
                cuenv_core::Error::configuration(format!("Failed to group task graph: {e}"))
            })?
            .into_iter()
            .map(|level| level.into_iter().map(|node| node.name).collect())
            .collect();

        let cleanups = graph
            .inner()
            .cleanup_plan()
            .map_err(|e| cuenv_core::Error::configuration(e.to_string()))?
            .into_iter()
            .map(|plan| CleanupNode {
                name: plan.name,
                after: plan.users,
                after_level: plan.due_level,
            })
            .collect();

        Ok(Self {
            tasks,
            execution_order,
            parallel_groups,
            cleanups,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(name: &str, depends_on: &[&str]) -> cuenv_core::tasks::TaskNode {
        cuenv_core::tasks::TaskNode::Task(Box::new(cuenv_core::tasks::Task {
            command: name.to_string(),
            depends_on: depends_on
                .iter()
                .map(|dependency| cuenv_core::tasks::TaskDependency::from_name(*dependency))
                .collect(),
            ..Default::default()
        }))
    }

    /// A cleanup is not part of the order: the export lists it apart, with
    /// the tasks it follows and the level after which it runs.
    #[test]
    fn export_lists_cleanups_apart_from_the_order() {
        use cuenv_core::tasks::{Task, TaskDependency, TaskNode, Tasks};

        let mut tasks = Tasks::new();
        tasks.tasks.insert("up".into(), command("up", &[]));
        tasks.tasks.insert("down".into(), command("down", &[]));
        tasks.tasks.insert(
            "test".into(),
            TaskNode::Task(Box::new(Task {
                command: "test".to_string(),
                depends_on: vec![TaskDependency::from_name("up")],
                cleanup: vec![TaskDependency::from_name("down")],
                ..Default::default()
            })),
        );

        let mut graph = TaskGraph::new();
        graph.build_for_task("test", &tasks).unwrap();
        let export = DagExport::from_task_graph(&graph).unwrap();

        assert_eq!(export.execution_order, ["up", "test"]);
        assert_eq!(
            export.parallel_groups,
            [vec!["up".to_string()], vec!["test".to_string()]]
        );
        assert_eq!(export.cleanups.len(), 1);
        assert_eq!(export.cleanups[0].name, "down");
        assert_eq!(export.cleanups[0].after, ["test"]);
        assert_eq!(export.cleanups[0].after_level, 1);
    }

    /// The export must say what the graph will run: every edge the executor
    /// walks, in the order it walks them.
    #[test]
    fn export_lists_the_edges_of_sequences_and_groups() {
        use cuenv_core::tasks::{TaskGroup, TaskNode, Tasks};

        let mut tasks = Tasks::new();
        tasks.tasks.insert(
            "release".into(),
            TaskNode::Sequence(vec![
                command("build", &[]),
                command("test", &[]),
                command("publish", &[]),
            ]),
        );
        tasks.tasks.insert(
            "checks".into(),
            TaskNode::Group(TaskGroup {
                type_: "group".into(),
                depends_on: Vec::new(),
                max_concurrency: None,
                description: None,
                children: [
                    ("lint".to_string(), command("lint", &[])),
                    ("fmt".to_string(), command("fmt", &[])),
                ]
                .into_iter()
                .collect(),
            }),
        );
        tasks
            .tasks
            .insert("ship".into(), command("ship", &["checks"]));

        let mut graph = TaskGraph::new();
        graph.build_for_task("release", &tasks).unwrap();
        graph.build_for_task("ship", &tasks).unwrap();
        let export = DagExport::from_task_graph(&graph).unwrap();

        let dependencies = |name: &str| -> Vec<String> {
            let mut found = export
                .tasks
                .iter()
                .find(|task| task.name == name)
                .unwrap_or_else(|| panic!("{name} is exported"))
                .dependencies
                .clone();
            found.sort();
            found
        };
        // A sequence step depends on the step before it.
        assert_eq!(dependencies("release[0]"), Vec::<String>::new());
        assert_eq!(dependencies("release[1]"), vec!["release[0]".to_string()]);
        assert_eq!(dependencies("release[2]"), vec!["release[1]".to_string()]);
        // A dependency on a group is a dependency on each of its tasks.
        assert_eq!(
            dependencies("ship"),
            vec!["checks.fmt".to_string(), "checks.lint".to_string()]
        );
        // The levels follow the edges, and so do the executor's.
        let level = |name: &str| {
            export
                .parallel_groups
                .iter()
                .position(|group| group.iter().any(|task| task == name))
                .unwrap_or_else(|| panic!("{name} is in a level"))
        };
        assert!(level("release[0]") < level("release[1]"));
        assert!(level("release[1]") < level("release[2]"));
        assert!(level("checks.lint") < level("ship"));
    }

    #[test]
    fn test_dag_export_serialization() {
        let export = DagExport {
            tasks: vec![
                TaskNode {
                    name: "build".to_string(),
                    dependencies: vec![],
                    command: Some("cargo build".to_string()),
                    description: Some("Build the project".to_string()),
                },
                TaskNode {
                    name: "test".to_string(),
                    dependencies: vec!["build".to_string()],
                    command: Some("cargo test".to_string()),
                    description: None,
                },
            ],
            execution_order: vec!["build".to_string(), "test".to_string()],
            parallel_groups: vec![vec!["build".to_string()], vec!["test".to_string()]],
            cleanups: Vec::new(),
        };

        let json = serde_json::to_string_pretty(&export).unwrap();
        assert!(json.contains("\"name\": \"build\""));
        assert!(json.contains("\"execution_order\""));
        assert!(json.contains("\"parallel_groups\""));
    }
}
