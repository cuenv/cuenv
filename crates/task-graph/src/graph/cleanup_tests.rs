use super::{CleanupPlan, TaskGraph};
use crate::{Error, TaskNodeData};

#[derive(Clone, Debug, Default)]
struct Node {
    depends_on: Vec<String>,
    cleanup: Vec<String>,
}

impl TaskNodeData for Node {
    fn dependency_names(&self) -> impl Iterator<Item = &str> {
        self.depends_on.iter().map(String::as_str)
    }

    fn cleanup_names(&self) -> impl Iterator<Item = &str> {
        self.cleanup.iter().map(String::as_str)
    }
}

fn node(depends_on: &[&str], cleanup: &[&str]) -> Node {
    Node {
        depends_on: depends_on.iter().map(ToString::to_string).collect(),
        cleanup: cleanup.iter().map(ToString::to_string).collect(),
    }
}

fn graph(nodes: &[(&str, Node)]) -> TaskGraph<Node> {
    let mut graph = TaskGraph::new();
    for (name, task) in nodes {
        graph.add_task(name, task.clone()).unwrap();
    }
    graph.add_dependency_edges().unwrap();
    graph
}

fn names(groups: &[Vec<crate::GraphNode<Node>>]) -> Vec<Vec<&str>> {
    groups
        .iter()
        .map(|group| group.iter().map(|node| node.name.as_str()).collect())
        .collect()
}

#[test]
fn a_cleanup_is_not_part_of_the_order() {
    let graph = graph(&[
        ("up", node(&[], &[])),
        ("test", node(&["up"], &["down"])),
        ("down", node(&[], &[])),
    ]);

    assert_eq!(
        names(&graph.parallel_groups().unwrap()),
        [vec!["up"], vec!["test"]]
    );
    assert_eq!(
        graph
            .topological_sort()
            .unwrap()
            .iter()
            .map(|node| node.name.as_str())
            .collect::<Vec<_>>(),
        ["up", "test"]
    );
    assert!(graph.has_cleanups());
}

#[test]
fn a_cleanup_is_due_after_the_last_task_that_names_it_and_watches_what_they_need() {
    let graph = graph(&[
        ("up", node(&[], &[])),
        ("a", node(&["up"], &["down"])),
        ("b", node(&["a"], &["down"])),
        ("other", node(&[], &[])),
        ("down", node(&[], &[])),
    ]);

    assert_eq!(
        graph.cleanup_plan().unwrap(),
        [CleanupPlan {
            name: "down".to_string(),
            users: vec!["a".to_string(), "b".to_string()],
            due_level: 2,
            watch: vec!["a".to_string(), "b".to_string(), "up".to_string()],
        }]
    );
}

#[test]
fn a_graph_without_cleanups_plans_none() {
    let graph = graph(&[("a", node(&[], &[])), ("b", node(&["a"], &[]))]);

    assert!(!graph.has_cleanups());
    assert_eq!(graph.cleanup_plan().unwrap(), []);
    assert_eq!(
        names(&graph.parallel_groups().unwrap()),
        [vec!["a"], vec!["b"]]
    );
}

fn reason(graph: &TaskGraph<Node>) -> String {
    match graph.cleanup_plan() {
        Err(Error::InvalidCleanup { reason, .. }) => reason,
        other => panic!("expected an invalid cleanup, got {other:?}"),
    }
}

#[test]
fn a_cleanup_that_is_not_in_the_graph_is_refused() {
    let graph = graph(&[("a", node(&[], &["down"]))]);

    assert!(reason(&graph).contains("not a task of this run"));
}

#[test]
fn a_cleanup_cannot_depend_on_a_task() {
    let graph = graph(&[
        ("up", node(&[], &[])),
        ("a", node(&[], &["down"])),
        ("down", node(&["up"], &[])),
    ]);

    assert!(reason(&graph).contains("cannot depend on other tasks"));
}

#[test]
fn a_cleanup_cannot_be_a_dependency() {
    let graph = graph(&[
        ("a", node(&[], &["down"])),
        ("down", node(&[], &[])),
        ("later", node(&["down"], &[])),
    ]);

    assert!(reason(&graph).contains("is not a dependency"));
}

#[test]
fn a_cleanup_cannot_have_a_cleanup() {
    let graph = graph(&[
        ("a", node(&[], &["down"])),
        ("down", node(&[], &["after"])),
        ("after", node(&[], &[])),
    ]);

    assert!(reason(&graph).contains("cleanup of its own"));
}

#[test]
fn a_dependent_that_would_start_before_the_last_user_is_refused() {
    // `next` depends on `a`, so it waits for the cleanup; the cleanup waits
    // for `late`, which runs after `next`.
    let graph = graph(&[
        ("a", node(&[], &["down"])),
        ("next", node(&["a"], &[])),
        ("mid", node(&["next"], &[])),
        ("late", node(&["mid"], &["down"])),
        ("down", node(&[], &[])),
    ]);

    assert!(reason(&graph).contains("give each its own cleanup"));
}

#[test]
fn a_dependent_after_the_last_user_is_fine() {
    let graph = graph(&[
        ("a", node(&[], &["down"])),
        ("b", node(&[], &["down"])),
        ("next", node(&["a"], &[])),
        ("down", node(&[], &[])),
    ]);

    let plan = graph.cleanup_plan().unwrap();
    assert_eq!(plan.len(), 1);
    assert_eq!(plan[0].due_level, 0);
}
