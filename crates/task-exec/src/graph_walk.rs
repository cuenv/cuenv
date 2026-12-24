//! Generic parallel-DAG walker shared by `cuenv task` and `cuenv ci`.
//!
//! Both schedulers walk a [`TaskGraph`] by topological "parallel groups"
//! and run independent tasks at the same depth concurrently, bounded by a
//! configurable parallelism cap. They differ in *what* each task does
//! (host backend vs IR compile + run) and *how* a task's args/env are
//! resolved (output-ref placeholders vs static), but the walking, taint
//! propagation, and event emission logic is shared — and lived in two
//! places for a while, drifting on details like the queued event
//! semantics. This module is the single source of truth.
//!
//! Callers supply two closures:
//!
//! - `prepare_node` — synchronous, runs immediately before the node is
//!   spawned. Receives the [`GraphNode`] plus a read-only map of all
//!   outcomes from prior parallel groups, so a caller that needs to
//!   resolve output references can rewrite the node's task here.
//! - `run_node` — async, runs the per-task work and returns a typed
//!   outcome. The walker only inspects `is_success()`; everything else
//!   the caller may need (stdout, captures, exit code) lives in the
//!   outcome type.

use std::collections::{HashMap, HashSet};
use std::future::Future;

use cuenv_task_graph::{CleanupPlan, GraphNode, TaskGraph, TaskNodeData};
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::interrupt::{self, Stop};

/// Policy controlling how the walker handles failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WalkPolicy {
    /// Maximum tasks running concurrently within a single dependency level.
    /// `0` means unlimited.
    pub max_parallel: usize,
    /// When `true`, a failing task does not abort the run. Its dependents
    /// in later parallel groups are emitted as `task.skipped` and
    /// unrelated sibling chains keep running.
    pub continue_on_error: bool,
}

impl WalkPolicy {
    /// Fail-fast policy with unlimited parallelism (the historical default).
    #[must_use]
    pub const fn fail_fast() -> Self {
        Self {
            max_parallel: 0,
            continue_on_error: false,
        }
    }
}

impl Default for WalkPolicy {
    fn default() -> Self {
        Self::fail_fast()
    }
}

/// A typed outcome the walker can interpret.
pub trait WalkOutcome {
    /// Whether the per-task work reported success.
    fn is_success(&self) -> bool;

    /// Whether this outcome should keep the walk going after failure.
    fn continue_on_error(&self) -> bool {
        false
    }
}

/// Result of a `walk_parallel_graph` call.
#[derive(Debug)]
pub struct WalkSummary<O> {
    /// Outcomes in completion order.
    pub outcomes: Vec<(String, O)>,
    /// Names of tasks whose dependencies were tainted and so were
    /// skipped rather than spawned.
    pub skipped: Vec<String>,
    /// Number of tasks whose outcome reported `!is_success()`.
    pub failed: usize,
    /// Whether an interrupt stopped the walk before every task had run.
    pub interrupted: bool,
    /// Cleanups an interrupt cut short after [`interrupt::CLEANUP_GRACE`].
    pub cut_short: Vec<String>,
}

/// Operations used to prepare and execute nodes and translate join errors.
pub struct WalkCallbacks<P, F, J> {
    /// Prepare a node using outcomes from earlier dependency levels.
    pub prepare_node: P,
    /// Run a prepared node.
    pub run_node: F,
    /// Convert a task join error into the caller's error type.
    pub from_join_error: J,
}

/// Walk `graph` by parallel groups, preparing each node via
/// `prepare_node` and running it via `run_node`, respecting the
/// supplied [`WalkPolicy`].
///
/// `prepare_node` receives a freshly-cloned [`GraphNode`] and a
/// snapshot of all outcomes accumulated from prior parallel groups, so
/// it can resolve cross-task references (e.g. output-ref placeholders)
/// before the spawn. Same-group siblings are not yet completed when
/// `prepare_node` runs, but by construction they're independent of one
/// another.
///
/// Cleanup tasks (`cleanup`) are not part of the groups. Each runs once,
/// after the level that holds the last task naming it, when one of those
/// tasks or anything they depend on started, and whether those tasks passed,
/// failed or were skipped, under fail-fast and under continue-on-error alike.
/// A walk that stops early (a failure under fail-fast, an error, an interrupt)
/// runs the cleanups that are due before it returns. A cleanup that fails
/// counts as a failure but does not taint anything.
///
/// The first interrupt stops the running tasks and then runs the due
/// cleanups, each for at most [`interrupt::CLEANUP_GRACE`]; see
/// [`interrupt`].
///
/// On a non-recoverable error from `prepare_node` or `run_node`, or on
/// a `JoinError`, the in-flight tasks are aborted and the error is
/// returned once the due cleanups have run.
///
/// # Errors
///
/// Returns the graph's ordering error (for example a dependency cycle
/// introduced by output references, or a cleanup that cannot run as one)
/// before running anything, and otherwise propagates the first `E` returned
/// by `prepare_node` or `run_node`, or a `JoinError` wrapped via the
/// user-supplied `from_join_error`.
pub async fn walk_parallel_graph<T, O, E, P, F, Fut, J>(
    graph: &TaskGraph<T>,
    policy: WalkPolicy,
    callbacks: WalkCallbacks<P, F, J>,
) -> Result<WalkSummary<O>, E>
where
    T: TaskNodeData + Clone + Send + Sync + 'static,
    O: WalkOutcome + Clone + Send + 'static,
    P: FnMut(GraphNode<T>, &HashMap<String, O>) -> Result<GraphNode<T>, E> + Send,
    F: Fn(GraphNode<T>) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Result<O, E>> + Send + 'static,
    E: From<cuenv_task_graph::Error> + Send + 'static,
    J: Fn(tokio::task::JoinError) -> E + Send + Sync,
{
    // Only a walk with cleanups to run needs an interrupt to stop it
    // gracefully; any other is ended with the process, as it always was.
    let stop = graph.has_cleanups().then(interrupt::arm);
    let walk = Walk {
        graph,
        stop: stop.as_ref(),
    };
    walk_with_stop(walk, policy, callbacks).await
}

/// The graph to walk and what may stop it.
pub(crate) struct Walk<'a, T: TaskNodeData> {
    pub(crate) graph: &'a TaskGraph<T>,
    /// Stops the walk gracefully when it is requested; `None` leaves the
    /// walk to end with the process.
    pub(crate) stop: Option<&'a Stop>,
}

/// What a walk has found out so far.
struct WalkState<O> {
    /// Outcomes in completion order.
    outcomes: Vec<(String, O)>,
    outcomes_by_name: HashMap<String, O>,
    skipped: Vec<String>,
    /// Tasks that failed or were skipped because something they need failed.
    tainted: HashSet<String>,
    failed: usize,
    /// Tasks that were spawned.
    started: HashSet<String>,
    /// Cleanups that ran or were found to have nothing to clean.
    settled: HashSet<String>,
    interrupted: bool,
    cut_short: Vec<String>,
}

impl<O> WalkState<O> {
    fn new() -> Self {
        Self {
            outcomes: Vec::new(),
            outcomes_by_name: HashMap::new(),
            skipped: Vec::new(),
            tainted: HashSet::new(),
            failed: 0,
            started: HashSet::new(),
            settled: HashSet::new(),
            interrupted: false,
            cut_short: Vec::new(),
        }
    }
}

/// [`walk_parallel_graph`], stopped by `stop` instead of the process-wide
/// interrupt.
pub(crate) async fn walk_with_stop<T, O, E, P, F, Fut, J>(
    walk: Walk<'_, T>,
    policy: WalkPolicy,
    callbacks: WalkCallbacks<P, F, J>,
) -> Result<WalkSummary<O>, E>
where
    T: TaskNodeData + Clone + Send + Sync + 'static,
    O: WalkOutcome + Clone + Send + 'static,
    P: FnMut(GraphNode<T>, &HashMap<String, O>) -> Result<GraphNode<T>, E> + Send,
    F: Fn(GraphNode<T>) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Result<O, E>> + Send + 'static,
    E: From<cuenv_task_graph::Error> + Send + 'static,
    J: Fn(tokio::task::JoinError) -> E + Send + Sync,
{
    let Walk { graph, stop } = walk;
    let WalkCallbacks {
        mut prepare_node,
        run_node,
        from_join_error,
    } = callbacks;
    let plans = graph.cleanup_plan().map_err(E::from)?;
    let parallel_groups = graph.parallel_groups().map_err(E::from)?;
    // What a task waits for is what the graph says, not what the task names:
    // a task that depends on a group waits for each task of the group, and a
    // step of a sequence for the step before it.
    let mut prerequisites: HashMap<&str, Vec<&str>> = HashMap::new();
    for (prerequisite, dependent) in graph.dependency_edges() {
        prerequisites
            .entry(dependent)
            .or_default()
            .push(prerequisite);
    }
    let mut state: WalkState<O> = WalkState::new();

    let walked: Result<(), E> = 'walk: {
        'outer: for (level, group) in parallel_groups.into_iter().enumerate() {
            // Filter out nodes whose dependencies have been tainted by an
            // earlier failure. Only relevant under continue_on_error — in
            // fail-fast mode we never reach the next group after a failure.
            let mut queue: std::collections::VecDeque<_> = group
                .into_iter()
                .filter_map(|node| {
                    let failing_dep = prerequisites
                        .get(node.name.as_str())
                        .and_then(|names| names.iter().find(|name| state.tainted.contains(**name)))
                        .map(|name| (*name).to_string());
                    if let Some(dep) = failing_dep {
                        cuenv_events::emit_task_skipped!(
                            &node.name,
                            cuenv_events::SkipReason::DependencyFailed { dep }
                        );
                        state.tainted.insert(node.name.clone());
                        state.skipped.push(node.name.clone());
                        return None;
                    }
                    Some(node)
                })
                .collect();

            // Emit one Queued event per node that has to wait past the cap.
            if policy.max_parallel > 0 {
                let waiting_nodes = queue.iter().enumerate().skip(policy.max_parallel);
                for (position, node) in waiting_nodes {
                    cuenv_events::emit_task_queued!(&node.name, position - policy.max_parallel);
                }
            }

            let mut join_set: JoinSet<Result<(String, O), E>> = JoinSet::new();
            // How many tasks run now in each group that has a limit.
            let mut running_in_groups: HashMap<String, usize> = HashMap::new();

            while !queue.is_empty() || !join_set.is_empty() {
                // A task waits while a group around it is at its limit, and
                // a task that does not wait goes ahead of it.
                while let Some(position) = queue
                    .iter()
                    .position(|node| room_in_groups(graph, &node.name, &running_in_groups))
                {
                    let Some(node) = queue.remove(position) else {
                        break;
                    };
                    let prepared = match prepare_node(node, &state.outcomes_by_name) {
                        Ok(p) => p,
                        Err(err) => {
                            cancel(&mut join_set).await;
                            break 'walk Err(err);
                        }
                    };
                    let name = prepared.name.clone();
                    state.started.insert(name.clone());
                    for (group, _) in graph.group_limits_of(&name) {
                        *running_in_groups.entry(group).or_default() += 1;
                    }
                    let runner = run_node.clone();
                    join_set.spawn(async move {
                        let outcome = runner(prepared).await?;
                        Ok((name, outcome))
                    });
                    if policy.max_parallel > 0 && join_set.len() >= policy.max_parallel {
                        break;
                    }
                }

                let joined = tokio::select! {
                    biased;
                    () = stop_requested(stop) => {
                        state.interrupted = true;
                        if let Some(stop) = stop {
                            stop.terminate_tasks().await;
                        }
                        cancel(&mut join_set).await;
                        break 'outer;
                    }
                    joined = join_set.join_next() => joined,
                };
                let Some(joined) = joined else {
                    break;
                };
                match joined {
                    Ok(Ok((name, outcome))) => {
                        for (group, _) in graph.group_limits_of(&name) {
                            if let Some(running) = running_in_groups.get_mut(&group) {
                                *running = running.saturating_sub(1);
                            }
                        }
                        let success = outcome.is_success();
                        let continue_on_error = outcome.continue_on_error();
                        if !success {
                            state.failed += 1;
                            state.tainted.insert(name.clone());
                        }
                        state.outcomes_by_name.insert(name.clone(), outcome.clone());
                        state.outcomes.push((name, outcome));
                        if !(success || policy.continue_on_error || continue_on_error) {
                            cancel(&mut join_set).await;
                            break 'outer;
                        }
                    }
                    Ok(Err(err)) => {
                        cancel(&mut join_set).await;
                        break 'walk Err(err);
                    }
                    Err(join_err) => {
                        cancel(&mut join_set).await;
                        break 'walk Err(from_join_error(join_err));
                    }
                }
            }

            // The level is over: what was waiting for its tasks is due.
            let due: Vec<&CleanupPlan> = plans
                .iter()
                .filter(|plan| plan.due_level == level && !state.settled.contains(&plan.name))
                .collect();
            let mut cleanups = Cleanups {
                graph,
                prepare_node: &mut prepare_node,
                run_node: &run_node,
                from_join_error: &from_join_error,
                stop,
            };
            if let Some(err) = cleanups.run(due, &mut state).await {
                break 'walk Err(err);
            }
        }
        Ok(())
    };

    // However the walk ended, what is due runs before it reports.
    let remaining: Vec<&CleanupPlan> = plans
        .iter()
        .filter(|plan| !state.settled.contains(&plan.name))
        .collect();
    let mut cleanups = Cleanups {
        graph,
        prepare_node: &mut prepare_node,
        run_node: &run_node,
        from_join_error: &from_join_error,
        stop,
    };
    let cleanup_error = cleanups.run(remaining, &mut state).await;
    walked?;
    if let Some(err) = cleanup_error {
        return Err(err);
    }

    Ok(WalkSummary {
        outcomes: state.outcomes,
        skipped: state.skipped,
        failed: state.failed,
        interrupted: state.interrupted,
        cut_short: state.cut_short,
    })
}

/// Whether a task may start without any group around it going over its limit.
fn room_in_groups<T: TaskNodeData>(
    graph: &TaskGraph<T>,
    task: &str,
    running: &HashMap<String, usize>,
) -> bool {
    graph
        .group_limits_of(task)
        .iter()
        .all(|(group, limit)| running.get(group).copied().unwrap_or(0) < *limit)
}

/// Resolves when the run is asked to stop; never when it cannot be.
async fn stop_requested(stop: Option<&Stop>) {
    match stop {
        Some(stop) => stop.requested().await,
        None => std::future::pending().await,
    }
}

/// Resolves at `deadline`; never without one.
async fn deadline_reached(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

/// What running a walk's cleanups needs from the walk.
struct Cleanups<'walk, T: TaskNodeData, P, F, J> {
    graph: &'walk TaskGraph<T>,
    prepare_node: &'walk mut P,
    run_node: &'walk F,
    from_join_error: &'walk J,
    stop: Option<&'walk Stop>,
}

impl<T, P, F, J> Cleanups<'_, T, P, F, J>
where
    T: TaskNodeData + Clone + Send + Sync + 'static,
{
    /// Run the cleanups in `due`, one after another, each only when something
    /// it follows started. A cleanup that fails is recorded and the rest still
    /// run; the first hard error is returned.
    async fn run<O, E, Fut>(
        &mut self,
        due: Vec<&CleanupPlan>,
        state: &mut WalkState<O>,
    ) -> Option<E>
    where
        O: WalkOutcome + Clone + Send + 'static,
        P: FnMut(GraphNode<T>, &HashMap<String, O>) -> Result<GraphNode<T>, E> + Send,
        F: Fn(GraphNode<T>) -> Fut + Clone + Send + Sync + 'static,
        Fut: Future<Output = Result<O, E>> + Send + 'static,
        E: Send + 'static,
        J: Fn(tokio::task::JoinError) -> E + Send + Sync,
    {
        let mut first_error: Option<E> = None;
        for plan in due {
            state.settled.insert(plan.name.clone());
            if !plan.watch.iter().any(|name| state.started.contains(name)) {
                tracing::debug!(cleanup = %plan.name, "nothing it follows started; no cleanup to run");
                continue;
            }
            let Some(node) = self.graph.node_by_name(&plan.name).cloned() else {
                continue;
            };
            let prepared = match (self.prepare_node)(node, &state.outcomes_by_name) {
                Ok(prepared) => prepared,
                Err(err) => {
                    first_error.get_or_insert(err);
                    continue;
                }
            };
            tracing::info!(cleanup = %plan.name, after = ?plan.users, "running cleanup");
            let name = prepared.name.clone();
            let runner = self.run_node.clone();
            let mut running: JoinSet<Result<(String, O), E>> = JoinSet::new();
            running.spawn(async move {
                let outcome = runner(prepared).await?;
                Ok((name, outcome))
            });

            // An interrupt gives a cleanup a few seconds, not the time it
            // wants; one that arrives while a cleanup runs starts that clock.
            let mut deadline = state
                .interrupted
                .then(|| Instant::now() + interrupt::CLEANUP_GRACE);
            let joined = loop {
                tokio::select! {
                    joined = running.join_next() => break joined,
                    () = stop_requested(self.stop), if deadline.is_none() => {
                        state.interrupted = true;
                        deadline = Some(Instant::now() + interrupt::CLEANUP_GRACE);
                    }
                    () = deadline_reached(deadline), if deadline.is_some() => {
                        cancel(&mut running).await;
                        break None;
                    }
                }
            };
            match joined {
                Some(Ok(Ok((name, outcome)))) => {
                    if !outcome.is_success() {
                        state.failed += 1;
                    }
                    state.outcomes_by_name.insert(name.clone(), outcome.clone());
                    state.outcomes.push((name, outcome));
                }
                Some(Ok(Err(err))) => {
                    first_error.get_or_insert(err);
                }
                Some(Err(join_err)) => {
                    first_error.get_or_insert((self.from_join_error)(join_err));
                }
                None => {
                    state.failed += 1;
                    state.cut_short.push(plan.name.clone());
                }
            }
        }
        first_error
    }
}

/// A `prepare_node` that does no work — pass this when the caller has
/// no cross-task references to resolve.
///
/// # Errors
///
/// Never returns an error; the signature matches `prepare_node`'s for
/// drop-in use.
pub fn passthrough_prepare<T, O, E>(
    node: GraphNode<T>,
    _outcomes: &HashMap<String, O>,
) -> Result<GraphNode<T>, E> {
    Ok(node)
}

/// Abort every running node and wait until each one has stopped.
///
/// Aborting only requests cancellation; a node's future, and the guard that
/// kills its task's process group, is dropped later. Waiting here means a
/// failed walk returns only after its siblings' processes are gone, so
/// nothing keeps running once the failure is reported (issue 458).
async fn cancel<T: 'static>(join_set: &mut JoinSet<T>) {
    join_set.abort_all();
    while join_set.join_next().await.is_some() {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use cuenv_core::tasks::Task;

    #[derive(Clone)]
    struct Ran;

    impl WalkOutcome for Ran {
        fn is_success(&self) -> bool {
            true
        }
    }

    /// A cycle must fail the walk instead of reporting an empty success.
    #[tokio::test]
    async fn cyclic_graph_is_an_error_not_an_empty_success() {
        let mut graph: TaskGraph<Task> = TaskGraph::new();
        let a = graph.add_task("a", Task::default()).unwrap();
        let b = graph.add_task("b", Task::default()).unwrap();
        graph.add_edge(a, b);
        graph.add_edge(b, a);

        let result = walk_parallel_graph(
            &graph,
            WalkPolicy::fail_fast(),
            WalkCallbacks {
                prepare_node: passthrough_prepare::<_, Ran, cuenv_core::Error>,
                run_node: |_node: GraphNode<Task>| async { Ok::<_, cuenv_core::Error>(Ran) },
                from_join_error: |error: tokio::task::JoinError| {
                    cuenv_core::Error::execution(error.to_string())
                },
            },
        )
        .await;

        assert!(result.is_err(), "a cyclic graph must not walk successfully");
    }
}

#[cfg(test)]
mod cleanup_tests;
