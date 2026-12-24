use super::{TaskGroup, TaskNode, TaskParams, Tasks};
use cuenv_core::{Error, Result};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};

/// Parsed task path that normalizes dotted/colon-separated identifiers
#[derive(Debug, Clone, Eq, PartialEq, Serialize)]
pub struct TaskPath {
    segments: Vec<String>,
}

impl TaskPath {
    /// Parse a raw task path that may use '.' or ':' separators
    ///
    /// # Errors
    ///
    /// Returns an error when `raw` is blank, has no segments, or has a blank
    /// segment.
    pub fn parse(raw: &str) -> Result<Self> {
        if raw.trim().is_empty() {
            return Err(Error::configuration("Task name cannot be empty"));
        }

        let normalized = raw.replace(':', ".");
        let segments: Vec<String> = normalized.split('.').map(str::to_string).collect();

        // A name is its segments exactly. Leaving out an empty one or trimming
        // a blank would let `a..b`, `a.` and ` a` all mean `a.b` or `a`, in
        // some commands and not in others.
        if segments.iter().all(String::is_empty) {
            return Err(Error::configuration("Task name cannot be empty"));
        }
        for segment in &segments {
            validate_segment(segment)?;
            if segment.trim() != segment {
                return Err(Error::configuration(format!(
                    "Task name segment '{segment}' may not start or end with whitespace"
                )));
            }
        }

        Ok(Self { segments })
    }

    /// Create a new path with an additional segment appended
    ///
    /// # Errors
    ///
    /// Returns an error when `segment` is empty or contains '.' or ':'.
    pub fn join(&self, segment: &str) -> Result<Self> {
        validate_segment(segment)?;
        let mut next = self.segments.clone();
        next.push(segment.to_string());
        Ok(Self { segments: next })
    }

    /// Convert to canonical dotted representation
    #[must_use]
    pub fn canonical(&self) -> String {
        self.segments.join(".")
    }

    /// Return the underlying path segments
    #[must_use]
    pub fn segments(&self) -> &[String] {
        &self.segments
    }
}

fn validate_segment(segment: &str) -> Result<()> {
    if segment.is_empty() {
        return Err(Error::configuration("Task name segment cannot be empty"));
    }

    if segment.contains('.') || segment.contains(':') {
        return Err(Error::configuration(format!(
            "Task name segment '{segment}' may not contain '.' or ':'"
        )));
    }

    Ok(())
}

/// A task resolved through the index, with display metadata
#[derive(Debug, Clone)]
pub struct IndexedTask {
    /// Display name (with _ prefix stripped if present)
    pub name: String,
    /// Original name from CUE (may have _ prefix)
    pub original_name: String,
    /// The task definition (task, group, or sequence)
    pub node: TaskNode,
    /// Whether this entry is a task group
    pub is_group: bool,
    /// Source file where this task was defined (relative to cue.mod root)
    pub source_file: Option<String>,
}

impl IndexedTask {
    /// Whether this is a task that cannot run without arguments.
    ///
    /// Groups and sequences never need arguments themselves. The rule for a
    /// task is [`TaskParams::needs_arguments`], the one argument resolution
    /// applies.
    #[must_use]
    pub fn needs_arguments(&self) -> bool {
        match &self.node {
            TaskNode::Task(task) => task
                .params
                .as_ref()
                .is_some_and(TaskParams::needs_arguments),
            TaskNode::Group(_) | TaskNode::Sequence(_) => false,
        }
    }
}

impl Serialize for IndexedTask {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut entry = serializer.serialize_struct("IndexedTask", 6)?;
        entry.serialize_field("name", &self.name)?;
        entry.serialize_field("original_name", &self.original_name)?;
        entry.serialize_field("node", &self.node)?;
        entry.serialize_field("is_group", &self.is_group)?;
        entry.serialize_field("source_file", &self.source_file)?;
        entry.serialize_field("needs_arguments", &self.needs_arguments())?;
        entry.end()
    }
}

/// Task reference for workspace-wide task listing (used by IDE completions)
#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceTask {
    /// Project name from env.cue `name` field
    pub project: String,
    /// Task name within the project (canonical dotted path)
    pub task: String,
    /// Full task reference string in format "#project:task"
    pub task_ref: String,
    /// Task description if available
    pub description: Option<String>,
    /// Whether this is a task group
    pub is_group: bool,
}

/// Flattened index of all addressable tasks with canonical names
#[derive(Debug, Clone, Default)]
pub struct TaskIndex {
    entries: BTreeMap<String, IndexedTask>,
    /// The steps of sequences, by `name[index]`, as `cuenv task` and
    /// task-output inputs name them. Kept apart so that listings show only
    /// the sequences themselves.
    steps: BTreeMap<String, IndexedTask>,
}

impl TaskIndex {
    /// Build a canonical index from the hierarchical task map
    ///
    /// Handles:
    /// - Stripping `_` prefix from task names (CUE hidden fields for local-only tasks)
    /// - Extracting source file from task metadata
    /// - Canonicalizing nested task paths
    ///
    /// # Errors
    ///
    /// Returns an error when a task name, the name of a group child, or a
    /// dependency name is not a valid task path (see [`TaskPath::parse`] and
    /// [`TaskPath::join`]).
    pub fn build(tasks: &HashMap<String, TaskNode>) -> Result<Self> {
        let mut entries = Entries::default();

        // Hash order must not decide anything: visit the tasks in name order,
        // so that the same definitions give the same index and, when two
        // names collide, the same error.
        let mut names: Vec<&String> = tasks.keys().collect();
        names.sort();
        for name in names {
            let node = &tasks[name];
            // Strip _ prefix for display/execution name
            let (display_name, original_name) = if let Some(stripped) = name.strip_prefix('_') {
                (stripped.to_string(), name.clone())
            } else {
                (name.clone(), name.clone())
            };

            // Extract source file from task node
            let source_file = extract_source_file(node);

            let path = TaskPath::parse(&display_name)?;
            let origin = NodeOrigin {
                path: &path,
                original_name,
                source_file,
                spelled: format!("task {name:?}"),
                listing: Listing::Own,
            };
            let _ = canonicalize_node(node, &mut entries, origin)?;
        }

        let entries = entries.by_name;
        let steps = sequence_steps(entries.values());
        Ok(Self { entries, steps })
    }

    /// Resolve a raw task name (dot or colon separated) to an indexed task
    ///
    /// # Errors
    ///
    /// Returns an error when `raw` is not a valid task path, or when it names
    /// neither an indexed task nor a sequence step. The message suggests
    /// similar names and lists the available tasks.
    pub fn resolve(&self, raw: &str) -> Result<&IndexedTask> {
        let path = TaskPath::parse(raw)?;
        let canonical = path.canonical();
        if let Some(step) = self.steps.get(&canonical) {
            return Ok(step);
        }
        self.entries.get(&canonical).ok_or_else(|| {
            let available: Vec<&str> = self.entries.keys().map(String::as_str).collect();

            // Find similar task names for suggestions
            let suggestions: Vec<&str> = available
                .iter()
                .filter(|t| is_similar(&canonical, t))
                .copied()
                .collect();

            let mut msg = format!("Task '{}' not found.", canonical);

            if !suggestions.is_empty() {
                msg.push_str("\n\nDid you mean one of these?\n");
                msg.push_str(&bullet_list(&suggestions));
            }

            if !available.is_empty() {
                msg.push_str("\nAvailable tasks:\n");
                msg.push_str(&bullet_list(&available));
            }

            Error::configuration(msg)
        })
    }

    /// List all indexed tasks in deterministic order
    #[must_use]
    pub fn list(&self) -> Vec<&IndexedTask> {
        self.entries.values().collect()
    }

    /// Convert the index back into a Tasks collection keyed by canonical names
    #[must_use]
    pub fn to_tasks(&self) -> Tasks {
        let tasks = self
            .entries
            .iter()
            .map(|(name, entry)| (name.clone(), entry.node.clone()))
            .collect();

        Tasks { tasks }
    }
}

/// One `  - name` line per name.
fn bullet_list(names: &[&str]) -> String {
    names.iter().flat_map(|name| ["  - ", name, "\n"]).collect()
}

/// Extract source file from a task node
fn extract_source_file(node: &TaskNode) -> Option<String> {
    match node {
        TaskNode::Task(task) => task.source.as_ref().map(|s| s.file.clone()),
        TaskNode::Group(group) => {
            // For groups, use source from first child task
            group.children.values().next().and_then(extract_source_file)
        }
        TaskNode::Sequence(steps) => {
            // For sequences, use source from first step
            steps.first().and_then(extract_source_file)
        }
    }
}

/// Every step of the indexed sequences, named `name[index]`, nested
/// sequences included.
fn sequence_steps<'entry>(
    entries: impl Iterator<Item = &'entry IndexedTask>,
) -> BTreeMap<String, IndexedTask> {
    let mut steps = BTreeMap::new();
    let mut pending: Vec<IndexedTask> = entries
        .filter(|entry| matches!(entry.node, TaskNode::Sequence(_)))
        .cloned()
        .collect();
    while let Some(sequence) = pending.pop() {
        let TaskNode::Sequence(children) = &sequence.node else {
            continue;
        };
        for (position, child) in children.iter().enumerate() {
            let name = format!("{}[{position}]", sequence.name);
            let step = IndexedTask {
                name: name.clone(),
                original_name: format!("{}[{position}]", sequence.original_name),
                node: child.clone(),
                is_group: !matches!(child, TaskNode::Task(_)),
                source_file: extract_source_file(child).or_else(|| sequence.source_file.clone()),
            };
            if matches!(child, TaskNode::Sequence(_)) {
                pending.push(step.clone());
            }
            steps.insert(name, step);
        }
    }
    steps
}

struct NodeOrigin<'origin> {
    path: &'origin TaskPath,
    original_name: String,
    source_file: Option<String>,
    /// How the definition spells the node, for the error when two nodes
    /// end up with one name.
    spelled: String,
    listing: Listing,
}

/// Whether a node is listed under its own name.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Listing {
    Own,
    /// A step of a sequence: the sequence is listed under the name, and the
    /// step is reached as `name[index]`.
    StepOfSequence,
}

/// The listed nodes, and how each one was written.
#[derive(Default)]
struct Entries {
    by_name: BTreeMap<String, IndexedTask>,
    spelled: BTreeMap<String, String>,
}

impl Entries {
    /// List `entry` under its name.
    ///
    /// # Errors
    ///
    /// Returns an error when another node already has the name. Two tasks
    /// that are one name are not two tasks: whichever the index kept, a task
    /// that depends on the other would run a different command than the one
    /// it named, and say it succeeded.
    fn record(&mut self, entry: IndexedTask, spelled: String) -> Result<()> {
        if let Some(first) = self.spelled.get(&entry.name) {
            let place =
                |source: Option<&str>| source.map_or_else(String::new, |s| format!(" ({s})"));
            let earlier = place(
                self.by_name
                    .get(&entry.name)
                    .and_then(|first| first.source_file.as_deref()),
            );
            return Err(Error::configuration(format!(
                "Task name '{}' is ambiguous: it is written as {first}{earlier} and as {spelled}{}. \
                 Rename one of them, so that each name is one task.",
                entry.name,
                place(entry.source_file.as_deref()),
            )));
        }
        self.spelled.insert(entry.name.clone(), spelled);
        self.by_name.insert(entry.name.clone(), entry);
        Ok(())
    }
}

fn canonicalize_node(
    node: &TaskNode,
    entries: &mut Entries,
    origin: NodeOrigin<'_>,
) -> Result<TaskNode> {
    let NodeOrigin {
        path,
        original_name,
        source_file,
        spelled,
        listing,
    } = origin;
    match node {
        TaskNode::Task(task) => {
            // A task of another project carries its own dependency context, already
            // spelled by the scope that loaded it: it is not canonicalized again.
            let canon_task = if task.project_root.is_some() {
                task.as_ref().clone()
            } else {
                let mut clone = task.as_ref().clone();
                let mut canonical_deps = Vec::new();
                for dep in &task.depends_on {
                    let canonical_name = canonicalize_dep(dep.task_name())?;
                    canonical_deps.push(super::TaskDependency::from_name(canonical_name));
                }
                clone.depends_on = canonical_deps;
                clone.cleanup = task
                    .cleanup
                    .iter()
                    .map(|cleanup| {
                        canonicalize_dep(cleanup.task_name()).map(super::TaskDependency::from_name)
                    })
                    .collect::<Result<_>>()?;
                clone
            };

            if listing == Listing::Own {
                let name = path.canonical();
                entries.record(
                    IndexedTask {
                        name,
                        original_name,
                        node: TaskNode::Task(Box::new(canon_task.clone())),
                        is_group: false,
                        source_file,
                    },
                    spelled,
                )?;
            }
            Ok(TaskNode::Task(Box::new(canon_task)))
        }
        TaskNode::Group(group) => {
            let mut canon_children = HashMap::new();
            for (child_name, child_node) in &group.children {
                let child_path = path.join(child_name)?;
                // For children, extract their own source file and use display name
                let child_source = extract_source_file(child_node);
                let child_original = child_name.clone();
                let canon_child = canonicalize_node(
                    child_node,
                    entries,
                    NodeOrigin {
                        path: &child_path,
                        original_name: child_original,
                        source_file: child_source,
                        spelled: format!("child {child_name:?} of group {:?}", path.canonical()),
                        listing: Listing::Own,
                    },
                )?;
                canon_children.insert(child_name.clone(), canon_child);
            }

            let name = path.canonical();
            let node = TaskNode::Group(TaskGroup {
                type_: "group".to_string(),
                children: canon_children,
                depends_on: group.depends_on.clone(),
                max_concurrency: group.max_concurrency,
                description: group.description.clone(),
            });
            if listing == Listing::Own {
                entries.record(
                    IndexedTask {
                        name,
                        original_name,
                        node: node.clone(),
                        is_group: true,
                        source_file,
                    },
                    spelled,
                )?;
            }

            Ok(node)
        }
        TaskNode::Sequence(steps) => {
            // Preserve sequential children order; dependencies inside them remain as-is
            let mut canon_children = Vec::with_capacity(steps.len());
            for child in steps {
                // We still recurse so nested parallel groups are indexed, but we do not
                // rewrite names with numeric indices to avoid changing existing graph semantics.
                // For sequential children, extract their source file
                let child_source = extract_source_file(child);
                let canon_child = canonicalize_node(
                    child,
                    entries,
                    NodeOrigin {
                        path,
                        original_name: original_name.clone(),
                        source_file: child_source,
                        spelled: spelled.clone(),
                        listing: Listing::StepOfSequence,
                    },
                )?;
                canon_children.push(canon_child);
            }

            let name = path.canonical();
            let node = TaskNode::Sequence(canon_children);
            if listing == Listing::Own {
                entries.record(
                    IndexedTask {
                        name,
                        original_name,
                        node: node.clone(),
                        is_group: true,
                        source_file,
                    },
                    spelled,
                )?;
            }

            Ok(node)
        }
    }
}

fn canonicalize_dep(dep: &str) -> Result<String> {
    // The Go bridge now provides canonical task paths via ReferencePath(),
    // so we simply parse and normalize the dependency name.
    // No lookups needed - trust the _name injected by CUE evaluation.
    if let Some(external_ref) = dep.strip_prefix('#')
        && let Some((project_name, task_name)) = external_ref.split_once(':')
    {
        let task_path = TaskPath::parse(task_name)?.canonical();
        return Ok(format!("#{project_name}:{task_path}"));
    }

    Ok(TaskPath::parse(dep)?.canonical())
}

/// Check if two task names are similar (for typo suggestions)
fn is_similar(input: &str, candidate: &str) -> bool {
    // Exact prefix match
    if candidate.starts_with(input) || input.starts_with(candidate) {
        return true;
    }

    // Simple edit distance check for short strings
    let input_lower = input.to_lowercase();
    let candidate_lower = candidate.to_lowercase();

    // Check if they share a common prefix of at least 3 chars
    let common_prefix = input_lower
        .chars()
        .zip(candidate_lower.chars())
        .take_while(|(a, b)| a == b)
        .count();
    if common_prefix >= 3 {
        return true;
    }

    // Check Levenshtein distance for short names
    if input.len() <= 10 && candidate.len() <= 10 {
        let distance = levenshtein(&input_lower, &candidate_lower);
        return distance <= 2;
    }

    false
}

/// Simple Levenshtein distance implementation
fn levenshtein(a: &str, b: &str) -> usize {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let m = a_chars.len();
    let n = b_chars.len();

    if m == 0 {
        return n;
    }
    if n == 0 {
        return m;
    }

    let mut prev: Vec<usize> = (0..=n).collect();
    let mut curr = vec![0; n + 1];

    for i in 1..=m {
        curr[0] = i;
        for j in 1..=n {
            let cost = usize::from(a_chars[i - 1] != b_chars[j - 1]);
            curr[j] = (prev[j] + 1).min(curr[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }

    prev[n]
}

#[cfg(test)]
#[path = "index_tests.rs"]
mod tests;
