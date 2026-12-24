//! Readiness probes and polling.

use super::{command, delay, http, log, port};
use std::time::{Duration, Instant};

use async_trait::async_trait;

/// Outcome of a single probe check.
#[derive(Debug, Clone)]
pub enum ProbeOutcome {
    /// Service is ready.
    Ready,
    /// Service is not yet ready (retry).
    NotReady,
    /// Unrecoverable probe error — stop probing.
    Fatal(String),
}

/// Trait for readiness probe implementations.
#[async_trait]
pub trait ProbeRunner: Send + Sync {
    /// Perform a single probe check.
    async fn check(&self) -> ProbeOutcome;
}

/// Configuration for the probe polling loop.
pub struct ProbeLoopConfig {
    /// Time between probe attempts.
    pub interval: Duration,
    /// Maximum time to wait for readiness.
    pub timeout: Duration,
    /// Initial delay before first probe.
    pub initial_delay: Duration,
}

/// Result of running the probe loop.
#[derive(Debug)]
pub enum ProbeLoopResult {
    /// Service became ready within timeout.
    Ready {
        /// Milliseconds from start to ready.
        after_ms: u64,
    },
    /// Readiness timed out.
    TimedOut {
        /// Milliseconds elapsed before timeout.
        after_ms: u64,
    },
    /// Fatal probe error.
    Fatal(String),
}

impl ProbeLoopConfig {
    /// This configuration with its timeout no longer than `cap`, the
    /// service's own startup limit, when it has one.
    #[must_use]
    pub fn capped_by(mut self, cap: Option<Duration>) -> Self {
        if let Some(cap) = cap {
            self.timeout = self.timeout.min(cap);
        }
        self
    }
}

/// Run a probe in a polling loop with the given configuration.
///
/// The timeout is one deadline for the whole loop: it bounds the initial
/// delay, every check and every wait between checks. A check still running
/// at the deadline is dropped (a command probe's process is killed with it)
/// and is not counted, so a slow success never makes a service ready after
/// its time was up.
pub async fn run_probe_loop(probe: &dyn ProbeRunner, config: &ProbeLoopConfig) -> ProbeLoopResult {
    let start = Instant::now();
    let deadline = tokio::time::Instant::now() + config.timeout;

    // Initial delay
    if !config.initial_delay.is_zero() {
        tokio::time::sleep_until(
            (tokio::time::Instant::now() + config.initial_delay).min(deadline),
        )
        .await;
    }

    loop {
        let attempt = tokio::time::Instant::now();
        if attempt >= deadline {
            return ProbeLoopResult::TimedOut {
                after_ms: saturating_millis(start.elapsed()),
            };
        }

        match tokio::time::timeout_at(deadline, probe.check()).await {
            Err(_elapsed) => {
                return ProbeLoopResult::TimedOut {
                    after_ms: saturating_millis(start.elapsed()),
                };
            }
            Ok(ProbeOutcome::Ready) => {
                return ProbeLoopResult::Ready {
                    after_ms: saturating_millis(start.elapsed()),
                };
            }
            Ok(ProbeOutcome::NotReady) => {
                tokio::time::sleep_until((attempt + config.interval).min(deadline)).await;
            }
            Ok(ProbeOutcome::Fatal(msg)) => {
                return ProbeLoopResult::Fatal(msg);
            }
        }
    }
}

fn saturating_millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Build a `ProbeLoopConfig` from readiness common fields.
///
/// # Errors
///
/// Returns an error if duration strings are invalid.
pub fn build_probe_config(
    interval: Option<&str>,
    timeout: Option<&str>,
    initial_delay: Option<&str>,
) -> crate::Result<ProbeLoopConfig> {
    Ok(ProbeLoopConfig {
        interval: crate::duration::parse_duration_or(interval, Duration::from_millis(500))?,
        timeout: crate::duration::parse_duration_or(timeout, Duration::from_secs(60))?,
        initial_delay: crate::duration::parse_duration_or(initial_delay, Duration::ZERO)?,
    })
}

/// Create a probe runner and config from a service's readiness configuration.
///
/// `working_dir` is the directory the service runs in: a command probe runs
/// there too, so a relative path means the same file to both.
///
/// # Errors
///
/// Returns an error if the readiness config is invalid.
pub fn create_probe(
    readiness: &cuenv_core::manifest::Readiness,
    working_dir: &std::path::Path,
) -> crate::Result<(Box<dyn ProbeRunner>, ProbeLoopConfig)> {
    match readiness {
        cuenv_core::manifest::Readiness::Port(p) => {
            let config = build_probe_config(
                p.common.interval.as_deref(),
                p.common.timeout.as_deref(),
                p.common.initial_delay.as_deref(),
            )?;
            let host = p.host.clone().unwrap_or_else(|| "127.0.0.1".to_string());
            let runner = port::PortProbe::new(host, p.port);
            Ok((Box::new(runner), config))
        }
        cuenv_core::manifest::Readiness::Http(h) => {
            let config = build_probe_config(
                h.common.interval.as_deref(),
                h.common.timeout.as_deref(),
                h.common.initial_delay.as_deref(),
            )?;
            let expected = h
                .expect_status
                .clone()
                .unwrap_or_else(|| vec![200, 201, 202, 203, 204, 205, 206]);
            let method = h.method.clone().unwrap_or_else(|| "GET".to_string());
            let runner = http::HttpProbe::new(h.url.clone(), expected, method);
            Ok((Box::new(runner), config))
        }
        cuenv_core::manifest::Readiness::Log(l) => {
            let config = build_probe_config(
                l.common.interval.as_deref(),
                l.common.timeout.as_deref(),
                l.common.initial_delay.as_deref(),
            )?;
            let source = l.source.as_deref().unwrap_or("either");
            let runner = log::LogProbe::try_new(&l.pattern, source)?;
            Ok((Box::new(runner), config))
        }
        cuenv_core::manifest::Readiness::Command(c) => {
            let config = build_probe_config(
                c.common.interval.as_deref(),
                c.common.timeout.as_deref(),
                c.common.initial_delay.as_deref(),
            )?;
            let runner = command::CommandProbe::new(
                c.command.clone(),
                c.args.clone(),
                working_dir.to_path_buf(),
            );
            Ok((Box::new(runner), config))
        }
        cuenv_core::manifest::Readiness::Delay(d) => {
            let delay = crate::duration::parse_duration(&d.delay)?;
            let config = ProbeLoopConfig {
                interval: Duration::from_millis(100),
                timeout: delay + Duration::from_secs(1),
                initial_delay: Duration::ZERO,
            };
            let runner = delay::DelayProbe::new(delay);
            Ok((Box::new(runner), config))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// Reports each outcome in turn after waiting `check_takes`.
    struct Scripted {
        check_takes: Duration,
        outcomes: Vec<ProbeOutcome>,
        calls: AtomicU32,
    }

    #[async_trait]
    impl ProbeRunner for Scripted {
        async fn check(&self) -> ProbeOutcome {
            let call = usize::try_from(self.calls.fetch_add(1, Ordering::SeqCst)).unwrap();
            tokio::time::sleep(self.check_takes).await;
            self.outcomes
                .get(call)
                .or(self.outcomes.last())
                .cloned()
                .unwrap_or(ProbeOutcome::NotReady)
        }
    }

    fn config(interval_ms: u64, timeout_ms: u64, initial_delay_ms: u64) -> ProbeLoopConfig {
        ProbeLoopConfig {
            interval: Duration::from_millis(interval_ms),
            timeout: Duration::from_millis(timeout_ms),
            initial_delay: Duration::from_millis(initial_delay_ms),
        }
    }

    fn scripted(check_takes_ms: u64, outcomes: Vec<ProbeOutcome>) -> Scripted {
        Scripted {
            check_takes: Duration::from_millis(check_takes_ms),
            outcomes,
            calls: AtomicU32::new(0),
        }
    }

    #[tokio::test]
    async fn a_check_that_succeeds_after_the_deadline_is_a_timeout() {
        let probe = scripted(400, vec![ProbeOutcome::Ready]);
        let started = Instant::now();
        let result = run_probe_loop(&probe, &config(10, 100, 0)).await;
        assert!(
            matches!(result, ProbeLoopResult::TimedOut { .. }),
            "{result:?}"
        );
        assert!(
            started.elapsed() < Duration::from_millis(350),
            "the check was not cut off"
        );
    }

    #[tokio::test]
    async fn the_reported_time_is_when_the_probe_finished() {
        let probe = scripted(150, vec![ProbeOutcome::Ready]);
        let ProbeLoopResult::Ready { after_ms } =
            run_probe_loop(&probe, &config(10, 5_000, 0)).await
        else {
            panic!("the probe was ready");
        };
        assert!(after_ms >= 140, "reported {after_ms} ms for a 150 ms check");
    }

    #[tokio::test]
    async fn an_initial_delay_beyond_the_deadline_times_out_at_the_deadline() {
        let probe = scripted(0, vec![ProbeOutcome::Ready]);
        let started = Instant::now();
        let result = run_probe_loop(&probe, &config(10, 100, 5_000)).await;
        assert!(
            matches!(result, ProbeLoopResult::TimedOut { .. }),
            "{result:?}"
        );
        assert!(started.elapsed() < Duration::from_millis(1_000));
        assert_eq!(
            probe.calls.load(Ordering::SeqCst),
            0,
            "no check after the deadline"
        );
    }

    #[tokio::test]
    async fn waiting_between_checks_stops_at_the_deadline() {
        let probe = scripted(0, vec![ProbeOutcome::NotReady]);
        let started = Instant::now();
        let result = run_probe_loop(&probe, &config(5_000, 100, 0)).await;
        assert!(
            matches!(result, ProbeLoopResult::TimedOut { .. }),
            "{result:?}"
        );
        assert!(started.elapsed() < Duration::from_millis(1_000));
    }

    #[tokio::test]
    async fn a_ready_probe_after_retries_is_ready() {
        let probe = scripted(
            0,
            vec![
                ProbeOutcome::NotReady,
                ProbeOutcome::NotReady,
                ProbeOutcome::Ready,
            ],
        );
        let result = run_probe_loop(&probe, &config(5, 5_000, 0)).await;
        assert!(
            matches!(result, ProbeLoopResult::Ready { .. }),
            "{result:?}"
        );
        assert_eq!(probe.calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn a_fatal_probe_stops_the_loop() {
        let probe = scripted(0, vec![ProbeOutcome::Fatal("no such command".into())]);
        let result = run_probe_loop(&probe, &config(5, 5_000, 0)).await;
        assert!(matches!(result, ProbeLoopResult::Fatal(_)), "{result:?}");
    }

    #[test]
    fn the_service_timeout_caps_the_probe_timeout_never_extends_it() {
        let capped = config(10, 60_000, 0).capped_by(Some(Duration::from_secs(5)));
        assert_eq!(capped.timeout, Duration::from_secs(5));
        let uncapped = config(10, 1_000, 0).capped_by(Some(Duration::from_secs(5)));
        assert_eq!(uncapped.timeout, Duration::from_secs(1));
        assert_eq!(
            config(10, 1_000, 0).capped_by(None).timeout,
            Duration::from_secs(1)
        );
    }
}
