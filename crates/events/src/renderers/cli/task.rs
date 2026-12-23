use super::{CliRenderer, cli_renderer};
use crate::event::{Stream, TaskEvent, lock_wait_message};
use crate::output_style::{OutputBlock, OutputLine, TaskOutcome};

impl CliRenderer {
    pub(super) fn render_task(&self, event: &TaskEvent) {
        match event {
            TaskEvent::Output {
                name,
                stream,
                content,
                ..
            } if self.hold_output(name, *stream, content) => return,
            TaskEvent::Completed { name, success, .. } => {
                let outcome = if *success {
                    TaskOutcome::Passed
                } else {
                    TaskOutcome::Failed
                };
                self.print_held_output(name, outcome);
            }
            _ => {}
        }

        #[cfg(feature = "spinner")]
        if self.render_task_with_spinner(event) {
            return;
        }

        self.render_task_plain(event);
    }

    /// Hold a line of output until its task ends, when the task's style says
    /// so. Returns whether the line was taken: a streaming task's line is not.
    fn hold_output(&self, name: &str, stream: Stream, content: &str) -> bool {
        let style = self.styles.style_for(name);
        match self.buffers.lock() {
            Ok(mut buffers) => buffers.hold(name, style, OutputLine { stream, content }),
            // A poisoned lock means a renderer panicked; print rather than
            // lose the line.
            Err(_) => false,
        }
    }

    /// The task ended: print what it held, if its style prints it.
    fn print_held_output(&self, name: &str, outcome: TaskOutcome) {
        let block = match self.buffers.lock() {
            Ok(mut buffers) => buffers.complete(name, outcome),
            Err(_) => None,
        };
        if let Some(block) = block {
            self.print_block(&block);
        }
    }

    /// The run is over: print every block that was never printed.
    pub(super) fn flush_held_output(&self) {
        let blocks = match self.buffers.lock() {
            Ok(mut buffers) => buffers.drain(),
            Err(_) => Vec::new(),
        };
        for block in &blocks {
            self.print_block(block);
        }
    }

    /// Print a task's output together, so that tasks running in parallel do
    /// not interleave.
    fn print_block(&self, block: &OutputBlock) {
        let name = &block.name;
        self.print_status(&format!("> [{name}] output"));
        if block.omitted > 0 {
            self.print_status(&format!(
                "> [{name}] ... {} earlier lines omitted",
                block.omitted
            ));
        }
        for (stream, content) in &block.lines {
            self.print_output_line(name, *stream, content);
        }
    }

    fn print_status(&self, line: &str) {
        #[cfg(feature = "spinner")]
        if self.print_above_spinner(line) {
            return;
        }
        cli_renderer::stderr_line(format_args!("{line}"));
    }

    fn print_output_line(&self, name: &str, stream: Stream, content: &str) {
        // A secret registered while the line was held must not reach the
        // terminal either.
        let content = crate::redaction::redact_cow(content);
        let content = content.as_ref();
        #[cfg(feature = "spinner")]
        if self.print_above_spinner(&spinner_output_line(name, stream, content)) {
            return;
        }
        let _ = name;
        match stream {
            Stream::Stdout => cli_renderer::stdout_line(format_args!("{content}")),
            Stream::Stderr => cli_renderer::stderr_line(format_args!("{content}")),
        }
    }

    /// Print above the spinners, when there are any. Returns whether it did.
    #[cfg(feature = "spinner")]
    fn print_above_spinner(&self, line: &str) -> bool {
        self.spinner
            .as_ref()
            .and_then(|spinner| spinner.lock().ok())
            .map(|guard| guard.print_above(line))
            .is_some()
    }

    #[cfg(feature = "spinner")]
    fn render_task_with_spinner(&self, event: &TaskEvent) -> bool {
        if let Some(spinner) = self.spinner.as_ref() {
            // Best-effort lock: if a renderer panicked while holding it, keep
            // surfacing the event through the fallback path below.
            if let Ok(mut guard) = spinner.lock() {
                guard.apply(event);
                // Route output through MultiProgress::println so it appears
                // above the active spinners without corrupting their frames.
                // Direct terminal writes here would race indicatif's
                // cursor moves on stderr.
                if let TaskEvent::Output {
                    name,
                    stream,
                    content,
                    ..
                } = event
                {
                    guard.print_above(&spinner_output_line(name, *stream, content));
                }
                return true;
            }
        }

        false
    }

    fn render_task_plain(&self, event: &TaskEvent) {
        match event {
            TaskEvent::Started {
                name,
                command,
                hermetic,
                ..
            } => {
                let hermetic_indicator = if *hermetic { " (hermetic)" } else { "" };
                cli_renderer::stderr_line(format_args!("> [{name}] {command}{hermetic_indicator}"));
            }
            TaskEvent::CacheHit { name, .. } => {
                cli_renderer::stderr_line(format_args!("> [{name}] (cached)"));
            }
            TaskEvent::CacheMiss { name, .. } => {
                if self.config.verbose {
                    cli_renderer::stderr_line(format_args!("> [{name}] cache miss, executing..."));
                }
            }
            TaskEvent::CacheSkipped { name, reason, .. } => {
                if self.config.verbose {
                    cli_renderer::stderr_line(format_args!("> [{name}] cache skipped: {reason}"));
                }
            }
            TaskEvent::Queued {
                name,
                queue_position,
                ..
            } => {
                if self.config.verbose {
                    cli_renderer::stderr_line(format_args!(
                        "> [{name}] queued (position {queue_position})"
                    ));
                }
            }
            TaskEvent::Waiting {
                name, lock, holder, ..
            } => {
                let message = lock_wait_message(lock, holder.as_ref());
                cli_renderer::stderr_line(format_args!("> [{name}] {message}"));
            }
            TaskEvent::Skipped { name, reason, .. } => {
                cli_renderer::stderr_line(format_args!("> [{name}] skipped ({reason})"));
            }
            TaskEvent::Retrying {
                name,
                attempt,
                max_attempts,
                ..
            } => {
                cli_renderer::stderr_line(format_args!(
                    "> [{name}] retrying (attempt {attempt}/{max_attempts})"
                ));
            }
            TaskEvent::Output {
                stream, content, ..
            } => match stream {
                Stream::Stdout => {
                    cli_renderer::stdout_line(format_args!("{content}"));
                }
                Stream::Stderr => {
                    cli_renderer::stderr_line(format_args!("{content}"));
                }
            },
            TaskEvent::Completed {
                name,
                success,
                duration_ms,
                ..
            } => {
                if self.config.verbose {
                    let status = if *success { "completed" } else { "failed" };
                    cli_renderer::stderr_line(format_args!(
                        "> [{name}] {status} in {duration_ms}ms"
                    ));
                }
            }
            TaskEvent::GroupStarted {
                name,
                sequential,
                task_count,
                ..
            } => {
                let mode = if *sequential {
                    "sequential"
                } else {
                    "parallel"
                };
                cli_renderer::stderr_line(format_args!(
                    "> Running {mode} group: {name} ({task_count} tasks)"
                ));
            }
            TaskEvent::GroupCompleted {
                name,
                success,
                duration_ms,
                succeeded,
                failed,
                skipped,
                ..
            } => {
                if self.config.verbose {
                    let status = if *success { "completed" } else { "failed" };
                    cli_renderer::stderr_line(format_args!(
                        "> Group {name} {status} in {duration_ms}ms ({succeeded} ok, {failed} failed, {skipped} skipped)"
                    ));
                }
            }
        }
    }
}

/// One line of task output as the spinner prints it above its frames.
#[cfg(feature = "spinner")]
fn spinner_output_line(name: &str, stream: Stream, content: &str) -> String {
    let prefix = match stream {
        Stream::Stdout => "  ",
        Stream::Stderr => "! ",
    };
    format!("{prefix}[{name}] {content}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{CuenvEvent, EventCategory, EventSource};
    use crate::output_style::{OutputStyle, OutputStyles};
    use crate::renderers::cli::{CliRendererConfig, CliSpinnerConfig};
    use std::sync::Arc;
    use uuid::Uuid;

    fn renderer(styles: &Arc<OutputStyles>) -> CliRenderer {
        CliRenderer::with_styles(
            CliRendererConfig {
                colors: false,
                verbose: false,
                spinner: CliSpinnerConfig {
                    enabled: false,
                    output_tail: false,
                },
            },
            Arc::clone(styles),
        )
    }

    fn event(task: TaskEvent) -> CuenvEvent {
        CuenvEvent::new(
            Uuid::new_v4(),
            EventSource::new("test"),
            EventCategory::Task(task),
        )
    }

    fn output(name: &str, content: &str) -> CuenvEvent {
        event(TaskEvent::Output {
            name: name.to_string(),
            stream: Stream::Stdout,
            content: content.to_string(),
            parent_group: None,
        })
    }

    fn completed(name: &str, outcome: TaskOutcome) -> CuenvEvent {
        let success = outcome == TaskOutcome::Passed;
        event(TaskEvent::Completed {
            name: name.to_string(),
            success,
            exit_code: Some(i32::from(!success)),
            duration_ms: 1,
            parent_group: None,
        })
    }

    fn held(renderer: &CliRenderer) -> usize {
        renderer
            .buffers
            .lock()
            .map_or(0, |mut buffers| buffers.drain().len())
    }

    #[test]
    fn a_buffered_task_holds_its_output_until_it_ends() {
        let styles = Arc::new(OutputStyles::new());
        styles.set_task("lint", OutputStyle::Buffer);
        let renderer = renderer(&styles);
        renderer.render(&output("lint", "warning: unused"));
        renderer.render(&output("other", "streams straight through"));
        assert_eq!(held(&renderer), 1);

        renderer.render(&output("lint", "warning: unused"));
        renderer.render(&completed("lint", TaskOutcome::Passed));
        assert_eq!(held(&renderer), 0);
    }

    #[test]
    fn a_passing_on_failure_task_leaves_nothing_behind() {
        let styles = Arc::new(OutputStyles::new());
        styles.set_task("lint", OutputStyle::OnFailure);
        let renderer = renderer(&styles);
        renderer.render(&output("lint", "all good"));
        renderer.render(&completed("lint", TaskOutcome::Passed));
        assert_eq!(held(&renderer), 0);
    }

    #[test]
    fn output_held_when_the_run_ends_is_printed_not_dropped() {
        let styles = Arc::new(OutputStyles::new());
        styles.set_task("lint", OutputStyle::OnFailure);
        let renderer = renderer(&styles);
        renderer.render(&output("lint", "half an error"));
        // The run ends before `lint` does.
        renderer.flush_held_output();
        assert_eq!(held(&renderer), 0);
    }

    #[test]
    fn the_flag_makes_a_buffered_task_stream() {
        let styles = Arc::new(OutputStyles::new());
        styles.set_task("lint", OutputStyle::Buffer);
        styles.force(OutputStyle::Stream);
        let renderer = renderer(&styles);
        renderer.render(&output("lint", "printed at once"));
        assert_eq!(held(&renderer), 0);
    }
}
