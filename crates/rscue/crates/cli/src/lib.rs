//! Library facade and command runner for the `rscue` CLI binary.

pub mod args;
pub mod commands;
pub mod diag;
pub mod error;
pub mod output;
pub mod target;
pub mod traits;

use std::ffi::OsString;
use std::io::IsTerminal as _;
use std::path::PathBuf;

use clap::Parser;
use rscue_core::{Diagnostic, InMemorySourceMap, Span};

use crate::args::Cli;
use crate::commands::build_command;
use crate::diag::RichDiagnosticRenderer;
use crate::error::CliError;
use crate::output::{StderrSink, StdoutSink};
use crate::traits::{CliContext, OutputSink};

/// Runs the `rscue` CLI using process arguments, stdout, stderr, and working directory.
pub fn run() -> i32 {
    let use_color =
        std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let renderer = RichDiagnosticRenderer::new().with_color(use_color);
    let mut stdout = StdoutSink::new();
    let mut stderr = StderrSink::new();
    let cwd = match std::env::current_dir() {
        Ok(d) => d,
        Err(err) => {
            let _ = stderr.write_str(&format!("error: failed to determine working directory: {err}\n"));
            let _ = stderr.flush();
            return 1;
        }
    };

    run_with_args(
        std::env::args_os(),
        cwd,
        true,
        &mut stdout,
        &mut stderr,
        &renderer,
    )
}

/// Runs the `rscue` CLI with explicit arguments, working directory, sinks, and diagnostic renderer.
pub fn run_with_args<I, T>(
    args: I,
    work_dir: PathBuf,
    allow_set_cwd: bool,
    stdout: &mut dyn OutputSink,
    stderr: &mut dyn OutputSink,
    renderer: &dyn traits::DiagnosticRenderer,
) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(err) => {
            if let Some(message) = commands::mod_tidy::unknown_flag(&err) {
                let _ = stderr.write_str(&format!("{message}\n"));
                let _ = stderr.flush();
                return 1;
            }
            let exit_code = err.exit_code();
            let msg = err.to_string();
            if exit_code == 0 {
                let _ = stdout.write_str(&msg);
                let _ = stdout.flush();
            } else {
                let _ = stderr.write_str(&msg);
                let _ = stderr.flush();
            }
            return exit_code;
        }
    };

    let effective_dir = if let Some(ref chdir) = cli.chdir {
        let joined = if chdir.is_absolute() {
            chdir.clone()
        } else {
            work_dir.join(chdir)
        };
        if allow_set_cwd && let Err(err) = std::env::set_current_dir(&joined) {
            let empty_sm = InMemorySourceMap::new();
            let diag = Diagnostic::error(
                Span::dummy(),
                format!("cannot change directory to '{}': {err}", joined.display()),
            );
            let mut buf = String::new();
            let _ = renderer.render(&diag, &empty_sm, &mut buf);
            let _ = stderr.write_str(&buf);
            let _ = stderr.flush();
            return 1;
        }
        joined
    } else {
        work_dir
    };

    let cmd = build_command(cli);
    let mut ctx = CliContext::new(effective_dir, stdout, stderr, renderer);

    match cmd.execute(&mut ctx) {
        Ok(code) => code,
        Err(CliError::Reported { .. }) => 1,
        Err(CliError::Plain(message)) => {
            let _ = ctx.stderr.write_str(&format!("{message}\n"));
            let _ = ctx.stderr.flush();
            1
        }
        Err(err) => {
            let empty_sm = InMemorySourceMap::new();
            let diag = match &err {
                CliError::Eval(e) => e.to_diagnostic(),
                CliError::Loader(e) => e.to_diagnostic(),
                CliError::Export(e) => diag::export_error_to_diagnostic(e),
                other => Diagnostic::error(Span::dummy(), other.to_string()),
            };
            let _ = ctx.emit_diagnostics(&[diag], &empty_sm);
            1
        }
    }
}
