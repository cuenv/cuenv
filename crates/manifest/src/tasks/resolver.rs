//! Task path resolution for the core task graph wrapper.

use super::{Task, TaskNode, Tasks};
use cuenv_task_graph::{TaskResolution, TaskResolver};

impl TaskResolver<Task> for Tasks {
    fn resolve(&self, name: &str) -> Option<TaskResolution<Task>> {
        let node = self.node(name)?;
        Some(node.resolution(name))
    }
}

impl Tasks {
    /// Walk a dotted/bracketed path to find the TaskNode.
    ///
    /// This method first tries a direct lookup (for flat task names like `bun.setup`),
    /// then falls back to walking the nested path structure.
    ///
    /// Examples:
    /// - `"build"` -> top-level lookup
    /// - `"build.frontend"` -> first tries `tasks["build.frontend"]`, then `tasks["build"].parallel["frontend"]`
    /// - `"build[0]"` -> first tries `tasks["build[0]"]`, then `tasks["build"].steps[0]`
    /// - `"build.frontend[0]"` -> nested: parallel then sequential
    #[must_use]
    pub fn node(&self, path: &str) -> Option<&TaskNode> {
        if let Some(task) = self.tasks.get(path) {
            return Some(task);
        }

        let segments = parse_path_segments(path)?;
        let root_segment = match segments.first()? {
            PathSegment::Name(name) => name.as_str(),
            PathSegment::Index(_) => return None,
        };

        let mut current = self.tasks.get(root_segment)?;

        for segment in &segments[1..] {
            current = match (current, segment) {
                (TaskNode::Group(group), PathSegment::Name(name)) => group.children.get(name)?,
                (TaskNode::Sequence(steps), PathSegment::Index(idx)) => steps.get(*idx)?,
                _ => return None,
            };
        }

        Some(current)
    }

    /// The node [`Self::node`] finds for `path`, to change in place.
    pub fn node_mut(&mut self, path: &str) -> Option<&mut TaskNode> {
        if self.tasks.contains_key(path) {
            return self.tasks.get_mut(path);
        }

        let segments = parse_path_segments(path)?;
        let root_segment = match segments.first()? {
            PathSegment::Name(name) => name.as_str(),
            PathSegment::Index(_) => return None,
        };

        let mut current = self.tasks.get_mut(root_segment)?;

        for segment in &segments[1..] {
            current = match (current, segment) {
                (TaskNode::Group(group), PathSegment::Name(name)) => {
                    group.children.get_mut(name)?
                }
                (TaskNode::Sequence(steps), PathSegment::Index(idx)) => steps.get_mut(*idx)?,
                _ => return None,
            };
        }

        Some(current)
    }
}

impl TaskNode {
    /// How this node, found under `name`, takes part in a task graph: as one
    /// task, or as the named children of a sequence or group.
    #[must_use]
    pub fn resolution(&self, name: &str) -> TaskResolution<Task> {
        node_to_resolution(name, self)
    }
}

fn node_to_resolution(name: &str, node: &TaskNode) -> TaskResolution<Task> {
    match node {
        TaskNode::Task(task) => TaskResolution::Single(task.as_ref().clone()),
        TaskNode::Sequence(steps) => TaskResolution::Sequential {
            children: (0..steps.len()).map(|i| format!("{name}[{i}]")).collect(),
        },
        TaskNode::Group(group) => TaskResolution::Parallel {
            children: group
                .children
                .keys()
                .map(|child| format!("{name}.{child}"))
                .collect(),
            depends_on: group
                .depends_on
                .iter()
                .map(|dependency| dependency.task_name().to_string())
                .collect(),
            max_concurrency: group.max_concurrency,
        },
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PathSegment {
    Name(String),
    Index(usize),
}

/// Split a task path into names and sequence indexes, or `None` when it is
/// not a well-formed path: an empty name (`a..b`, `.a`, `a.`), an index that
/// is not a number or is not closed (`a[x]`, `a[0`), or text right after an
/// index (`a[0]b`). A path that is not one must find no task, not the task
/// whose name is the part that parsed.
fn parse_path_segments(path: &str) -> Option<Vec<PathSegment>> {
    let mut segments = Vec::new();
    let mut name = String::new();
    let mut after_dot = false;
    let mut after_index = false;
    let mut chars = path.chars();

    while let Some(c) = chars.next() {
        match c {
            '.' => {
                if name.is_empty() && !after_index {
                    return None;
                }
                if !name.is_empty() {
                    segments.push(PathSegment::Name(std::mem::take(&mut name)));
                }
                after_dot = true;
                after_index = false;
            }
            '[' => {
                if name.is_empty() && !after_index && segments.is_empty() {
                    return None;
                }
                if !name.is_empty() {
                    segments.push(PathSegment::Name(std::mem::take(&mut name)));
                } else if after_dot {
                    return None;
                }
                segments.push(PathSegment::Index(index_segment(&mut chars)?));
                after_dot = false;
                after_index = true;
            }
            _ => {
                if after_index {
                    return None;
                }
                name.push(c);
                after_dot = false;
            }
        }
    }

    if after_dot {
        return None;
    }
    if !name.is_empty() {
        segments.push(PathSegment::Name(name));
    }
    Some(segments)
}

/// The number up to the closing `]`, or `None` when it is not one.
fn index_segment(chars: &mut std::str::Chars<'_>) -> Option<usize> {
    let mut index = String::new();
    for c in chars.by_ref() {
        if c == ']' {
            return index.parse::<usize>().ok();
        }
        index.push(c);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::{TaskDependency, TaskGroup, TaskNode};
    use std::collections::HashMap;

    fn create_task(name: &str, deps: Vec<&str>, _inputs: Vec<&str>) -> Task {
        Task {
            command: format!("echo {name}"),
            depends_on: deps.into_iter().map(TaskDependency::from_name).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn test_parse_path_segments_simple_name() {
        let segments = parse_path_segments("build");
        assert_eq!(segments, Some(vec![PathSegment::Name("build".into())]));
    }

    #[test]
    fn test_parse_path_segments_dotted() {
        let segments = parse_path_segments("build.frontend");
        assert_eq!(
            segments,
            Some(vec![
                PathSegment::Name("build".into()),
                PathSegment::Name("frontend".into()),
            ])
        );
    }

    #[test]
    fn test_parse_path_segments_indexed() {
        let segments = parse_path_segments("build[0]");
        assert_eq!(
            segments,
            Some(vec![
                PathSegment::Name("build".into()),
                PathSegment::Index(0),
            ])
        );
    }

    #[test]
    fn test_parse_path_segments_nested() {
        let segments = parse_path_segments("build.frontend[0]");
        assert_eq!(
            segments,
            Some(vec![
                PathSegment::Name("build".into()),
                PathSegment::Name("frontend".into()),
                PathSegment::Index(0),
            ])
        );
    }

    #[test]
    fn a_malformed_path_is_no_path() {
        for path in [
            "verify[xx]",
            "phase[0",
            "team[no]gate",
            "a[0]b",
            "a..b",
            ".a",
            "a.",
            "a[0].",
            "a.[0]",
            "[0]",
            "a[-1]",
            "a[]",
        ] {
            assert_eq!(parse_path_segments(path), None, "{path:?}");
        }
        assert_eq!(
            parse_path_segments("seq[1].g[0]"),
            Some(vec![
                PathSegment::Name("seq".into()),
                PathSegment::Index(1),
                PathSegment::Name("g".into()),
                PathSegment::Index(0),
            ])
        );
    }

    #[test]
    fn a_malformed_path_finds_no_task_to_read_or_change() {
        let mut tasks = Tasks::new();
        tasks.tasks.insert(
            "verify".into(),
            TaskNode::Task(Box::new(create_task("verify", vec![], vec![]))),
        );
        tasks.tasks.insert(
            "phase".into(),
            TaskNode::Sequence(vec![TaskNode::Task(Box::new(create_task(
                "step",
                vec![],
                vec![],
            )))]),
        );

        for path in ["verify[xx]", "phase[0", "verify.", ".verify", "phase[x]"] {
            assert!(tasks.node(path).is_none(), "{path:?}");
            assert!(tasks.node_mut(path).is_none(), "{path:?}");
        }
        assert!(tasks.node("verify").is_some());
        assert!(tasks.node("phase[0]").is_some());
        assert!(tasks.node("phase[1]").is_none());
    }

    #[test]
    fn test_task_resolver_single_task() {
        let task = create_task("build", vec![], vec![]);
        let mut tasks = Tasks::new();
        tasks
            .tasks
            .insert("build".into(), TaskNode::Task(Box::new(task)));

        let resolution = tasks.resolve("build");
        assert!(resolution.is_some());
        match resolution.unwrap() {
            TaskResolution::Single(task) => assert_eq!(task.command, "echo build"),
            _ => panic!("Expected Single resolution"),
        }
    }

    #[test]
    fn test_task_resolver_parallel_group() {
        let frontend = create_task("frontend", vec![], vec![]);
        let backend = create_task("backend", vec![], vec![]);

        let mut parallel_tasks = HashMap::new();
        parallel_tasks.insert("frontend".into(), TaskNode::Task(Box::new(frontend)));
        parallel_tasks.insert("backend".into(), TaskNode::Task(Box::new(backend)));

        let group = TaskGroup {
            type_: "group".to_string(),
            children: parallel_tasks,
            depends_on: vec![TaskDependency::from_name("setup")],
            description: None,
            max_concurrency: None,
        };

        let mut tasks = Tasks::new();
        tasks.tasks.insert("build".into(), TaskNode::Group(group));

        let resolution = tasks.resolve("build");
        assert!(resolution.is_some());
        match resolution.unwrap() {
            TaskResolution::Parallel {
                children,
                depends_on,
                max_concurrency,
            } => {
                assert_eq!(max_concurrency, None);
                assert_eq!(children.len(), 2);
                assert!(children.contains(&"build.frontend".to_string()));
                assert!(children.contains(&"build.backend".to_string()));
                assert_eq!(depends_on, vec!["setup"]);
            }
            _ => panic!("Expected Parallel resolution"),
        }
    }

    #[test]
    fn test_task_resolver_sequential_group() {
        let first = create_task("t1", vec![], vec![]);
        let second = create_task("t2", vec![], vec![]);

        let sequence = TaskNode::Sequence(vec![
            TaskNode::Task(Box::new(first)),
            TaskNode::Task(Box::new(second)),
        ]);

        let mut tasks = Tasks::new();
        tasks.tasks.insert("build".into(), sequence);

        let resolution = tasks.resolve("build");
        assert!(resolution.is_some());
        match resolution.unwrap() {
            TaskResolution::Sequential { children } => {
                assert_eq!(children, vec!["build[0]", "build[1]"]);
            }
            _ => panic!("Expected Sequential resolution"),
        }
    }

    #[test]
    fn test_task_resolver_nested_path() {
        let task = create_task("fe", vec![], vec![]);

        let mut parallel_tasks = HashMap::new();
        parallel_tasks.insert("frontend".into(), TaskNode::Task(Box::new(task)));

        let group = TaskGroup {
            type_: "group".to_string(),
            children: parallel_tasks,
            depends_on: vec![],
            description: None,
            max_concurrency: None,
        };

        let mut tasks = Tasks::new();
        tasks.tasks.insert("build".into(), TaskNode::Group(group));

        let resolution = tasks.resolve("build.frontend");
        assert!(resolution.is_some());
        match resolution.unwrap() {
            TaskResolution::Single(task) => assert_eq!(task.command, "echo fe"),
            _ => panic!("Expected Single resolution"),
        }
    }

    #[test]
    fn test_task_resolver_nonexistent() {
        let tasks = Tasks::new();
        assert!(tasks.resolve("nonexistent").is_none());
    }
}
