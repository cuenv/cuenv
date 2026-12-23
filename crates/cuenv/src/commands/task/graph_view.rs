//! Draw a task graph without running it: `cuenv task <name> --graph`.
//!
//! The drawing is built from the graph's own edges (`TaskGraph::dependency_edges`),
//! the ones the executor walks, so what is drawn is what runs. Output is
//! sorted, so the same graph always prints the same bytes.

use clap::ValueEnum;
use cuenv_core::Result;
use cuenv_task_exec::TaskGraph;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

/// How a task graph is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum GraphFormat {
    /// An indented tree for the terminal.
    #[default]
    Tree,
    /// Graphviz DOT.
    Dot,
    /// A Mermaid flowchart, for a pull request description or a docs page.
    Mermaid,
}

/// Which way a task graph is read from the task that was asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GraphDirection {
    /// The task and what it needs.
    #[default]
    Dependencies,
    /// The task and what needs it: what changing it can break.
    Dependents,
}

/// Whether the tasks that `--affected` would select are marked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AffectedMarks {
    /// No marks.
    #[default]
    Off,
    /// Mark each task that `--affected` selects.
    On,
}

/// What `--graph` was asked to draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GraphOptions {
    /// The drawing format.
    pub format: GraphFormat,
    /// The direction the graph is read in.
    pub direction: GraphDirection,
    /// Whether affected tasks are marked.
    pub marks: AffectedMarks,
}

/// A task graph reduced to what is drawn: tasks and the order between them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GraphView {
    nodes: BTreeSet<String>,
    /// `(task that runs first, task that waits for it)`.
    edges: BTreeSet<(String, String)>,
    marked: BTreeSet<String>,
    /// Where the tree starts, when it is not the tasks nothing waits for.
    focus: Option<BTreeSet<String>>,
}

impl GraphView {
    /// The view of `graph`, without `hidden` (the stand-in task that runs a
    /// selection by label or by `--affected`).
    ///
    /// # Errors
    ///
    /// Returns an error when the graph cannot be sorted, which means it has a
    /// dependency cycle.
    pub fn from_graph(graph: &TaskGraph, hidden: Option<&str>) -> Result<Self> {
        let nodes = graph
            .topological_sort()?
            .into_iter()
            .map(|node| node.name)
            .filter(|name| Some(name.as_str()) != hidden)
            .collect();
        let edges = graph
            .dependency_edges()
            .filter(|(first, waits)| Some(*first) != hidden && Some(*waits) != hidden)
            .map(|(first, waits)| (first.to_string(), waits.to_string()))
            .collect();
        Ok(Self {
            nodes,
            edges,
            marked: BTreeSet::new(),
            focus: None,
        })
    }

    /// The names of the tasks drawn.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.nodes.iter().map(String::as_str)
    }

    /// Mark these tasks. A name that is not drawn is ignored.
    #[must_use]
    pub fn with_marked(mut self, marked: impl IntoIterator<Item = String>) -> Self {
        self.marked = marked
            .into_iter()
            .filter(|name| self.nodes.contains(name))
            .collect();
        self
    }

    /// Keep the tasks named, and the tasks that wait for them, directly or
    /// not. A name matches a task of that name and the tasks of a group or
    /// sequence of that name (`name.child`, `name[0]`).
    ///
    /// # Errors
    ///
    /// Returns an error when no task drawn has that name.
    pub fn dependents_of(mut self, name: &str) -> Result<Self> {
        let starts: BTreeSet<String> = self
            .nodes
            .iter()
            .filter(|node| {
                node.as_str() == name
                    || node
                        .strip_prefix(name)
                        .is_some_and(|rest| rest.starts_with('.') || rest.starts_with('['))
            })
            .cloned()
            .collect();
        if starts.is_empty() {
            return Err(cuenv_core::Error::configuration(format!(
                "Task '{name}' is not in the task graph"
            )));
        }

        let mut keep = starts.clone();
        let mut pending: Vec<&str> = starts.iter().map(String::as_str).collect();
        while let Some(task) = pending.pop() {
            for (first, waits) in &self.edges {
                if first == task && keep.insert(waits.clone()) {
                    pending.push(waits);
                }
            }
        }
        self.edges
            .retain(|(first, waits)| keep.contains(first) && keep.contains(waits));
        self.marked.retain(|task| keep.contains(task));
        self.nodes = keep;
        self.focus = Some(starts);
        Ok(self)
    }

    /// The drawing.
    #[must_use]
    pub fn render(&self, format: GraphFormat) -> String {
        match format {
            GraphFormat::Tree => self.tree(),
            GraphFormat::Dot => self.dot(),
            GraphFormat::Mermaid => self.mermaid(),
        }
    }

    fn tree(&self) -> String {
        if self.nodes.is_empty() {
            return "(no tasks)\n".to_string();
        }
        // A task's children are what it needs, or, from a focus, what needs it.
        let mut children: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        let mut has_parent: BTreeSet<&str> = BTreeSet::new();
        for (first, waits) in &self.edges {
            let (parent, child) = if self.focus.is_some() {
                (first.as_str(), waits.as_str())
            } else {
                (waits.as_str(), first.as_str())
            };
            children.entry(parent).or_default().insert(child);
            has_parent.insert(child);
        }
        let roots: Vec<&str> = match &self.focus {
            Some(focus) => focus.iter().map(String::as_str).collect(),
            None => self
                .nodes
                .iter()
                .map(String::as_str)
                .filter(|node| !has_parent.contains(node))
                .collect(),
        };

        let mut writer = TreeWriter {
            view: self,
            children,
            shown: BTreeSet::new(),
            out: String::new(),
        };
        for root in roots {
            writer.write(root, &Place::root());
        }
        writer.out
    }

    fn dot(&self) -> String {
        let mut out = String::from("digraph tasks {\n  rankdir=LR;\n  node [shape=box];\n");
        for task in &self.nodes {
            let attributes = if self.marked.contains(task) {
                " [style=filled, fillcolor=\"#fde68a\"]"
            } else {
                ""
            };
            let _ = writeln!(out, "  \"{}\"{attributes};", dot_escape(&label(task)));
        }
        for (first, waits) in &self.edges {
            let _ = writeln!(
                out,
                "  \"{}\" -> \"{}\";",
                dot_escape(&label(first)),
                dot_escape(&label(waits))
            );
        }
        out.push_str("}\n");
        out
    }

    fn mermaid(&self) -> String {
        let ids: BTreeMap<&str, String> = self
            .nodes
            .iter()
            .enumerate()
            .map(|(index, task)| (task.as_str(), format!("n{index}")))
            .collect();
        let mut out = String::from("flowchart LR\n");
        for (task, id) in &ids {
            let _ = writeln!(out, "  {id}[\"{}\"]", mermaid_escape(&label(task)));
        }
        for (first, waits) in &self.edges {
            if let (Some(first), Some(waits)) = (ids.get(first.as_str()), ids.get(waits.as_str())) {
                let _ = writeln!(out, "  {first} --> {waits}");
            }
        }
        if !self.marked.is_empty() {
            out.push_str("  classDef affected fill:#fde68a,stroke:#b45309;\n");
            let marked: Vec<&str> = self
                .marked
                .iter()
                .filter_map(|task| ids.get(task.as_str()))
                .map(String::as_str)
                .collect();
            let _ = writeln!(out, "  class {} affected;", marked.join(","));
        }
        out
    }
}

/// Where a line of the tree is: what precedes it, and what precedes its
/// children.
struct Place {
    indent: String,
    line: &'static str,
    next: &'static str,
}

impl Place {
    const fn root() -> Self {
        Self {
            indent: String::new(),
            line: "",
            next: "",
        }
    }
}

struct TreeWriter<'view> {
    view: &'view GraphView,
    children: BTreeMap<&'view str, BTreeSet<&'view str>>,
    /// Tasks already drawn.
    shown: BTreeSet<&'view str>,
    out: String,
}

impl<'view> TreeWriter<'view> {
    /// Draw `task` and what is below it. A task reached again is drawn
    /// once more without what is below it, and marked `(*)`.
    fn write(&mut self, task: &'view str, place: &Place) {
        let below: Vec<&'view str> = self
            .children
            .get(task)
            .map_or_else(Vec::new, |children| children.iter().copied().collect());
        let repeated = !self.shown.insert(task);
        let mark = if self.view.marked.contains(task) {
            " [affected]"
        } else {
            ""
        };
        let again = if repeated { " (*)" } else { "" };
        // Writing to a String cannot fail.
        let _ = writeln!(
            self.out,
            "{}{}{}{mark}{again}",
            place.indent,
            place.line,
            label(task)
        );
        if repeated {
            return;
        }
        let indent = format!("{}{}", place.indent, place.next);
        for (position, child) in below.iter().enumerate() {
            let (line, next) = if position + 1 == below.len() {
                ("└── ", "    ")
            } else {
                ("├── ", "│   ")
            };
            self.write(
                child,
                &Place {
                    indent: indent.clone(),
                    line,
                    next,
                },
            );
        }
    }
}

/// A task as it is drawn: a task of another project is `project:task`.
fn label(task: &str) -> String {
    task.strip_prefix('#').unwrap_or(task).to_string()
}

fn dot_escape(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

fn mermaid_escape(text: &str) -> String {
    text.replace('"', "#quot;")
}

#[cfg(test)]
#[path = "graph_view_tests.rs"]
mod tests;
