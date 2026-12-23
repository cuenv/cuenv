//! How a task's output is printed.

use serde::{Deserialize, Serialize};

/// How `cuenv task` and `cuenv ci` print a task's output (`outputStyle`).
///
/// This changes what the terminal shows, never what the task does: the
/// events, the cache and the exit status are the same under every style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum OutputStyle {
    /// Print each line as the task writes it.
    #[default]
    #[serde(rename = "stream")]
    Stream,
    /// Print the output together when the task ends.
    #[serde(rename = "buffer")]
    Buffer,
    /// Print the output together when the task ends, only if it failed.
    #[serde(rename = "onFailure")]
    OnFailure,
    /// Print nothing.
    #[serde(rename = "none")]
    None,
}
