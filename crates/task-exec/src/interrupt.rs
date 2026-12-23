//! Asking a run to stop without cutting its cleanup short.
//!
//! By default an interrupt (Ctrl-C, SIGTERM, SIGHUP) ends the process: the
//! handler terminates the child processes and exits. A run that has cleanup
//! tasks to run cannot be ended that way, because the cleanups are what the
//! interrupt must not skip. So such a run *arms* itself ([`arm`]), and the
//! handler asks armed runs to stop ([`request_all`]) instead of exiting:
//!
//! 1. the first interrupt makes each armed run stop its tasks, run the
//!    cleanups that are due (each for at most [`CLEANUP_GRACE`]) and return;
//! 2. a second interrupt, which the handler treats as it always has, ends the
//!    process.
//!
//! A run that is not armed, or an interrupt that arrives before it is, ends
//! the process at once, as before.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::Notify;

/// How long one cleanup may run after an interrupt before it is cut short.
pub const CLEANUP_GRACE: Duration = Duration::from_secs(5);

/// How long running tasks have to exit on SIGTERM before they are killed.
pub const TASK_GRACE: Duration = Duration::from_secs(5);

/// What stopping an armed run also stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    /// The run's tasks are processes of this one: stopping the run
    /// terminates every child process the process registry knows.
    Processes,
    /// The run owns nothing the registry knows (a model of a run, in tests).
    Nothing,
}

#[derive(Debug)]
struct Inner {
    requested: AtomicBool,
    notify: Notify,
    reach: Reach,
}

static ARMED: Mutex<Vec<Arc<Inner>>> = Mutex::new(Vec::new());

/// A run that an interrupt stops gracefully instead of ending the process.
/// Dropping it disarms the run.
#[derive(Debug)]
pub struct Stop {
    inner: Arc<Inner>,
}

/// Arm a run of this process: an interrupt now asks it to stop, and it
/// terminates the registered child processes when it does.
#[must_use]
pub fn arm() -> Stop {
    Stop::register(Reach::Processes)
}

/// Ask every armed run to stop. Returns how many there were: when none,
/// nothing will clean up and the caller ends the process as it always has.
pub fn request_all() -> usize {
    let armed = ARMED.lock().unwrap_or_else(PoisonError::into_inner);
    for inner in armed.iter() {
        inner.requested.store(true, Ordering::SeqCst);
        inner.notify.notify_waiters();
    }
    armed.len()
}

impl Stop {
    fn register(reach: Reach) -> Self {
        let inner = Arc::new(Inner {
            requested: AtomicBool::new(false),
            notify: Notify::new(),
            reach,
        });
        ARMED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Arc::clone(&inner));
        Self { inner }
    }

    /// A run that [`request_all`] cannot reach and whose stop leaves the
    /// process registry alone: the way to stop one run in a test.
    #[must_use]
    pub fn detached() -> Self {
        Self {
            inner: Arc::new(Inner {
                requested: AtomicBool::new(false),
                notify: Notify::new(),
                reach: Reach::Nothing,
            }),
        }
    }

    /// Ask this run to stop.
    pub fn request(&self) {
        self.inner.requested.store(true, Ordering::SeqCst);
        self.inner.notify.notify_waiters();
    }

    /// Whether a stop was asked for.
    #[must_use]
    pub fn is_requested(&self) -> bool {
        self.inner.requested.load(Ordering::SeqCst)
    }

    /// Resolves once a stop is asked for.
    pub async fn requested(&self) {
        loop {
            let notified = self.inner.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_requested() {
                return;
            }
            notified.await;
        }
    }

    /// Stop the processes of this run's tasks: SIGTERM, then SIGKILL after
    /// [`TASK_GRACE`]. Does nothing for a detached run.
    pub async fn terminate_tasks(&self) {
        if self.inner.reach == Reach::Processes {
            crate::global_registry().terminate_all(TASK_GRACE).await;
        }
    }
}

impl Drop for Stop {
    fn drop(&mut self) {
        ARMED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|inner| !Arc::ptr_eq(inner, &self.inner));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_request_wakes_a_waiter_and_a_late_waiter_returns_at_once() {
        let stop = Stop::detached();
        assert!(!stop.is_requested());

        let waiter = tokio::time::timeout(Duration::from_millis(50), stop.requested()).await;
        assert!(waiter.is_err(), "nothing asked it to stop");

        stop.request();
        tokio::time::timeout(Duration::from_secs(1), stop.requested())
            .await
            .expect("a stop that was asked for is seen");
    }

    #[test]
    fn disarming_removes_the_run_and_a_detached_run_is_never_reached() {
        let detached = Stop::detached();
        let before = ARMED.lock().unwrap().len();
        let armed = Stop::register(Reach::Nothing);
        assert_eq!(ARMED.lock().unwrap().len(), before + 1);
        drop(armed);
        assert_eq!(ARMED.lock().unwrap().len(), before);
        assert!(!detached.is_requested());
    }
}
