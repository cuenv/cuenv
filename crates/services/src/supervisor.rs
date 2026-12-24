//! Per-service supervisor.
//!
//! Manages the spawn-probe-restart-shutdown lifecycle for a single service.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Child;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

#[cfg(unix)]
use libc;

use cuenv_core::manifest::Service;
use cuenv_events::{
    emit_service_failed, emit_service_output, emit_service_ready, emit_service_ready_timeout,
    emit_service_restarting, emit_service_starting, emit_service_stopped, emit_service_stopping,
    emit_stdout,
};

use crate::control::{ManualControlRequest, wait_for_control_request};
use crate::duration;
use crate::lifecycle::ServiceLifecycle;
use crate::probes::log::LogProbe;
use crate::probes::{self, ProbeLoopResult};
use crate::process::ServiceProcess;
use crate::rebuild::Rebuilder;
use crate::session::{ServiceState, SessionManager};
use crate::watcher::{ServiceWatcher, WatchEvent};

/// Result of supervisor execution.
#[derive(Debug)]
pub enum SupervisorResult {
    /// Service stopped normally (cuenv down / Ctrl-C).
    Stopped,
    /// Service failed and exhausted restart attempts.
    Failed(String),
}

/// Signal sent from the supervisor to the controller during startup.
///
/// The controller waits for a non-`Pending` value before proceeding
/// to the next dependency group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadinessOutcome {
    /// Still starting — not yet determined.
    Pending,
    /// Readiness probe passed.
    Ready,
    /// Service failed fatally during startup (exhausted restarts, probe
    /// error, spawn failure). Contains the error message.
    Failed(String),
}

/// Exponential backoff calculator.
struct ExponentialBackoff {
    initial: Duration,
    max: Duration,
    factor: f64,
    current: Duration,
}

impl ExponentialBackoff {
    fn new(initial: Duration, max: Duration, factor: f64) -> Self {
        Self {
            initial,
            max,
            factor,
            current: initial,
        }
    }

    fn next_delay(&mut self) -> Duration {
        let delay = self.current;
        let next = Duration::from_secs_f64(self.current.as_secs_f64() * self.factor);
        self.current = next.min(self.max);
        delay
    }

    fn reset(&mut self) {
        self.current = self.initial;
    }
}

/// Configuration for constructing a [`ServiceSupervisor`].
pub struct SupervisorConfig {
    /// Service name.
    pub name: String,
    /// Service definition from CUE.
    pub service: Service,
    /// Project root directory.
    pub project_root: PathBuf,
    /// Shared session manager.
    pub session: Arc<SessionManager>,
    /// Runs the service's `watch.rebuild` tasks after a watched change.
    pub rebuilder: Option<Arc<dyn Rebuilder>>,
}

/// Supervisor for a single service.
pub struct ServiceSupervisor {
    name: String,
    service: Service,
    project_root: PathBuf,
    session: Arc<SessionManager>,
    rebuilder: Option<Arc<dyn Rebuilder>>,
}

/// Parameters for a state update.
#[derive(Clone, Copy)]
pub struct StateUpdate<'state_update> {
    /// New lifecycle state.
    pub lifecycle: ServiceLifecycle,
    /// Process ID (if running).
    pub pid: Option<u32>,
    /// Exit code (if exited).
    pub exit_code: Option<i32>,
    /// Error message (if failed).
    pub error: Option<&'state_update str>,
}

#[derive(Clone, Copy)]
enum RestartTrigger {
    Manual,
    Watch,
}

impl RestartTrigger {
    fn reason(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Watch => "watch",
        }
    }

    fn counts_toward_budget(self) -> bool {
        matches!(self, Self::Watch)
    }
}

#[derive(Clone, Copy)]
struct RestartStep {
    trigger: RestartTrigger,
    current_attempt: u32,
}

enum ServiceWait {
    Exited(std::io::Result<std::process::ExitStatus>),
    Shutdown,
    Restart(RestartTrigger),
    /// Send SIGHUP to the running process (watch `on: sync`).
    Sync,
    Stop,
}

/// What ended the wait for a service's readiness probe.
enum ProbeWait {
    Probed(crate::Result<ProbeLoopResult>),
    Exited(std::io::Result<std::process::ExitStatus>),
    Stop,
}

/// What to do after a watched change once its rebuild tasks have run.
enum AfterRebuild {
    /// The rebuild succeeded, or there was none: restart or signal.
    Apply,
    /// The rebuild failed: leave the running process alone.
    Keep,
    /// Shutdown was requested while the rebuild ran.
    Shutdown,
}

fn abort_output_handles(
    stdout_handle: Option<tokio::task::JoinHandle<()>>,
    stderr_handle: Option<tokio::task::JoinHandle<()>>,
) {
    if let Some(handle) = stdout_handle {
        handle.abort();
    }
    if let Some(handle) = stderr_handle {
        handle.abort();
    }
}

/// Send SIGHUP to a running service process for in-place config reload.
///
/// On non-Unix platforms, logs a warning since SIGHUP is not available.
fn send_sighup(pid: u32, service_name: &str) {
    #[cfg(unix)]
    {
        let Ok(raw_pid) = i32::try_from(pid) else {
            warn!(service = %service_name, pid, "PID does not fit platform pid_t; skipping SIGHUP");
            return;
        };
        #[expect(
            unsafe_code,
            reason = "kill(pid, SIGHUP) sends a config-reload signal to the supervised process"
        )]
        // SAFETY: SIGHUP is sent to the supervised child process, which was
        // spawned by this supervisor and whose PID is still valid at this point
        // (we hold `child` which owns the process handle).
        let result = unsafe { libc::kill(raw_pid, libc::SIGHUP) };
        if result != 0 {
            warn!(
                service = %service_name,
                pid,
                error = %std::io::Error::last_os_error(),
                "Failed to send SIGHUP"
            );
        } else {
            debug!(service = %service_name, pid, "Sent SIGHUP for config reload");
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        warn!(
            service = %service_name,
            "watch.on: sync is not supported on this platform; SIGHUP unavailable"
        );
    }
}

/// Write one line of service output to the service's log file.
///
/// There is no session to write to when the service opted out with
/// `logs.persist: false`, and then nothing is written.
/// The line is redacted first: the file outlives the process and is read by
/// other `cuenv` invocations, so a registered secret never reaches it. A
/// failed write is reported without the line.
fn persist_log_line(session: Option<&SessionManager>, name: &str, plain: &str) {
    let Some(session) = session else {
        return;
    };
    let redacted = cuenv_events::redact(plain);
    if let Err(error) = session.append_log(name, &redacted) {
        debug!(service = name, %error, "failed to write a service log line");
    }
}

impl ServiceSupervisor {
    /// Create a new supervisor from configuration.
    #[must_use]
    pub fn new(config: SupervisorConfig) -> Self {
        Self {
            name: config.name,
            service: config.service,
            project_root: config.project_root,
            session: config.session,
            rebuilder: config.rebuilder,
        }
    }

    /// Run the service's `watch.rebuild` tasks after a watched change. A
    /// failed rebuild is reported and leaves the running process alone.
    async fn rebuild_after_change(&self, shutdown: &CancellationToken) -> AfterRebuild {
        let has_rebuild = self
            .service
            .watch
            .as_ref()
            .and_then(|watch| watch.rebuild.as_ref())
            .is_some_and(|tasks| !tasks.is_empty());
        if !has_rebuild {
            return AfterRebuild::Apply;
        }
        let Some(rebuilder) = &self.rebuilder else {
            warn!(service = %self.name, "watch.rebuild is set but nothing can run it here");
            emit_stdout!(format!(
                "Service '{}': watch.rebuild cannot run here; keeping the running process",
                self.name
            ));
            return AfterRebuild::Keep;
        };
        tokio::select! {
            result = rebuilder.rebuild(&self.name) => match result {
                Ok(()) => AfterRebuild::Apply,
                Err(error) => {
                    warn!(service = %self.name, %error, "watch.rebuild failed");
                    emit_stdout!(format!(
                        "Service '{}': rebuild failed, keeping the running process: {error}",
                        self.name
                    ));
                    AfterRebuild::Keep
                }
            },
            () = shutdown.cancelled() => AfterRebuild::Shutdown,
        }
    }

    /// Run the supervisor loop.
    ///
    /// Spawns the service process, runs readiness probes, handles restarts,
    /// and responds to file watcher events. Returns when the service reaches
    /// a terminal state or the shutdown token is cancelled.
    ///
    /// The `readiness_tx` watch channel is used to signal the controller
    /// when this service becomes ready or fails permanently during startup.
    pub async fn run(
        &self,
        shutdown: CancellationToken,
        readiness_tx: watch::Sender<ReadinessOutcome>,
    ) -> SupervisorResult {
        let restart_policy = self.service.restart.as_ref();
        let mode = restart_policy
            .and_then(|r| r.mode.as_deref())
            .unwrap_or("onFailure");
        let max_restarts = restart_policy.and_then(|r| r.max_restarts).unwrap_or(5);
        let window = restart_policy
            .and_then(|r| r.window.as_deref())
            .and_then(|w| duration::parse_duration(w).ok())
            .unwrap_or(Duration::from_secs(60));

        let backoff_config = restart_policy.and_then(|r| r.backoff.as_ref());
        let mut backoff = ExponentialBackoff::new(
            backoff_config
                .and_then(|b| b.initial.as_deref())
                .and_then(|s| duration::parse_duration(s).ok())
                .unwrap_or(Duration::from_secs(1)),
            backoff_config
                .and_then(|b| b.max.as_deref())
                .and_then(|s| duration::parse_duration(s).ok())
                .unwrap_or(Duration::from_secs(30)),
            backoff_config.and_then(|b| b.factor).unwrap_or(2.0),
        );

        let mut restart_history: VecDeque<Instant> = VecDeque::new();
        let mut attempt: u32 = 0;
        let mut has_signaled_readiness = false;

        // Set up file watcher if configured
        let (watch_tx, mut watch_rx) = mpsc::channel::<WatchEvent>(16);
        let _watcher = self.service.watch.as_ref().and_then(|w| {
            let debounce = w
                .debounce
                .as_deref()
                .and_then(|d| duration::parse_duration(d).ok())
                .unwrap_or(Duration::from_millis(200));
            let ignore = w.ignore.clone().unwrap_or_default();
            ServiceWatcher::start(
                &self.project_root,
                crate::watcher::WatchOptions {
                    watch_paths: &w.paths,
                    ignore_patterns: &ignore,
                    debounce,
                },
                watch_tx,
            )
            .ok()
        });

        'supervise: loop {
            if shutdown.is_cancelled() {
                return SupervisorResult::Stopped;
            }

            // Check restart budget
            let now = Instant::now();
            restart_history.retain(|t| now.duration_since(*t) < window);
            if restart_history.len() >= max_restarts as usize && attempt > 0 {
                let msg = format!(
                    "exceeded {max_restarts} restarts within {}s",
                    window.as_secs()
                );
                emit_service_failed!(&self.name, &msg);
                self.log_state_update(StateUpdate {
                    lifecycle: ServiceLifecycle::Failed,
                    pid: None,
                    exit_code: None,
                    error: Some(&msg),
                });
                if !has_signaled_readiness {
                    let _ = readiness_tx.send(ReadinessOutcome::Failed(msg.clone()));
                }
                return SupervisorResult::Failed(msg);
            }

            // Spawn the service process
            emit_service_starting!(&self.name, self.process().command_display());
            self.log_state_update(StateUpdate {
                lifecycle: ServiceLifecycle::Starting,
                pid: None,
                exit_code: None,
                error: None,
            });

            let spawn_result = self.process().spawn().await;
            let mut child = match spawn_result {
                Ok(c) => c,
                Err(e) => {
                    let msg = format!("failed to spawn: {e}");
                    emit_service_failed!(&self.name, &msg);
                    self.log_state_update(StateUpdate {
                        lifecycle: ServiceLifecycle::Failed,
                        pid: None,
                        exit_code: None,
                        error: Some(&msg),
                    });
                    if !has_signaled_readiness {
                        let _ = readiness_tx.send(ReadinessOutcome::Failed(msg.clone()));
                    }
                    return SupervisorResult::Failed(msg);
                }
            };

            let pid = child.id();
            self.log_state_update(StateUpdate {
                lifecycle: ServiceLifecycle::Starting,
                pid,
                exit_code: None,
                error: None,
            });

            // Set up output streaming
            let stdout = child.stdout.take();
            let stderr = child.stderr.take();

            // Create log probe if needed
            let log_probe = self.service.readiness.as_ref().and_then(|r| match r {
                cuenv_core::manifest::Readiness::Log(l) => {
                    let source = l.source.as_deref().unwrap_or("either");
                    LogProbe::try_new(&l.pattern, source).ok()
                }
                _ => None,
            });

            let log_probe = Arc::new(log_probe);
            let persist_logs =
                self.service.logs.as_ref().and_then(|logs| logs.persist) != Some(false);

            // Stream stdout
            let name_clone = self.name.clone();
            let session_clone = Arc::clone(&self.session);
            let log_probe_stdout = Arc::clone(&log_probe);
            let stdout_handle = stdout.map(|stdout| {
                tokio::spawn(async move {
                    let reader = BufReader::new(stdout);
                    let mut lines = reader.lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        emit_service_output!(&name_clone, "stdout", &line);
                        // The renderer decides on colour; the log file and the
                        // log probe see the text alone.
                        let plain = cuenv_events::strip_color_codes(&line);
                        persist_log_line(
                            persist_logs.then_some(&*session_clone),
                            &name_clone,
                            &plain,
                        );
                        if let Some(ref probe) = *log_probe_stdout {
                            probe.feed_line(&plain, "stdout").await;
                        }
                    }
                })
            });

            // Stream stderr
            let name_clone = self.name.clone();
            let session_clone = Arc::clone(&self.session);
            let log_probe_stderr = Arc::clone(&log_probe);
            let stderr_handle = stderr.map(|stderr| {
                tokio::spawn(async move {
                    let reader = BufReader::new(stderr);
                    let mut lines = reader.lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        emit_service_output!(&name_clone, "stderr", &line);
                        // The renderer decides on colour; the log file and the
                        // log probe see the text alone.
                        let plain = cuenv_events::strip_color_codes(&line);
                        persist_log_line(
                            persist_logs.then_some(&*session_clone),
                            &name_clone,
                            &plain,
                        );
                        if let Some(ref probe) = *log_probe_stderr {
                            probe.feed_line(&plain, "stderr").await;
                        }
                    }
                })
            });

            // Run readiness probe.
            // For log probes, reuse the shared `log_probe` instance that receives
            // fed lines from the output handlers — `create_probe` would construct a
            // separate instance whose `matched` flag is never set.
            // A process that exits while its probe is still running is not
            // waiting to become ready: its exit is handled below, by its
            // restart policy, instead of after the probe times out.
            let mut exited_before_ready = None;
            let ready = if let Some(ref readiness) = self.service.readiness {
                let startup_cap = match self.service.timeout.as_deref() {
                    Some(raw) => match crate::duration::parse_duration(raw) {
                        Ok(cap) => Some(cap),
                        Err(error) => {
                            let msg = format!("invalid service timeout: {error}");
                            emit_service_failed!(&self.name, &msg);
                            self.log_state_update(StateUpdate {
                                lifecycle: ServiceLifecycle::Failed,
                                pid,
                                exit_code: None,
                                error: Some(&msg),
                            });
                            if !has_signaled_readiness {
                                let _ = readiness_tx.send(ReadinessOutcome::Failed(msg.clone()));
                            }
                            let _ = self.process().stop(&mut child).await;
                            return SupervisorResult::Failed(msg);
                        }
                    },
                    None => None,
                };
                let probing = async {
                    if let Some(ref shared_probe) = *log_probe {
                        // Log probe: build config from common fields, run against the shared instance
                        match probes::build_probe_config(
                            readiness
                                .common_fields()
                                .and_then(|c| c.interval.as_deref()),
                            readiness.common_fields().and_then(|c| c.timeout.as_deref()),
                            readiness
                                .common_fields()
                                .and_then(|c| c.initial_delay.as_deref()),
                        ) {
                            Ok(config) => {
                                let config = config.capped_by(startup_cap);
                                Ok(probes::run_probe_loop(shared_probe, &config).await)
                            }
                            Err(e) => Err(e),
                        }
                    } else {
                        // Non-log probes: create_probe is fine
                        match probes::create_probe(readiness, &self.process().working_dir()) {
                            Ok((probe, config)) => {
                                let config = config.capped_by(startup_cap);
                                Ok(probes::run_probe_loop(probe.as_ref(), &config).await)
                            }
                            Err(e) => Err(e),
                        }
                    }
                };
                // Shutdown and a manual stop end the wait too: a probe that has
                // minutes left to run must not hold up `cuenv down` or Ctrl-C.
                let probe_wait = tokio::select! {
                    result = probing => ProbeWait::Probed(result),
                    status = child.wait() => ProbeWait::Exited(status),
                    () = shutdown.cancelled() => ProbeWait::Stop,
                    () = wait_for_control_request(
                        self.session.as_ref(),
                        &self.name,
                        ManualControlRequest::Stop,
                    ) => ProbeWait::Stop,
                };
                let probe_result = match probe_wait {
                    ProbeWait::Probed(result) => Some(result),
                    ProbeWait::Exited(status) => {
                        exited_before_ready = Some(status);
                        None
                    }
                    ProbeWait::Stop => {
                        self.stop_running_process(&mut child).await;
                        abort_output_handles(stdout_handle, stderr_handle);
                        if !has_signaled_readiness {
                            let _ = readiness_tx.send(ReadinessOutcome::Failed(
                                "stopped before it was ready".to_string(),
                            ));
                        }
                        return SupervisorResult::Stopped;
                    }
                };

                match probe_result {
                    None => false,
                    Some(Ok(ProbeLoopResult::Ready { after_ms })) => {
                        emit_service_ready!(&self.name, after_ms);
                        true
                    }
                    Some(Ok(ProbeLoopResult::TimedOut { after_ms })) => {
                        let msg = format!("readiness probe timed out after {after_ms}ms");
                        emit_service_ready_timeout!(&self.name, after_ms);
                        self.log_state_update(StateUpdate {
                            lifecycle: ServiceLifecycle::Failed,
                            pid,
                            exit_code: None,
                            error: Some(&msg),
                        });
                        if !has_signaled_readiness {
                            let _ = readiness_tx.send(ReadinessOutcome::Failed(msg.clone()));
                        }
                        let _ = self.process().stop(&mut child).await;
                        return SupervisorResult::Failed(msg);
                    }
                    Some(Ok(ProbeLoopResult::Fatal(msg))) => {
                        emit_service_failed!(&self.name, &msg);
                        self.log_state_update(StateUpdate {
                            lifecycle: ServiceLifecycle::Failed,
                            pid,
                            exit_code: None,
                            error: Some(&msg),
                        });
                        if !has_signaled_readiness {
                            let _ = readiness_tx.send(ReadinessOutcome::Failed(msg.clone()));
                        }
                        let _ = self.process().stop(&mut child).await;
                        return SupervisorResult::Failed(msg);
                    }
                    Some(Err(e)) => {
                        let msg = format!("probe creation failed: {e}");
                        emit_service_failed!(&self.name, &msg);
                        self.log_state_update(StateUpdate {
                            lifecycle: ServiceLifecycle::Failed,
                            pid,
                            exit_code: None,
                            error: Some(&msg),
                        });
                        if !has_signaled_readiness {
                            let _ = readiness_tx.send(ReadinessOutcome::Failed(msg.clone()));
                        }
                        let _ = self.process().stop(&mut child).await;
                        return SupervisorResult::Failed(msg);
                    }
                }
            } else {
                // No readiness probe — consider immediately ready
                emit_service_ready!(&self.name, 0_u64);
                true
            };

            if ready {
                backoff.reset();
                self.log_state_update(StateUpdate {
                    lifecycle: ServiceLifecycle::Ready,
                    pid,
                    exit_code: None,
                    error: None,
                });
                if !has_signaled_readiness {
                    let _ = readiness_tx.send(ReadinessOutcome::Ready);
                    has_signaled_readiness = true;
                }
            }

            let watch_on = self
                .service
                .watch
                .as_ref()
                .and_then(|w| w.on.as_deref())
                .unwrap_or("restart");

            // Wait for process exit, shutdown, file watcher, or a manual
            // control request queued by `cuenv down` / `cuenv restart`. A
            // `watch.on: "sync"` change signals the running process in place
            // and keeps waiting on the same child.
            let exit_status = if let Some(status) = exited_before_ready {
                abort_output_handles(stdout_handle, stderr_handle);
                status
            } else {
                loop {
                    let wait = tokio::select! {
                        status = child.wait() => ServiceWait::Exited(status),
                        () = shutdown.cancelled() => ServiceWait::Shutdown,
                        Some(watch_event) = watch_rx.recv() => {
                            let changed: Vec<String> = watch_event.paths.iter()
                                .map(|p| p.to_string_lossy().into_owned())
                                .collect();
                            cuenv_events::emit_service_watch!(&self.name, &changed);
                            match self.rebuild_after_change(&shutdown).await {
                                AfterRebuild::Apply if watch_on == "sync" => ServiceWait::Sync,
                                AfterRebuild::Apply => ServiceWait::Restart(RestartTrigger::Watch),
                                AfterRebuild::Keep => continue,
                                AfterRebuild::Shutdown => ServiceWait::Shutdown,
                            }
                        }
                        () = wait_for_control_request(
                            self.session.as_ref(),
                            &self.name,
                            ManualControlRequest::Restart,
                        ) => {
                            ServiceWait::Restart(RestartTrigger::Manual)
                        }
                        () = wait_for_control_request(
                            self.session.as_ref(),
                            &self.name,
                            ManualControlRequest::Stop,
                        ) => ServiceWait::Stop,
                    };

                    match wait {
                        ServiceWait::Exited(status) => {
                            abort_output_handles(stdout_handle, stderr_handle);
                            break status;
                        }
                        ServiceWait::Shutdown | ServiceWait::Stop => {
                            self.stop_running_process(&mut child).await;
                            abort_output_handles(stdout_handle, stderr_handle);
                            return SupervisorResult::Stopped;
                        }
                        ServiceWait::Sync => {
                            // SIGHUP asks the process to reload in place. No
                            // restart counter increment: the process keeps running.
                            if let Some(pid) = child.id() {
                                send_sighup(pid, &self.name);
                            }
                        }
                        ServiceWait::Restart(trigger) => {
                            attempt = self
                                .restart_running_process(
                                    &mut child,
                                    RestartStep {
                                        trigger,
                                        current_attempt: attempt,
                                    },
                                    &mut restart_history,
                                )
                                .await;
                            abort_output_handles(stdout_handle, stderr_handle);
                            continue 'supervise;
                        }
                    }
                }
            };

            let exit_code = exit_status.ok().and_then(|s| s.code());
            emit_service_stopped!(&self.name, exit_code);

            // Decide whether to restart
            let should_restart = match mode {
                "never" => false,
                "always" => true,
                "unlessStopped" => !shutdown.is_cancelled(),
                _ => {
                    // "onFailure" (default)
                    exit_code.is_none_or(|c| c != 0)
                }
            };

            if should_restart && !shutdown.is_cancelled() {
                restart_history.push_back(Instant::now());
                attempt += 1;
                emit_service_restarting!(&self.name, "crashed", attempt);
                self.log_state_update(StateUpdate {
                    lifecycle: ServiceLifecycle::Restarting,
                    pid: None,
                    exit_code: None,
                    error: None,
                });

                let delay = backoff.next_delay();
                debug!(
                    service = %self.name,
                    attempt,
                    delay_ms = delay.as_millis(),
                    "Backing off before restart"
                );
                tokio::time::sleep(delay).await;
            } else {
                if exit_code.is_none_or(|c| c != 0) {
                    let msg = format!(
                        "exited with code {}",
                        exit_code.map_or("signal".to_string(), |c| c.to_string())
                    );
                    emit_service_failed!(&self.name, &msg);
                    self.log_state_update(StateUpdate {
                        lifecycle: ServiceLifecycle::Failed,
                        pid: None,
                        exit_code,
                        error: Some(&msg),
                    });
                    if !has_signaled_readiness {
                        let _ = readiness_tx.send(ReadinessOutcome::Failed(msg.clone()));
                    }
                    return SupervisorResult::Failed(msg);
                }
                self.log_state_update(StateUpdate {
                    lifecycle: ServiceLifecycle::Stopped,
                    pid: None,
                    exit_code,
                    error: None,
                });
                return SupervisorResult::Stopped;
            }
        }
    }

    async fn stop_running_process(&self, child: &mut Child) {
        emit_service_stopping!(&self.name);
        self.log_state_update(StateUpdate {
            lifecycle: ServiceLifecycle::Stopping,
            pid: child.id(),
            exit_code: None,
            error: None,
        });
        let exit_code = self.process().stop(child).await;
        self.log_state_update(StateUpdate {
            lifecycle: ServiceLifecycle::Stopped,
            pid: None,
            exit_code,
            error: None,
        });
    }

    async fn restart_running_process(
        &self,
        child: &mut Child,
        step: RestartStep,
        restart_history: &mut VecDeque<Instant>,
    ) -> u32 {
        let next_attempt = step.current_attempt + 1;
        emit_service_restarting!(&self.name, step.trigger.reason(), next_attempt);
        self.log_state_update(StateUpdate {
            lifecycle: ServiceLifecycle::Restarting,
            pid: None,
            exit_code: None,
            error: None,
        });
        let _ = self.process().stop(child).await;
        if step.trigger.counts_toward_budget() {
            restart_history.push_back(Instant::now());
            return next_attempt;
        }
        step.current_attempt
    }

    fn process(&self) -> ServiceProcess<'_> {
        ServiceProcess::new(&self.name, &self.service, &self.project_root)
    }

    /// Update state with a warning log on failure (instead of silently swallowing).
    fn log_state_update(&self, update: StateUpdate<'_>) {
        if let Err(e) = self.update_state(&update) {
            warn!(
                service = %self.name,
                lifecycle = %update.lifecycle,
                error = %e,
                "Failed to persist service state"
            );
        }
    }

    fn update_state(&self, update: &StateUpdate<'_>) -> crate::Result<()> {
        // Try to read existing state to preserve accumulated fields
        let existing = self.session.read_service(&self.name).ok();

        let state = ServiceState {
            name: self.name.clone(),
            lifecycle: update.lifecycle,
            pid: update.pid,
            started_at: existing
                .as_ref()
                .and_then(|s| s.started_at)
                .or(Some(chrono::Utc::now())),
            ready_at: if update.lifecycle == ServiceLifecycle::Ready {
                Some(chrono::Utc::now())
            } else {
                existing.as_ref().and_then(|s| s.ready_at)
            },
            restarts: existing.as_ref().map_or(0, |s| {
                if update.lifecycle == ServiceLifecycle::Restarting {
                    s.restarts + 1
                } else {
                    s.restarts
                }
            }),
            exit_code: update.exit_code,
            error: update.error.map(String::from),
            ports: self.service.ports.clone(),
        };
        self.session.update_service(&state)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use cuenv_core::manifest::{Entrypoint, Script, ServiceWatch};

    /// A registered secret never reaches the log file, and a service that
    /// opted out of persistence gets no log file at all.
    #[test]
    fn log_lines_are_redacted_and_honour_the_opt_out() {
        let project = tempfile::tempdir().unwrap();
        let session = SessionManager::create(project.path(), "log-test").unwrap();
        cuenv_events::register_secret("service-log-marker-8f31");

        persist_log_line(Some(&session), "api", "token=service-log-marker-8f31 ready");
        let logged = std::fs::read_to_string(session.log_path("api")).unwrap();
        assert!(!logged.contains("service-log-marker-8f31"), "{logged}");
        assert!(logged.contains("ready"), "{logged}");

        persist_log_line(None, "quiet", "token=service-log-marker-8f31");
        assert!(!session.log_path("quiet").exists());
    }

    fn line_count(path: &std::path::Path) -> usize {
        std::fs::read_to_string(path).map_or(0, |content| content.lines().count())
    }

    async fn wait_for_lines(path: &std::path::Path, expected: usize) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while line_count(path) < expected && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// A `watch.on: "sync"` change must signal the running process in place
    /// instead of spawning a second copy next to it.
    #[tokio::test]
    async fn sync_watch_signals_without_respawning() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let trigger = root.join("trigger.txt");
        std::fs::write(&trigger, "initial").unwrap();
        let starts = root.join("starts.log");
        let hups = root.join("hups.log");

        let service = Service {
            entrypoint: Entrypoint::Script(Script {
                script: format!(
                    "echo start >> '{}'; trap \"echo hup >> '{}'\" HUP; \
                     while true; do sleep 0.05; done",
                    starts.display(),
                    hups.display()
                ),
                script_shell: None,
                shell_options: None,
            }),
            watch: Some(ServiceWatch {
                paths: vec!["trigger.txt".to_string()],
                ignore: None,
                debounce: Some("50ms".to_string()),
                on: Some("sync".to_string()),
                rebuild: None,
            }),
            ..Service::default()
        };
        let session = Arc::new(SessionManager::create(root, "sync-test").unwrap());
        let supervisor = ServiceSupervisor::new(SupervisorConfig {
            name: "reloader".to_string(),
            service,
            project_root: root.to_path_buf(),
            session,
            rebuilder: None,
        });

        let shutdown = CancellationToken::new();
        let (readiness_tx, _readiness_rx) = watch::channel(ReadinessOutcome::Pending);
        let run = {
            let shutdown = shutdown.clone();
            tokio::spawn(async move { supervisor.run(shutdown, readiness_tx).await })
        };

        wait_for_lines(&starts, 1).await;
        assert_eq!(line_count(&starts), 1, "service should start once");

        std::fs::write(&trigger, "changed").unwrap();
        wait_for_lines(&hups, 1).await;
        assert!(line_count(&hups) >= 1, "sync change should send SIGHUP");

        // Give a wrongly respawned copy time to record its start.
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(line_count(&starts), 1, "sync change must not respawn");

        shutdown.cancel();
        assert!(matches!(run.await.unwrap(), SupervisorResult::Stopped));
    }
    /// A process that exits while its probe is still running fails the
    /// service at once, with its exit code, instead of after the probe's
    /// whole timeout.
    #[tokio::test]
    async fn a_process_that_exits_before_it_is_ready_fails_with_its_exit_code() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let service = Service {
            entrypoint: Entrypoint::Script(Script {
                script: "exit 9".to_string(),
                script_shell: None,
                shell_options: None,
            }),
            readiness: Some(cuenv_core::manifest::Readiness::Port(
                cuenv_core::manifest::ReadinessPort {
                    common: cuenv_core::manifest::ReadinessCommon {
                        interval: Some("50ms".to_string()),
                        timeout: Some("60s".to_string()),
                        initial_delay: None,
                    },
                    // Nothing listens here, so the probe could only time out.
                    port: 1,
                    host: None,
                },
            )),
            restart: Some(cuenv_core::manifest::RestartPolicy {
                mode: Some("never".to_string()),
                backoff: None,
                max_restarts: None,
                window: None,
            }),
            ..Service::default()
        };
        let session = Arc::new(SessionManager::create(root, "early-exit-test").unwrap());
        let supervisor = ServiceSupervisor::new(SupervisorConfig {
            name: "crasher".to_string(),
            service,
            project_root: root.to_path_buf(),
            session,
            rebuilder: None,
        });

        let (readiness_tx, mut readiness_rx) = watch::channel(ReadinessOutcome::Pending);
        let result = tokio::time::timeout(
            Duration::from_secs(20),
            supervisor.run(CancellationToken::new(), readiness_tx),
        )
        .await
        .expect("the supervisor must not wait out the 60s probe");

        let SupervisorResult::Failed(message) = result else {
            panic!("a service that exited with 9 failed");
        };
        assert!(message.contains("exited with code 9"), "{message}");
        let outcome = readiness_rx.borrow_and_update().clone();
        assert!(
            matches!(&outcome, ReadinessOutcome::Failed(message) if message.contains("code 9")),
            "{outcome:?}"
        );
    }

    /// Fails its first rebuild and succeeds afterwards, counting each one.
    struct FlakyRebuilder {
        calls: std::sync::atomic::AtomicUsize,
    }

    impl Rebuilder for FlakyRebuilder {
        fn rebuild<'rebuild>(
            &'rebuild self,
            service: &'rebuild str,
        ) -> crate::rebuild::RebuildFuture<'rebuild> {
            Box::pin(async move {
                assert_eq!(service, "api");
                let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if call == 0 {
                    Err(crate::rebuild::RebuildError::new("build failed"))
                } else {
                    Ok(())
                }
            })
        }
    }

    /// A watched change runs `watch.rebuild` first. A failed rebuild keeps
    /// the running process; a successful one restarts it.
    #[tokio::test]
    async fn a_watched_change_restarts_only_after_its_rebuild_succeeds() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let trigger = root.join("trigger.txt");
        std::fs::write(&trigger, "initial").unwrap();
        let starts = root.join("starts.log");

        let service = Service {
            entrypoint: Entrypoint::Script(Script {
                script: format!(
                    "echo start >> '{}'; while true; do sleep 0.05; done",
                    starts.display()
                ),
                script_shell: None,
                shell_options: None,
            }),
            watch: Some(ServiceWatch {
                paths: vec!["trigger.txt".to_string()],
                ignore: None,
                debounce: Some("50ms".to_string()),
                on: None,
                rebuild: Some(vec![cuenv_core::tasks::TaskDependency::from_name("build")]),
            }),
            ..Service::default()
        };
        let rebuilder = Arc::new(FlakyRebuilder {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let session = Arc::new(SessionManager::create(root, "rebuild-test").unwrap());
        let supervisor = ServiceSupervisor::new(SupervisorConfig {
            name: "api".to_string(),
            service,
            project_root: root.to_path_buf(),
            session,
            rebuilder: Some(Arc::clone(&rebuilder) as Arc<dyn Rebuilder>),
        });

        let shutdown = CancellationToken::new();
        let (readiness_tx, _readiness_rx) = watch::channel(ReadinessOutcome::Pending);
        let run = {
            let shutdown = shutdown.clone();
            tokio::spawn(async move { supervisor.run(shutdown, readiness_tx).await })
        };
        let rebuilds = || rebuilder.calls.load(std::sync::atomic::Ordering::SeqCst);
        let wait_for_rebuilds = |expected: usize| async move {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            while rebuilds() < expected && tokio::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };

        wait_for_lines(&starts, 1).await;
        assert_eq!(line_count(&starts), 1, "service should start once");

        std::fs::write(&trigger, "broken").unwrap();
        wait_for_rebuilds(1).await;
        assert_eq!(rebuilds(), 1, "a change should run the rebuild");
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(line_count(&starts), 1, "a failed rebuild must not restart");

        std::fs::write(&trigger, "fixed").unwrap();
        wait_for_lines(&starts, 2).await;
        assert_eq!(rebuilds(), 2, "the next change should rebuild again");
        assert_eq!(line_count(&starts), 2, "a successful rebuild restarts");

        shutdown.cancel();
        assert!(matches!(run.await.unwrap(), SupervisorResult::Stopped));
    }

    fn command_probe_service(
        script: &str,
        probe_timeout: &str,
        service_timeout: Option<&str>,
    ) -> Service {
        Service {
            entrypoint: Entrypoint::Script(Script {
                script: "sleep 30".to_string(),
                script_shell: None,
                shell_options: None,
            }),
            readiness: Some(cuenv_core::manifest::Readiness::Command(
                cuenv_core::manifest::ReadinessCommand {
                    common: cuenv_core::manifest::ReadinessCommon {
                        interval: Some("50ms".to_string()),
                        timeout: Some(probe_timeout.to_string()),
                        initial_delay: None,
                    },
                    command: "sh".to_string(),
                    args: vec!["-c".to_string(), script.to_string()],
                },
            )),
            timeout: service_timeout.map(str::to_string),
            ..Service::default()
        }
    }

    #[allow(clippy::unwrap_used, clippy::expect_used)]
    async fn run_supervisor(
        service: Service,
        shutdown: CancellationToken,
    ) -> (SupervisorResult, ReadinessOutcome, tempfile::TempDir) {
        let project = tempfile::tempdir().unwrap();
        let session = Arc::new(SessionManager::create(project.path(), "probe-test").unwrap());
        let supervisor = ServiceSupervisor::new(SupervisorConfig {
            name: "svc".to_string(),
            service,
            project_root: project.path().to_path_buf(),
            session,
            rebuilder: None,
        });
        let (readiness_tx, readiness_rx) = watch::channel(ReadinessOutcome::Pending);
        let result = tokio::time::timeout(
            Duration::from_secs(20),
            supervisor.run(shutdown, readiness_tx),
        )
        .await
        .expect("the supervisor must finish");
        let outcome = readiness_rx.borrow().clone();
        (result, outcome, project)
    }

    /// A command probe that is slower than its own timeout does not make the
    /// service ready, and its process does not outlive the deadline.
    #[tokio::test]
    async fn a_slow_command_probe_cannot_succeed_after_its_timeout() {
        let marker = tempfile::tempdir().unwrap();
        let done = marker.path().join("done");
        let service = command_probe_service(
            &format!("sleep 0.6; touch '{}'", done.display()),
            "150ms",
            None,
        );
        let (result, outcome, _project) = run_supervisor(service, CancellationToken::new()).await;

        let SupervisorResult::Failed(message) = result else {
            panic!("the probe ran out of time");
        };
        assert!(message.contains("timed out"), "{message}");
        assert!(
            matches!(outcome, ReadinessOutcome::Failed(_)),
            "{outcome:?}"
        );
        tokio::time::sleep(Duration::from_millis(900)).await;
        assert!(!done.exists(), "the probe process outlived its deadline");
    }

    /// The service's own `timeout` caps a more generous probe timeout.
    #[tokio::test]
    async fn the_service_timeout_bounds_readiness() {
        let service = command_probe_service("sleep 30", "60s", Some("200ms"));
        let started = std::time::Instant::now();
        let (result, outcome, _project) = run_supervisor(service, CancellationToken::new()).await;

        assert!(matches!(result, SupervisorResult::Failed(_)));
        assert!(
            matches!(outcome, ReadinessOutcome::Failed(_)),
            "{outcome:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// Ctrl-C while a probe has most of its minute left stops at once.
    #[tokio::test]
    async fn shutdown_interrupts_a_running_probe() {
        let service = command_probe_service("exit 1", "60s", None);
        let shutdown = CancellationToken::new();
        let canceller = shutdown.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(400)).await;
            canceller.cancel();
        });
        let started = std::time::Instant::now();
        let (result, _outcome, _project) = run_supervisor(service, shutdown).await;

        assert!(matches!(result, SupervisorResult::Stopped));
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}
