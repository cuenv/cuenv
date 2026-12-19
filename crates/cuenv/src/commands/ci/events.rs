//! `--events-fd`: the run's events, as JSON lines, on a descriptor the
//! launcher inherited to `cuenv ci`.
//!
//! A launcher that runs `cuenv ci` for someone else (a forge's CI runner)
//! reads this to show the run as it happens: the task graph each pipeline
//! plans, every task's lifecycle, cache result and output, and when the run
//! is over. Tasks never see the descriptor: it is close-on-exec before
//! anything is evaluated or spawned, and task output reaches it only as
//! events cuenv itself writes.

use std::io::Write;
use std::os::fd::OwnedFd;
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use cuenv_events::renderers::JsonRenderer;
use cuenv_events::{CiEvent, CuenvEvent, EventCategory};

/// How long the run waits for the stream to write its last events.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

/// The run's events, written to an inherited descriptor until the run ends.
pub struct EventStream {
    forwarder: tokio::task::JoinHandle<()>,
    writer: JoinHandle<()>,
}

impl EventStream {
    /// Start writing every event the run emits from now on to `fd`.
    ///
    /// Events are taken off the bus as soon as they are emitted and queued
    /// for a writer thread, so a reader that is slow for a while costs memory,
    /// not events.
    pub fn start(fd: OwnedFd) -> Option<Self> {
        let mut receiver = crate::tracing::subscribe_global_events()?;
        let (queue, events) = mpsc::channel::<CuenvEvent>();
        let forwarder = tokio::spawn(async move {
            while let Some(event) = receiver.recv().await {
                let last = is_last(&event);
                if queue.send(event).is_err() || last {
                    break;
                }
            }
        });
        let writer = std::thread::spawn(move || write_events(&events, std::fs::File::from(fd)));
        Some(Self { forwarder, writer })
    }

    /// End the stream once the run is over: announce how it ended, write
    /// what is left and close the descriptor.
    pub async fn finish(self, outcome: RunOutcome) {
        let success = matches!(outcome, RunOutcome::Succeeded);
        let _ = cuenv_events::emit(EventCategory::Ci(CiEvent::RunFinished { success }));
        if tokio::time::timeout(DRAIN_TIMEOUT, self.forwarder)
            .await
            .is_err()
        {
            ::tracing::warn!("events stream did not see the end of the run");
            return;
        }
        let writer = self.writer;
        let _ = tokio::task::spawn_blocking(move || writer.join()).await;
    }
}

/// How the run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunOutcome {
    Succeeded,
    Failed,
}

impl RunOutcome {
    pub const fn of<T, E>(run: &Result<T, E>) -> Self {
        if run.is_ok() {
            Self::Succeeded
        } else {
            Self::Failed
        }
    }
}

fn is_last(event: &CuenvEvent) -> bool {
    matches!(
        event.category,
        EventCategory::Ci(CiEvent::RunFinished { .. })
    )
}

/// Write each event as one JSON line, flushing whenever the queue is empty.
fn write_events(events: &mpsc::Receiver<CuenvEvent>, file: std::fs::File) {
    let renderer = JsonRenderer::new();
    let mut out = std::io::BufWriter::new(file);
    while let Ok(event) = events.recv() {
        if write_one(&renderer, &mut out, &event).is_err() {
            return;
        }
        while let Ok(next) = events.try_recv() {
            if write_one(&renderer, &mut out, &next).is_err() {
                return;
            }
        }
        if out.flush().is_err() {
            return;
        }
    }
}

fn write_one(
    renderer: &JsonRenderer,
    out: &mut impl Write,
    event: &CuenvEvent,
) -> std::io::Result<()> {
    renderer.render_to_writer(event, out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cuenv_events::EventSource;
    use std::io::Read;

    fn event(category: EventCategory) -> CuenvEvent {
        CuenvEvent::new(uuid::Uuid::nil(), EventSource::new("test"), category)
    }

    #[test]
    fn writes_one_json_line_per_event_and_stops_at_the_end_of_the_run() {
        let (mut read, write) = std::io::pipe().expect("pipe");
        let (queue, events) = mpsc::channel();
        queue
            .send(event(EventCategory::Ci(CiEvent::ProjectsDiscovered {
                count: 2,
            })))
            .expect("send");
        queue
            .send(event(EventCategory::Ci(CiEvent::RunFinished {
                success: true,
            })))
            .expect("send");
        drop(queue);
        write_events(&events, std::fs::File::from(OwnedFd::from(write)));

        let mut text = String::new();
        read.read_to_string(&mut text).expect("read");
        let lines: Vec<serde_json::Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).expect("json line"))
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1]["category"]["data"]["event"], "RunFinished");
        assert!(is_last(&event(EventCategory::Ci(CiEvent::RunFinished {
            success: false
        }))));
    }
}
