//! Running a task graph with the executor, with or without the rich TUI, and
//! summarising the results.

use std::fmt::Write;

use cuenv_core::Result;
use cuenv_core::tasks::{TaskNode, Tasks};
use cuenv_task_exec::executor::TASK_FAILURE_SNIPPET_LINES;
use cuenv_task_exec::{TaskExecutor, TaskGraph, TaskScope};

use crate::tui::rich::RichTui;
use crate::tui::state::TaskInfo;

/// Execute task with rich TUI interface
///
/// Note: The executor MUST have `capture_output: true` to ensure task output
/// goes through the event system rather than directly to stdout/stderr.
pub(super) async fn execute_with_rich_tui(
    executor: &TaskExecutor,
    task_name: &str,
    task_graph: &TaskGraph,
) -> Result<String> {
    // Subscribe to the global event bus.
    // The global bus is set up during CLI initialization and receives all events
    // emitted via the emit_task_*! macros through the global tracing subscriber.
    let event_rx = crate::tracing::subscribe_global_events().ok_or_else(|| {
        cuenv_core::Error::configuration(
            "Global event bus not initialized - TUI requires event-based tracing".to_string(),
        )
    })?;

    // Create oneshot channel for TUI readiness signaling.
    // This prevents a race condition where task execution starts
    // before the TUI event loop is ready to receive events.
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();

    // Create and initialize TUI
    let mut tui = RichTui::try_new(event_rx, ready_tx)
        .map_err(|e| cuenv_core::Error::configuration(format!("Failed to initialize TUI: {e}")))?;

    // Build TaskInfo structs from the task graph
    let mut task_infos = Vec::new();
    let sorted_tasks = task_graph
        .topological_sort()
        .map_err(|e| cuenv_core::Error::configuration(format!("Failed to sort task graph: {e}")))?;

    // Calculate levels based on dependencies
    let mut levels: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for node in &sorted_tasks {
        let max_dep_level = node
            .task
            .depends_on
            .iter()
            .filter_map(|dep| levels.get(dep.task_name()).copied())
            .max()
            .unwrap_or(0);
        let increment = usize::from(!node.task.depends_on.is_empty());
        levels.insert(node.name.clone(), max_dep_level.saturating_add(increment));
    }

    for node in sorted_tasks {
        let task_name = node.name.clone();
        let dependencies: Vec<String> = node
            .task
            .depends_on
            .iter()
            .map(|d| d.task_name().to_string())
            .collect();
        let level = levels.get(&task_name).copied().unwrap_or(0);

        task_infos.push(TaskInfo::new(task_name, dependencies, level));
    }

    tui.init_tasks(task_infos);

    // Run TUI and task execution concurrently
    // Note: TUI run() is blocking (uses crossterm::event::poll), so we spawn_blocking
    let mut tui_handle = tokio::task::spawn_blocking(move || tui.run());

    // Wait for TUI to signal it's ready before starting task execution.
    // This prevents a race condition where early events are missed.
    if ready_rx.await.is_err() {
        // TUI failed to start or was dropped before signaling ready
        return Err(cuenv_core::Error::configuration(
            "TUI failed to initialize - event loop did not start".to_string(),
        ));
    }

    // Execute tasks. An error here must not return before the completion
    // event and the join below: the display loop would be left running, and
    // the terminal in raw mode, until the user found the right key.
    //
    // The display loop ends on its own before the run does only when the user
    // force-quits (Ctrl+C is a key press in raw mode, not a signal). That is
    // an interrupt: it stops the tasks the way a Ctrl-C at the process does.
    let execution = tokio::select! {
        result = executor.execute_graph(task_graph) => result,
        early = &mut tui_handle => {
            if let Ok(Err(error)) = early {
                tracing::warn!(%error, "TUI ended before the tasks finished");
            }
            cuenv_events::emit_command_completed!("task", false, 0_u64);
            return Err(stop_tasks_after_early_exit().await);
        }
    };

    // Determine overall success
    let all_succeeded = execution
        .as_ref()
        .is_ok_and(|results| results.iter().all(|r| r.success));

    // Emit completion event so the TUI knows execution is done.
    // This must happen BEFORE the event bus sender is dropped.
    cuenv_events::emit_command_completed!("task", all_succeeded, 0_u64);

    // Wait for TUI to finish and handle any errors.
    // Note: No sleep is needed here because:
    // 1. The TUI polls for events every 50ms
    // 2. We're waiting for the user to dismiss the TUI (via tui_handle.await)
    // 3. The channel stays open until this function returns (after TUI finishes)
    // Note: By this point, the TUI's TerminalGuard has been dropped,
    // so the terminal is restored and stderr output will be visible.
    match tui_handle.await {
        Ok(Ok(())) => {
            // TUI completed successfully
        }
        Ok(Err(e)) => {
            // TUI returned an error - log it but don't fail the task execution
            // since the tasks themselves may have succeeded
            tracing::warn!(error = %e, "TUI error (task execution may have succeeded)");
            cuenv_events::emit_stderr!(format!("Warning: TUI encountered an error: {e}"));
            cuenv_events::emit_stderr!(
                "Task output may not have been fully displayed. Check logs for details."
            );
        }
        Err(e) => {
            // TUI task panicked or was cancelled
            tracing::error!(error = %e, "TUI task failed");
            cuenv_events::emit_stderr!(format!("Warning: TUI terminated unexpectedly: {e}"));
        }
    }

    // Check for failures
    let results = execution?;
    if let Some(failed) = results.iter().find(|r| !r.success) {
        return Err(cuenv_core::Error::configuration(
            cuenv_task_exec::executor::summarize_task_failure(failed, TASK_FAILURE_SNIPPET_LINES),
        ));
    }

    // Return success message
    Ok(format!(
        "Task '{task_name}' completed successfully in TUI mode"
    ))
}

/// The display ended while tasks were still running: stop them as an
/// interrupt does, by raising SIGINT at this process so the one interrupt
/// path stops the tasks, runs the cleanups due and exits with the interrupt
/// status. Where that is not possible, the caller's return drops the run,
/// which ends its child processes.
async fn stop_tasks_after_early_exit() -> cuenv_core::Error {
    #[cfg(unix)]
    {
        if rustix::process::kill_process(rustix::process::getpid(), rustix::process::Signal::INT)
            .is_ok()
        {
            // The interrupt path ends the process; this wait is its bound.
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        }
    }
    cuenv_core::Error::configuration(
        "Interrupted: the task display was closed before the tasks finished",
    )
}

#[derive(Clone, Copy)]
pub(super) struct StrategyInput<'input> {
    pub(super) executor: &'input TaskExecutor,
    pub(super) task_name: &'input str,
    pub(super) task_node: &'input TaskNode,
    pub(super) task_graph: &'input TaskGraph,
    /// What a group or sequence depends on outside itself, to run first.
    pub(super) prerequisites: Option<&'input TaskGraph>,
    pub(super) all_tasks: &'input Tasks,
}

/// The graph of everything a group or sequence depends on outside itself;
/// `None` for a single task, or when there is nothing.
///
/// A group or sequence runs its own children, in parallel or in order, and
/// follows no dependency while it does. A child that depends on a task
/// outside it, in this project or another, needs that task to have run.
pub(super) fn prerequisites_outside(
    node: &TaskNode,
    name: &str,
    scope: &TaskScope,
) -> Result<Option<TaskGraph>> {
    if matches!(node, TaskNode::Task(_)) {
        return Ok(None);
    }
    let is_member = |candidate: &str| {
        candidate
            .strip_prefix(name)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(['.', '[']))
    };
    let outside: Vec<String> = scope
        .graph([name])?
        .topological_sort()?
        .into_iter()
        .map(|node| node.name)
        .filter(|candidate| !is_member(candidate))
        .collect();
    if outside.is_empty() {
        return Ok(None);
    }
    scope.graph(outside.iter().map(String::as_str)).map(Some)
}

/// Execute a task using the appropriate strategy based on task type and dependencies.
pub(super) async fn execute_task_with_strategy(
    input: StrategyInput<'_>,
) -> Result<Vec<cuenv_task_exec::TaskResult>> {
    let StrategyInput {
        executor,
        task_name,
        task_node,
        task_graph,
        prerequisites,
        all_tasks,
    } = input;
    match task_node {
        TaskNode::Group(_) | TaskNode::Sequence(_) => {
            // Groups (parallel) and lists (sequential) run their own
            // children, after whatever those depend on outside them.
            let mut results = match prerequisites {
                Some(prerequisites) => executor.execute_graph(prerequisites).await?,
                None => Vec::new(),
            };
            results.extend(
                executor
                    .execute_node(task_name, task_node, all_tasks)
                    .await?,
            );
            Ok(results)
        }
        TaskNode::Task(_) => {
            // The task graph is built from `all_tasks` and is the authoritative
            // dependency view for execution.
            if task_graph.task_count() <= 1 {
                executor.execute_node(task_name, task_node, all_tasks).await
            } else {
                executor.execute_graph(task_graph).await
            }
        }
    }
}

pub(super) fn format_task_results(
    results: Vec<cuenv_task_exec::TaskResult>,
    capture_output: cuenv_core::OutputCapture,
    task_name: &str,
) -> String {
    let mut output = String::new();
    let styles = cuenv_events::OutputStyles::global();
    for result in results {
        // A task whose output was held, or hidden, must not have it repeated
        // here.
        let repeats_output = styles.style_for(&result.name) == cuenv_events::OutputStyle::Stream;
        if capture_output.should_capture() {
            write!(output, "Task '{}' ", result.name).ok();
            if result.success {
                output.push_str("succeeded\n");
                if repeats_output && !result.stdout.is_empty() {
                    output.push_str("Output:\n");
                    output.push_str(&result.stdout);
                    output.push('\n');
                }
            } else {
                writeln!(output, "failed with exit code {:?}", result.exit_code).ok();
                if repeats_output && !result.stderr.is_empty() {
                    output.push_str("Error:\n");
                    output.push_str(&result.stderr);
                    output.push('\n');
                }
            }
        } else {
            // When not capturing output, logs are streamed directly by the executor
            // or printed from cache by the executor (if modified).
            // We do NOT print them again here to avoid duplication.
        }
    }

    if capture_output.should_capture() && output.is_empty() {
        output = format!("Task '{task_name}' completed");
    } else if !capture_output.should_capture() {
        // In non-capturing mode, ensure we always include a clear completion
        // message even if we printed cached logs above.
        if output.is_empty() {
            output = format!("Task '{task_name}' completed");
        } else {
            let _ = writeln!(output, "Task '{task_name}' completed");
        }
    }

    output
}
