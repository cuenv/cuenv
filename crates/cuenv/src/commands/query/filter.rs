//! The filters of `cuenv query`: every one given must match.

use super::affected::AffectedBase;
use super::model::{ProjectEntry, TaskEntry};
use cuenv_core::{Error, Result};
use glob::Pattern;

/// Filters for `cuenv query projects`.
#[derive(Debug, Clone, Default)]
pub struct ProjectFilter {
    /// A glob the project's name matches.
    pub name: Option<String>,
    /// Keep projects with an affected task.
    pub affected: Option<AffectedBase>,
}

/// Filters for `cuenv query tasks`.
#[derive(Debug, Clone, Default)]
pub struct TaskFilter {
    /// A glob the project's name matches.
    pub project: Option<String>,
    /// Labels the task has all of.
    pub labels: Vec<String>,
    /// A glob the task's name matches.
    pub name: Option<String>,
    /// Keep affected tasks.
    pub affected: Option<AffectedBase>,
}

/// A glob of a filter, compiled once.
pub struct Glob(Option<Pattern>);

impl Glob {
    /// Compile `pattern`, naming `flag` when it is not a valid glob.
    ///
    /// # Errors
    ///
    /// Returns a configuration error for an invalid glob.
    pub fn new(flag: &str, pattern: Option<&str>) -> Result<Self> {
        pattern
            .map(|pattern| {
                Pattern::new(pattern).map_err(|error| {
                    Error::configuration(format!("{flag} '{pattern}' is not a valid glob: {error}"))
                })
            })
            .transpose()
            .map(Self)
    }

    /// Whether `text` matches, or there is no glob.
    #[must_use]
    pub fn matches(&self, text: &str) -> bool {
        self.0.as_ref().is_none_or(|pattern| pattern.matches(text))
    }
}

/// Whether `task` carries every label asked for.
#[must_use]
pub fn has_labels(task: &TaskEntry, labels: &[String]) -> bool {
    labels.iter().all(|label| task.labels.contains(label))
}

/// Order projects by name and then path, the order of the output.
pub fn sort_projects(projects: &mut [ProjectEntry]) {
    projects.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.path.cmp(&b.path)));
}

/// Order tasks by project, path and then task name, the order of the output.
pub fn sort_tasks(tasks: &mut [TaskEntry]) {
    tasks.sort_by(|a, b| {
        a.project
            .cmp(&b.project)
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.name.cmp(&b.name))
    });
}
