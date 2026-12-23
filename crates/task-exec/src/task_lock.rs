//! Task locks: one operating-system file lock per lock name.
//!
//! A task that declares `lock: {name: ..}` holds the lock named `name` for as
//! long as it runs, so two tasks that share a resource (a database, a port, a
//! directory) never run at once, in one invocation or in two terminals.
//!
//! The lock is an advisory `flock` on `<module root>/.cuenv/locks/<sha256 of
//! the name>.lock`. It lives under the module root and not in the cache
//! directory, because CI gives each job trust level its own cache directory
//! and a lock that moved with it would stop excluding. The kernel releases it
//! when the holder dies, so it cannot go stale. What the file holds, the task
//! and process that took it, is only there to tell a waiter who it waits for.
//!
//! Waiting polls `try_lock`, so the wait is cancellable (Ctrl-C), can time
//! out, and never parks a blocking thread.
//!
//! Limits, also in the schema: the lock names the task cuenv started, not what
//! that task left running (a daemon or container it started can outlive a
//! killed cuenv), and file systems that do not honour `flock` cannot enforce
//! it.

use std::fs::{File, TryLockError};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use cuenv_core::{Error, Result};
use cuenv_events::LockHolder;
use cuenv_manifest::tasks::TaskLock;

/// Directory under the module root that holds the lock files.
const LOCK_DIR: &str = ".cuenv/locks";
/// First pause between attempts. Doubles up to [`MAX_POLL`].
const FIRST_POLL: Duration = Duration::from_millis(25);
/// Longest pause between attempts, which bounds how late a waiter notices a
/// release.
const MAX_POLL: Duration = Duration::from_millis(250);

/// What a task asks for when it needs its lock.
#[derive(Debug, Clone, Copy)]
pub struct LockRequest<'a> {
    /// The lock the task declares.
    pub lock: &'a TaskLock,
    /// The task that wants it.
    pub task: &'a str,
    /// Module root, under which the lock file lives.
    pub module_root: &'a Path,
}

/// A held task lock. Dropping it releases the lock.
#[derive(Debug)]
pub struct HeldLock {
    file: File,
}

impl Drop for HeldLock {
    fn drop(&mut self) {
        // The record names a holder that is gone once we let go; clearing it
        // keeps a later waiter from reporting one. A forked child can inherit
        // this open file description until it execs, so unlock explicitly
        // rather than waiting for the descriptor to close.
        if let Err(error) = self.file.set_len(0) {
            tracing::debug!(%error, "could not clear the task lock record");
        }
        if let Err(error) = self.file.unlock() {
            tracing::warn!(%error, "failed to release task lock");
        }
    }
}

/// Where the lock file for `name` lives.
#[must_use]
pub fn lock_path(module_root: &Path, name: &str) -> PathBuf {
    let digest = cuenv_cas::Digest::of_bytes(name.as_bytes());
    module_root
        .join(LOCK_DIR)
        .join(format!("{}.lock", digest.hash))
}

/// Takes the task's lock, waiting for its holder to let go.
///
/// Emits one `task.waiting` event when the lock is first found taken.
///
/// # Errors
///
/// Returns an error when the lock name is empty, its `timeout` cannot be
/// parsed, the lock file cannot be created or locked, or the wait outlasts
/// `timeout`.
pub async fn acquire(request: LockRequest<'_>) -> Result<HeldLock> {
    let LockRequest {
        lock,
        task,
        module_root,
    } = request;
    if lock.name.trim().is_empty() {
        return Err(Error::configuration(format!(
            "task '{task}' declares a lock with an empty name"
        )));
    }
    let timeout = lock
        .timeout
        .as_deref()
        .map(|spec| super::executor::parse_task_duration("lock.timeout", spec))
        .transpose()?;

    let path = lock_path(module_root, &lock.name);
    let file = open_lock_file(&path)?;
    let started = Instant::now();
    let mut pause = FIRST_POLL;
    let mut announced = false;
    loop {
        match file.try_lock() {
            Ok(()) => break,
            Err(TryLockError::Error(error)) => {
                return Err(Error::io_with_path("lock task", path, error));
            }
            Err(TryLockError::WouldBlock) => {}
        }

        let holder = read_holder(&path);
        if !announced {
            announced = true;
            cuenv_events::emit_task_waiting!(task, lock.name, holder.clone());
        }
        if let Some(limit) = timeout
            && started.elapsed() >= limit
        {
            return Err(Error::execution_with_help(
                format!(
                    "task '{task}' waited {} for lock '{}'{}",
                    humantime_secs(started.elapsed()),
                    lock.name,
                    holder.map_or_default(|holder| format!(", held by {holder}")),
                ),
                "raise the lock's timeout, or stop the task that holds it",
            ));
        }
        tokio::time::sleep(pause).await;
        pause = (pause * 2).min(MAX_POLL);
    }

    record_holder(&file, task, &path);
    Ok(HeldLock { file })
}

fn open_lock_file(path: &Path) -> Result<File> {
    let dir = path.parent().unwrap_or(path);
    std::fs::create_dir_all(dir)
        .map_err(|error| Error::io_with_path("create task lock directory", dir, error))?;
    ignore_directory(dir);
    // The same file must coordinate every user, even after the last lock ends.
    File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|error| Error::io_with_path("open task lock", path, error))
}

/// Keeps lock files out of version control without touching the project's own
/// ignore rules: a `.gitignore` inside the directory that ignores everything.
fn ignore_directory(dir: &Path) {
    let ignore = dir.join(".gitignore");
    let created = File::options().write(true).create_new(true).open(&ignore);
    if let Ok(mut file) = created
        && let Err(error) = file.write_all(b"*\n")
    {
        tracing::debug!(%error, "could not write the task lock ignore file");
    }
}

fn record_holder(file: &File, task: &str, path: &Path) {
    let holder = LockHolder {
        task: task.to_owned(),
        pid: std::process::id(),
    };
    let result = serde_json::to_vec(&holder)
        .map_err(std::io::Error::other)
        .and_then(|bytes| {
            let mut handle = file;
            handle.set_len(0)?;
            handle.seek(SeekFrom::Start(0))?;
            handle.write_all(&bytes)
        });
    if let Err(error) = result {
        // The lock still excludes; only the message to a waiter is poorer.
        tracing::debug!(path = %path.display(), %error, "could not record the task lock holder");
    }
}

fn read_holder(path: &Path) -> Option<LockHolder> {
    let content = std::fs::read(path).ok()?;
    serde_json::from_slice(&content).ok()
}

fn humantime_secs(elapsed: Duration) -> String {
    format!("{:.1}s", elapsed.as_secs_f64())
}

#[cfg(test)]
#[path = "task_lock_tests.rs"]
mod tests;
