//! Top-level service controller for `cuenv up` orchestration.
//!
//! Walks a service dependency graph, spawning service supervisors with
//! readiness gating.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::debug;

use cuenv_core::manifest::Service;
use cuenv_core::tasks::DependencyKind;
use cuenv_events::{emit_service_pending, emit_stdout};
use cuenv_task_graph::{NodeKind, TaskGraph};

use crate::rebuild::Rebuilder;
use crate::session::SessionManager;
use crate::supervisor::{ReadinessOutcome, ServiceSupervisor, SupervisorConfig, SupervisorResult};

/// Configuration for the service controller.
pub struct ControllerConfig {
    /// Project root directory.
    pub project_root: PathBuf,
    /// Runs services' `watch.rebuild` tasks after a watched change.
    pub rebuilder: Option<Arc<dyn Rebuilder>>,
}

/// Node data for the service graph.
///
/// Implements `TaskNodeData` to participate in the existing graph algorithms.
#[derive(Debug, Clone)]
pub struct ServiceNode {
    /// Dependencies by name.
    pub dependencies: Vec<String>,
}

impl cuenv_task_graph::TaskNodeData for ServiceNode {
    fn dependency_names(&self) -> impl Iterator<Item = &str> {
        self.dependencies.iter().map(String::as_str)
    }
}

/// Build a service graph from project configuration.
///
/// # Errors
///
/// Returns an error if graph construction or cycle detection fails.
pub fn build_service_graph(
    services: &HashMap<String, Service>,
) -> crate::Result<TaskGraph<ServiceNode>> {
    reject_colliding_names(services)?;
    let mut graph = TaskGraph::new();

    // Add service nodes
    for (name, service) in services {
        let deps: Vec<String> = service
            .depends_on
            .iter()
            .filter(|dependency| dependency.may_name(DependencyKind::Service))
            .map(|d| d.name.clone())
            .filter(|dep| services.contains_key(dep))
            .collect();
        let node = ServiceNode { dependencies: deps };
        graph.add_service(name, node)?;
    }

    // Resolve dependency edges
    graph.add_dependency_edges()?;

    Ok(graph)
}

/// Refuse services whose names differ only by case: their state and log files
/// are one file on a case-insensitive file system.
fn reject_colliding_names(services: &HashMap<String, Service>) -> crate::Result<()> {
    let mut folded: HashMap<String, &str> = HashMap::new();
    let mut names: Vec<&str> = services.keys().map(String::as_str).collect();
    names.sort_unstable();
    for name in names {
        if let Some(first) = folded.insert(name.to_lowercase(), name) {
            return Err(cuenv_core::Error::configuration(format!(
                "services '{first}' and '{name}' differ only by case, so they would share state \
                 and log files on a case-insensitive file system; rename one"
            ))
            .into());
        }
    }
    Ok(())
}

/// Aborts a background task when dropped.
struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The main service controller.
pub struct ServiceController {
    config: ControllerConfig,
    shutdown: CancellationToken,
}

impl ServiceController {
    /// Create a new service controller.
    #[must_use]
    pub fn new(config: ControllerConfig, shutdown: CancellationToken) -> Self {
        Self { config, shutdown }
    }

    /// Cancel the controller when `cuenv down` queues a whole-session shutdown
    /// request addressed to this controller. The returned guard stops the
    /// watch when dropped.
    fn watch_for_shutdown_requests(&self, session: Arc<SessionManager>) -> AbortOnDrop {
        let shutdown = self.shutdown.clone();
        let watcher = tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_millis(250));
            loop {
                interval.tick().await;
                match session.take_shutdown_request() {
                    Ok(true) => {
                        debug!("Shutdown requested through the session");
                        shutdown.cancel();
                        return;
                    }
                    Ok(false) => {}
                    Err(error) => {
                        debug!(error = %error, "Failed to read a shutdown request");
                    }
                }
            }
        });
        AbortOnDrop(watcher.abort_handle())
    }

    /// Bring up all services in the graph.
    ///
    /// Walks parallel groups in topological order:
    /// - Service nodes spawn supervisors and wait for readiness
    ///
    /// After all groups are processed, blocks until the shutdown token fires.
    ///
    /// # Errors
    ///
    /// Returns an error if graph traversal fails or a service fails fatally
    /// during startup.
    pub async fn execute_up(
        &self,
        graph: &TaskGraph<ServiceNode>,
        services: &HashMap<String, Service>,
        session: Arc<SessionManager>,
    ) -> crate::Result<()> {
        let parallel_groups = graph.parallel_groups().map_err(cuenv_core::Error::from)?;
        let _shutdown_requests = self.watch_for_shutdown_requests(Arc::clone(&session));
        let mut supervisor_handles: JoinSet<(String, SupervisorResult)> = JoinSet::new();
        let mut startup_failures: Vec<(String, String)> = Vec::new();

        'groups: for (group_idx, group) in parallel_groups.iter().enumerate() {
            debug!(group = group_idx, nodes = group.len(), "Processing group");

            let mut service_readiness: Vec<(String, watch::Receiver<ReadinessOutcome>)> =
                Vec::new();

            for node in group {
                match node.kind {
                    NodeKind::Task => {
                        return Err(cuenv_core::Error::configuration(format!(
                            "cuenv up cannot execute task dependency '{}' yet",
                            node.name
                        ))
                        .into());
                    }
                    NodeKind::Service => {
                        emit_service_pending!(&node.name);

                        if let Some(service) = services.get(&node.name) {
                            let (readiness_tx, readiness_rx) =
                                watch::channel(ReadinessOutcome::Pending);
                            service_readiness.push((node.name.clone(), readiness_rx));

                            let supervisor = ServiceSupervisor::new(SupervisorConfig {
                                name: node.name.clone(),
                                service: service.clone(),
                                project_root: self.config.project_root.clone(),
                                session: Arc::clone(&session),
                                rebuilder: self.config.rebuilder.clone(),
                            });

                            let shutdown = self.shutdown.clone();
                            let name = node.name.clone();
                            supervisor_handles.spawn(async move {
                                let result = supervisor.run(shutdown, readiness_tx).await;
                                (name, result)
                            });
                        }
                    }
                    NodeKind::Image => {
                        // Image build nodes in the service graph represent build
                        // artifacts that were already materialized by the task
                        // roots in `execute_service_dependencies`. Skip them here.
                        debug!(image = %node.name, "Skipping image node — built via task roots");
                    }
                }
            }

            // Wait for all services in this group to become ready (or fail)
            for (name, mut readiness_rx) in service_readiness {
                debug!(service = %name, "Waiting for readiness");
                loop {
                    tokio::select! {
                        result = readiness_rx.changed() => {
                            if result.is_err() {
                                // Sender dropped — supervisor crashed before signaling
                                let msg = "supervisor exited before signaling readiness".to_string();
                                emit_stdout!(format!("Service '{name}' failed: {msg}"));
                                startup_failures.push((name.clone(), msg));
                                break;
                            }
                            let outcome = readiness_rx.borrow().clone();
                            match outcome {
                                ReadinessOutcome::Pending => {}
                                ReadinessOutcome::Ready => {
                                    debug!(service = %name, "Service ready");
                                    break;
                                }
                                ReadinessOutcome::Failed(msg) => {
                                    emit_stdout!(format!("Service '{name}' failed during startup: {msg}"));
                                    startup_failures.push((name.clone(), msg));
                                    break;
                                }
                            }
                        }
                        () = self.shutdown.cancelled() => {
                            debug!("Shutdown during readiness wait");
                            break 'groups;
                        }
                    }
                }
            }

            if self.shutdown.is_cancelled() || !startup_failures.is_empty() {
                break;
            }
        }

        if !startup_failures.is_empty() {
            // Cancel all supervisors on startup failure
            self.shutdown.cancel();

            // Drain remaining supervisor handles
            while let Some(result) = supervisor_handles.join_next().await {
                if let Ok((name, SupervisorResult::Failed(msg))) = result {
                    debug!(service = %name, error = %msg, "Supervisor failed during shutdown");
                }
            }

            let names: Vec<&str> = startup_failures.iter().map(|(n, _)| n.as_str()).collect();
            let details: Vec<String> = startup_failures
                .iter()
                .map(|(n, m)| format!("{n}: {m}"))
                .collect();
            return Err(crate::Error::ServiceFailed {
                name: names.join(", "),
                message: details.join("; "),
                help: Some("Check service logs with `cuenv logs <service>`".into()),
            });
        }

        // Every failure after startup lands here, the one that ends the run
        // included, so that `cuenv up` reports it in its own exit status.
        let mut runtime_failures: Vec<(String, String)> = Vec::new();

        if !self.shutdown.is_cancelled() {
            emit_stdout!("All services are up. Press Ctrl-C to stop.");
            // Monitor for runtime failures alongside shutdown signal
            loop {
                tokio::select! {
                    () = self.shutdown.cancelled() => break,
                    result = supervisor_handles.join_next() => {
                        match result {
                            Some(Ok((name, SupervisorResult::Failed(msg)))) => {
                                emit_stdout!(format!("Service '{name}' failed at runtime: {msg}"));
                                runtime_failures.push((name, msg));
                                self.shutdown.cancel();
                                break;
                            }
                            Some(Ok((_, SupervisorResult::Stopped))) => {}
                            Some(Err(e)) => {
                                emit_stdout!(format!("Service supervisor panicked: {e}"));
                                runtime_failures.push((
                                    "unknown".to_string(),
                                    format!("supervisor panicked: {e}"),
                                ));
                                self.shutdown.cancel();
                                break;
                            }
                            None => break, // All supervisors exited
                        }
                    }
                }
            }
        }

        emit_stdout!("Shutting down services...");

        // Wait for remaining supervisors to finish
        while let Some(result) = supervisor_handles.join_next().await {
            match result {
                Ok((name, SupervisorResult::Stopped)) => {
                    debug!(service = %name, "Supervisor stopped");
                }
                Ok((name, SupervisorResult::Failed(msg))) => {
                    debug!(service = %name, error = %msg, "Supervisor failed");
                    runtime_failures.push((name, msg));
                }
                Err(e) => {
                    debug!(error = %e, "Supervisor task panicked");
                    runtime_failures
                        .push(("unknown".to_string(), format!("supervisor panicked: {e}")));
                }
            }
        }

        if !runtime_failures.is_empty() {
            let names: Vec<&str> = runtime_failures.iter().map(|(n, _)| n.as_str()).collect();
            let details: Vec<String> = runtime_failures
                .iter()
                .map(|(n, m)| format!("{n}: {m}"))
                .collect();
            return Err(crate::Error::ServiceFailed {
                name: names.join(", "),
                message: details.join("; "),
                help: None,
            });
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cuenv_core::tasks::TaskDependency;

    fn service_with_deps(deps: &[&str]) -> Service {
        Service {
            depends_on: deps
                .iter()
                .map(|dep| TaskDependency::from_name(*dep))
                .collect(),
            ..Service::default()
        }
    }

    #[test]
    fn service_graph_orders_service_dependencies() -> crate::Result<()> {
        let mut services = HashMap::new();
        services.insert("api".to_string(), service_with_deps(&["db"]));
        services.insert("db".to_string(), Service::default());

        let graph = build_service_graph(&services)?;
        let groups = graph.parallel_groups()?;

        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0][0].name, "db");
        assert_eq!(groups[1][0].name, "api");
        assert!(
            groups
                .iter()
                .flatten()
                .all(|node| node.kind == NodeKind::Service)
        );

        Ok(())
    }

    #[test]
    fn service_graph_ignores_non_service_dependencies() -> crate::Result<()> {
        let mut services = HashMap::new();
        services.insert(
            "api".to_string(),
            service_with_deps(&["build", "api-image"]),
        );

        let graph = build_service_graph(&services)?;
        let groups = graph.parallel_groups()?;

        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0][0].name, "api");

        Ok(())
    }

    #[cfg(unix)]
    fn never_restarted_script_service(script: &str) -> Service {
        use cuenv_core::manifest::{Entrypoint, RestartPolicy, Script};
        Service {
            entrypoint: Entrypoint::Script(Script {
                script: script.to_string(),
                script_shell: None,
                shell_options: None,
            }),
            restart: Some(RestartPolicy {
                mode: Some("never".to_string()),
                backoff: None,
                max_restarts: None,
                window: None,
            }),
            ..Service::default()
        }
    }

    #[cfg(unix)]
    async fn bring_up(
        services: HashMap<String, Service>,
        shutdown: CancellationToken,
    ) -> (crate::Result<()>, tempfile::TempDir) {
        let project = tempfile::tempdir().unwrap();
        let session = Arc::new(SessionManager::create(project.path(), "up-test").unwrap());
        let graph = build_service_graph(&services).unwrap();
        let controller = ServiceController::new(
            ControllerConfig {
                project_root: project.path().to_path_buf(),
                rebuilder: None,
            },
            shutdown,
        );
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            controller.execute_up(&graph, &services, session),
        )
        .await
        .expect("the controller must finish");
        (result, project)
    }

    /// A service that dies after `cuenv up` reported everything ready ends the
    /// run with an error naming it, even though the peer was healthy and was
    /// stopped by the controller's own shutdown.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_service_that_dies_after_startup_fails_the_run() {
        let mut services = HashMap::new();
        services.insert(
            "job".to_string(),
            never_restarted_script_service("sleep 0.3; exit 7"),
        );
        services.insert(
            "peer".to_string(),
            never_restarted_script_service("sleep 30"),
        );

        let (result, _project) = bring_up(services, CancellationToken::new()).await;

        let error = result.expect_err("a crashed service must not read as success");
        let message = error.to_string();
        assert!(message.contains("job"), "{message}");
        assert!(message.contains("code 7"), "{message}");
        assert!(!message.contains("peer"), "{message}");
    }

    /// An operator's stop is not a failure.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_operator_requested_stop_is_a_clean_exit() {
        let mut services = HashMap::new();
        services.insert(
            "peer".to_string(),
            never_restarted_script_service("sleep 30"),
        );
        let shutdown = CancellationToken::new();
        let stopper = shutdown.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            stopper.cancel();
        });

        let (result, _project) = bring_up(services, shutdown).await;
        result.expect("a stop requested by the operator is a clean exit");
    }

    /// A service that exits cleanly under `restart: never` is not a failure
    /// either.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_service_that_exits_zero_is_a_clean_exit() {
        let mut services = HashMap::new();
        services.insert("once".to_string(), never_restarted_script_service("exit 0"));

        let (result, _project) = bring_up(services, CancellationToken::new()).await;
        result.expect("exit 0 with no restart is success");
    }

    /// `cuenv down` reaches a running controller through the session.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_down_request_stops_the_controller_cleanly() {
        let project = tempfile::tempdir().unwrap();
        let mut services = HashMap::new();
        services.insert(
            "peer".to_string(),
            never_restarted_script_service("sleep 30"),
        );
        let session = Arc::new(SessionManager::create(project.path(), "up-test").unwrap());
        let graph = build_service_graph(&services).unwrap();
        let controller = ServiceController::new(
            ControllerConfig {
                project_root: project.path().to_path_buf(),
                rebuilder: None,
            },
            CancellationToken::new(),
        );
        let viewer = SessionManager::load(project.path()).unwrap();
        let down = tokio::task::spawn_blocking(move || {
            std::thread::sleep(std::time::Duration::from_millis(500));
            viewer.request_shutdown_within(std::time::Duration::from_secs(20))
        });

        let result = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            controller.execute_up(&graph, &services, session),
        )
        .await
        .expect("the controller must stop on request");
        result.expect("a requested shutdown is a clean exit");
        assert!(matches!(
            down.await.unwrap().unwrap(),
            crate::session::ShutdownRequestOutcome::Acknowledged { .. }
        ));
    }

    #[test]
    fn services_that_differ_only_by_case_are_refused() {
        let mut services = HashMap::new();
        services.insert("Api".to_string(), Service::default());
        services.insert("api".to_string(), Service::default());
        let Err(error) = build_service_graph(&services) else {
            panic!("two services would share one log file");
        };
        assert!(error.to_string().contains("differ only by case"), "{error}");
    }
}
