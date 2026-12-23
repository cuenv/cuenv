use super::{CliRenderer, cli_renderer};
use crate::color::strip_color_codes;
use crate::event::{ServiceEvent, Stream};
use std::borrow::Cow;

impl CliRenderer {
    pub(super) fn render_service(&self, event: &ServiceEvent) {
        match event {
            ServiceEvent::Pending { name } => {
                cli_renderer::stderr_line(format_args!(
                    "> [{name}] pending (waiting for dependencies)"
                ));
            }
            ServiceEvent::Starting { name, command } => {
                cli_renderer::stderr_line(format_args!("> [{name}] starting: {command}"));
            }
            ServiceEvent::Output { name, stream, line } => {
                // A service may colour its output whatever its stdout is, so
                // cuenv removes the codes itself when it is not a terminal.
                let line = self.service_line(line);
                match stream {
                    Stream::Stdout => {
                        cli_renderer::stdout_line(format_args!("[{name}] {line}"));
                    }
                    Stream::Stderr => {
                        cli_renderer::stderr_line(format_args!("[{name}] {line}"));
                    }
                }
            }
            ServiceEvent::Ready { name, after_ms } => {
                cli_renderer::stderr_line(format_args!("> [{name}] ready ({after_ms}ms)"));
            }
            ServiceEvent::ReadyTimeout { name, after_ms } => {
                cli_renderer::stderr_line(format_args!(
                    "> [{name}] readiness timeout after {after_ms}ms"
                ));
            }
            ServiceEvent::Restarting {
                name,
                reason,
                attempt,
            } => {
                cli_renderer::stderr_line(format_args!(
                    "> [{name}] restarting (reason: {reason:?}, attempt: {attempt})"
                ));
            }
            ServiceEvent::Stopping { name } => {
                cli_renderer::stderr_line(format_args!("> [{name}] stopping"));
            }
            ServiceEvent::Stopped { name, exit_code } => {
                let code = exit_code.map_or_else(|| "signal".to_string(), |c| c.to_string());
                cli_renderer::stderr_line(format_args!("> [{name}] stopped (exit: {code})"));
            }
            ServiceEvent::Failed { name, error } => {
                cli_renderer::stderr_line(format_args!("> [{name}] FAILED: {error}"));
            }
            ServiceEvent::Watch { name, changed } => {
                cli_renderer::stderr_line(format_args!(
                    "> [{name}] files changed: {}",
                    changed.join(", ")
                ));
            }
        }
    }
}

impl CliRenderer {
    /// A line of service output as it is shown: with its colour codes only
    /// when this renderer shows colour.
    fn service_line<'a>(&self, line: &'a str) -> Cow<'a, str> {
        if self.config.colors {
            Cow::Borrowed(line)
        } else {
            strip_color_codes(line)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::renderers::cli::{CliRendererConfig, CliSpinnerConfig};

    fn renderer(config: CliRendererConfig) -> CliRenderer {
        CliRenderer::with_config(config)
    }

    fn config_with_colors() -> CliRendererConfig {
        CliRendererConfig {
            colors: true,
            verbose: false,
            spinner: CliSpinnerConfig {
                enabled: false,
                output_tail: false,
            },
        }
    }

    #[test]
    fn service_output_keeps_colour_on_a_terminal() {
        let line = "\u{1b}[32mready\u{1b}[0m";
        assert_eq!(renderer(config_with_colors()).service_line(line), line);
    }

    #[test]
    fn service_output_loses_colour_when_redirected() {
        assert_eq!(
            renderer(CliRendererConfig {
                colors: false,
                ..config_with_colors()
            })
            .service_line("\u{1b}[32mready\u{1b}[0m"),
            "ready"
        );
    }
}
