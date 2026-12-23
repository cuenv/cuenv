//! The changed-files argument: a task's argument list that grows to the
//! files a run changed.

use serde::{Deserialize, Serialize};

/// Prefix of the placeholder that stands for the argument in `Task::args`,
/// the way `cuenv:ref:` stands for a task output.
///
/// Format: `cuenv:changed-files:<JSON array of filter patterns>`.
pub const CHANGED_FILES_PREFIX: &str = "cuenv:changed-files:";

/// What `schema.#ChangedFiles` asks for.
///
/// At run time the argument becomes one argument per file: the files that
/// changed, among the task's own inputs, that match `filter`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangedFilesArg {
    /// Patterns, relative to the task's project, that narrow the files. Empty
    /// means every input file.
    #[serde(default)]
    pub filter: Vec<String>,
}

impl ChangedFilesArg {
    /// The placeholder string stored in the task's `args`.
    #[must_use]
    pub fn to_placeholder(&self) -> String {
        // Serialising a list of strings cannot fail.
        let filter = serde_json::to_string(&self.filter).unwrap_or_else(|_| "[]".to_owned());
        format!("{CHANGED_FILES_PREFIX}{filter}")
    }

    /// Reads a placeholder back, `None` when `argument` is any other string.
    #[must_use]
    pub fn parse(argument: &str) -> Option<Self> {
        let filter = argument.strip_prefix(CHANGED_FILES_PREFIX)?;
        serde_json::from_str(filter)
            .ok()
            .map(|filter| Self { filter })
    }

    /// Reads the CUE value `schema.#ChangedFiles` evaluates to.
    #[must_use]
    pub fn from_json(value: &serde_json::Value) -> Option<Self> {
        let object = value.as_object()?;
        if object.get("cuenvChangedFiles")?.as_bool() != Some(true) {
            return None;
        }
        let filter = match object.get("filter") {
            None | Some(serde_json::Value::Null) => Vec::new(),
            Some(list) => list
                .as_array()?
                .iter()
                .map(|pattern| pattern.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()?,
        };
        Some(Self { filter })
    }
}

/// Whether any of `args` is a changed-files placeholder.
///
/// A task without one never pays for the expansion.
#[must_use]
pub fn has_changed_files(args: &[String]) -> bool {
    args.iter()
        .any(|argument| argument.starts_with(CHANGED_FILES_PREFIX))
}
