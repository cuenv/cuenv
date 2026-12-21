//! `cuenv task --events-socket`: how a run is going, sent to its launcher.
//!
//! A program that starts `cuenv task` in a terminal it does not own (an editor
//! or a terminal multiplexer) cannot read the exit status. It listens on a Unix
//! socket (a named pipe on Windows) instead, and cuenv connects and writes one
//! JSON object per line. A connection is one run: a connection that ends
//! without `run_finished` is a cuenv that was killed.
//!
//! The events here are a contract with other programs, so they are their own
//! small type rather than [`cuenv_events::CuenvEvent`], which follows cuenv's
//! own renderers.
//!
//! The launcher never holds up the run: a thread does the writing, and a
//! launcher that is absent or stops reading only costs the events.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use cuenv::cli::{EXIT_INTERRUPTED, EXIT_OK};
use cuenv_events::{EventCategory, EventReceiver, SystemEvent, TaskEvent};
use serde::Serialize;

/// How long the launcher may take to read before cuenv gives up on it.
const PATIENCE: Duration = Duration::from_secs(1);

/// One line of the stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(
    tag = "event",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
enum RunEvent {
    /// Always first, before anything is evaluated.
    RunStarted {
        run_id: String,
    },
    TaskStarted {
        task: String,
    },
    /// The result comes from the cache. `TaskStarted` and `TaskFinished` follow.
    TaskCached {
        task: String,
    },
    /// Not run, because a task it depends on failed.
    TaskSkipped {
        task: String,
    },
    TaskFinished {
        task: String,
        success: bool,
        /// Absent when the task never exited, for example after a timeout.
        #[serde(skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        duration_ms: u64,
    },
    /// Always last.
    RunFinished {
        status: RunStatus,
        exit_code: i32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum RunStatus {
    Succeeded,
    Failed,
    /// Stopped by Ctrl-C.
    Interrupted,
}

impl RunStatus {
    const fn of_exit_code(exit_code: i32) -> Self {
        match exit_code {
            EXIT_OK => Self::Succeeded,
            EXIT_INTERRUPTED => Self::Interrupted,
            _ => Self::Failed,
        }
    }
}

impl RunEvent {
    /// The event a launcher is told of, if this is one.
    fn of(event: TaskEvent) -> Option<Self> {
        match event {
            TaskEvent::Started { name, .. } => Some(Self::TaskStarted { task: name }),
            TaskEvent::CacheHit { name, .. } => Some(Self::TaskCached { task: name }),
            TaskEvent::Skipped { name, .. } => Some(Self::TaskSkipped { task: name }),
            TaskEvent::Completed {
                name,
                success,
                exit_code,
                duration_ms,
                ..
            } => Some(Self::TaskFinished {
                task: name,
                success,
                exit_code,
                duration_ms,
            }),
            TaskEvent::CacheMiss { .. }
            | TaskEvent::CacheSkipped { .. }
            | TaskEvent::Queued { .. }
            | TaskEvent::Retrying { .. }
            | TaskEvent::Output { .. }
            | TaskEvent::GroupStarted { .. }
            | TaskEvent::GroupCompleted { .. } => None,
        }
    }
}

/// Where a run reports to, and as what.
#[derive(Debug)]
pub struct Launcher {
    pub socket: PathBuf,
    /// The launcher's own name for the run.
    pub run_id: String,
}

/// The stream of events of a run in progress.
#[derive(Debug)]
pub struct RunEvents {
    events: mpsc::Sender<RunEvent>,
    outcome: mpsc::Receiver<io::Result<()>>,
}

impl RunEvents {
    /// Connect to the launcher, in the background, and say that the run started.
    ///
    /// # Errors
    ///
    /// Returns an error when the writing thread cannot be started.
    pub fn start(launcher: Launcher) -> io::Result<Self> {
        let (events, queue) = mpsc::channel();
        let (report, outcome) = mpsc::channel();
        std::thread::Builder::new()
            .name("run-events".to_string())
            .spawn(move || {
                // Nobody waits for the outcome once `finish` gave up.
                let _ = report.send(send_all(&launcher, &queue));
            })?;
        Ok(Self { events, outcome })
    }

    /// A handle that adds the run's task events to the stream.
    pub fn tasks(&self) -> TaskEvents {
        TaskEvents(self.events.clone())
    }

    /// Say how the run ended.
    ///
    /// # Errors
    ///
    /// Returns an error when the launcher did not get every event.
    pub fn finish(self, exit_code: i32) -> io::Result<()> {
        // Fails when the thread already stopped, and `outcome` says why.
        let _ = self.events.send(RunEvent::RunFinished {
            status: RunStatus::of_exit_code(exit_code),
            exit_code,
        });
        self.outcome
            .recv_timeout(PATIENCE)
            .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
    }
}

/// Adds task events to the stream of a run.
#[derive(Debug)]
pub struct TaskEvents(mpsc::Sender<RunEvent>);

impl TaskEvents {
    /// Pass on the task events of `receiver` until cuenv shuts its events down.
    pub async fn forward(self, mut receiver: EventReceiver) {
        while let Some(event) = receiver.recv().await {
            let event = match event.category {
                EventCategory::Task(event) => RunEvent::of(event),
                EventCategory::System(SystemEvent::Shutdown) => return,
                _ => None,
            };
            if event.is_some_and(|event| self.0.send(event).is_err()) {
                return;
            }
        }
    }
}

/// Write the queued events up to the last one of the run.
fn send_all(launcher: &Launcher, queue: &mpsc::Receiver<RunEvent>) -> io::Result<()> {
    let mut stream = connect(&launcher.socket)?;
    let started = RunEvent::RunStarted {
        run_id: launcher.run_id.clone(),
    };
    for event in std::iter::once(started).chain(queue) {
        let mut line = serde_json::to_vec(&event)?;
        line.push(b'\n');
        stream.write_all(&line)?;
        if matches!(event, RunEvent::RunFinished { .. }) {
            break;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn connect(socket: &Path) -> io::Result<impl Write> {
    let stream = std::os::unix::net::UnixStream::connect(socket)?;
    stream.set_write_timeout(Some(PATIENCE))?;
    Ok(stream)
}

#[cfg(windows)]
fn connect(socket: &Path) -> io::Result<impl Write> {
    use std::os::windows::fs::OpenOptionsExt;

    /// The server may learn who connects, but not act as them.
    const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;
    const ERROR_PIPE_BUSY: i32 = 231;

    // Anything else would be a file, which this would write into.
    let name = socket.to_string_lossy().replace('/', r"\");
    if !name.to_ascii_lowercase().starts_with(r"\\.\pipe\") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            r"the name of a pipe starts with \\.\pipe\",
        ));
    }
    let deadline = std::time::Instant::now() + PATIENCE;
    loop {
        let opened = std::fs::OpenOptions::new()
            .write(true)
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(&name);
        match opened {
            Err(error)
                if error.raw_os_error() == Some(ERROR_PIPE_BUSY)
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            opened => return opened,
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::Read;
    use std::os::unix::net::UnixListener;

    fn start(directory: &Path) -> io::Result<RunEvents> {
        RunEvents::start(Launcher {
            socket: directory.join("events.sock"),
            run_id: "7".to_string(),
        })
    }

    #[test]
    fn says_how_a_run_ended() {
        let directory = tempfile::tempdir().expect("directory");
        let listener = UnixListener::bind(directory.path().join("events.sock")).expect("bind");
        for (exit_code, status) in [(0, "succeeded"), (3, "failed"), (130, "interrupted")] {
            let run = start(directory.path()).expect("thread");
            run.finish(exit_code).expect("finish");
            let mut text = String::new();
            let (mut stream, _) = listener.accept().expect("accept");
            stream.read_to_string(&mut text).expect("read");
            assert_eq!(
                text,
                format!(
                    "{{\"event\":\"run_started\",\"runId\":\"7\"}}\n\
                     {{\"event\":\"run_finished\",\"status\":\"{status}\",\"exitCode\":{exit_code}}}\n"
                )
            );
        }
    }

    #[test]
    fn a_launcher_that_stops_reading_does_not_hold_up_the_run() {
        let directory = tempfile::tempdir().expect("directory");
        let _listener = UnixListener::bind(directory.path().join("events.sock")).expect("bind");
        let run = start(directory.path()).expect("thread");
        let begun = std::time::Instant::now();
        // More than any socket buffer holds.
        for _ in 0..200 {
            let task = "x".repeat(100_000);
            let _ = run.events.send(RunEvent::TaskStarted { task });
        }
        assert!(run.finish(0).is_err());
        assert!(begun.elapsed() < PATIENCE * 3);
    }

    #[test]
    fn a_missing_launcher_is_reported_at_the_end() {
        let directory = tempfile::tempdir().expect("directory");
        let run = start(directory.path()).expect("thread");
        let error = run.finish(0).expect_err("no listener");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }
}
