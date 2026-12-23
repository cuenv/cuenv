//! Task locks: keep tasks that share a resource from running at once.

use serde::{Deserialize, Serialize};

/// A lock a task holds while it runs.
///
/// Tasks that name the same lock never run at the same time, whether they
/// belong to one `cuenv task` invocation, two terminals, an editor and a git
/// hook. The lock is taken after the task's result cache misses and released
/// once its outputs are recorded, so a cached task never waits for it.
///
/// The lock is an operating-system file lock under the module root. The
/// kernel drops it when the holder dies, so it cannot go stale. It names the
/// task cuenv started, not whatever that task left running: a daemon or
/// container the task started can outlive a killed cuenv, and no longer holds
/// the lock.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TaskLock {
    /// Name that tasks share. Every task naming it takes the same lock.
    pub name: String,
    /// How long this task waits for the lock before it fails (e.g. "30s").
    /// It is the waiting task's own limit; tasks that share a lock may set
    /// different ones. Without it the task waits for as long as the holder
    /// runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<String>,
}
