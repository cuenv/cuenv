//! Library facade and command runner for the `rscue` CLI binary.

pub mod args;
pub mod commands;
pub mod diag;
pub mod error;
pub mod output;
pub mod target;
pub mod traits;

use std::borrow::Cow;
use std::ffi::OsString;
use std::io::IsTerminal as _;
use std::path::PathBuf;

use clap::Parser;
use rscue_core::{Diagnostic, InMemorySourceMap, Span, rawarg};

use crate::args::{Cli, Command};
use crate::commands::build_command;
use crate::diag::{RichDiagnosticRenderer, UseColor};
use crate::error::CliError;
use crate::output::{StderrSink, StdoutSink};
use crate::traits::{CliContext, CliContextNewArgs, OutputSink};

/// Runs the `rscue` CLI using process arguments, stdout, stderr, and working directory.
#[must_use]
pub fn run() -> i32 {
    let use_color = std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let renderer = RichDiagnosticRenderer::new().with_color(if use_color {
        UseColor::Yes
    } else {
        UseColor::No
    });
    let mut stdout = StdoutSink::new();
    let mut stderr = StderrSink::new();
    let cwd = match std::env::current_dir() {
        Ok(d) => d,
        Err(err) => {
            let _ = stderr.write_str(&format!(
                "error: failed to determine working directory: {err}\n"
            ));
            let _ = stderr.flush();
            return 1;
        }
    };

    run_with_args(RunWithArgsArgs {
        args: std::env::args_os(),
        work_dir: cwd,
        allow_set_cwd: true,
        stdout: &mut stdout,
        stderr: &mut stderr,
        renderer: &renderer,
    })
}

/// Arguments for [`run_with_args`].
pub struct RunWithArgsArgs<'a0, 'a1, 'a2, I> {
    /// The `args` argument.
    pub args: I,
    /// The `work_dir` argument.
    pub work_dir: PathBuf,
    /// The `allow_set_cwd` argument.
    pub allow_set_cwd: bool,
    /// The `stdout` argument.
    pub stdout: &'a0 mut dyn OutputSink,
    /// The `stderr` argument.
    pub stderr: &'a1 mut dyn OutputSink,
    /// The `renderer` argument.
    pub renderer: &'a2 dyn traits::DiagnosticRenderer,
}

/// Runs the `rscue` CLI with explicit arguments, working directory, sinks, and diagnostic renderer.
pub fn run_with_args<I, T>(
    RunWithArgsArgs {
        args,
        work_dir,
        allow_set_cwd,
        stdout,
        stderr,
        renderer,
    }: RunWithArgsArgs<'_, '_, '_, I>,
) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let args: Vec<OsString> = args
        .into_iter()
        .map(|arg| {
            let arg = arg.into();
            match rawarg::decode(&arg) {
                Cow::Borrowed(_) => arg,
                Cow::Owned(text) => text.into(),
            }
        })
        .collect();
    let module = args::try_parse_mod(&args);
    let work_dir = if let Some(path) = module.as_ref().and_then(|module| module.chdir.as_ref()) {
        let joined = work_dir.join(path);
        if allow_set_cwd && let Err(err) = std::env::set_current_dir(&joined) {
            let error = error::path_error("chdir", path, err);
            let _ = stderr.write_str(&format!("{error}\n"));
            let _ = stderr.flush();
            return 1;
        }
        joined
    } else {
        work_dir
    };
    let parsed = match module {
        Some(module) => module.parsed,
        None => Cli::try_parse_from(args).map_err(|err| (err.exit_code(), err.to_string())),
    };
    let mut cli = match parsed {
        Ok(cli) => cli,
        Err((exit_code, msg)) => {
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

    // Clap parsed paths from the same encoded arguments as its string fields.
    let outfile = match &mut cli.command {
        Command::Eval(args) => Some(&mut args.outfile),
        Command::Export(args) => Some(&mut args.outfile),
        _ => None,
    };
    let paths = std::iter::once(&mut cli.chdir)
        .chain(outfile)
        .filter_map(Option::as_mut);
    for path in paths {
        if let Some(text) = path.to_str().filter(|text| rawarg::has_escaped_bytes(text)) {
            *path = rawarg::to_os_string(text).into();
        }
    }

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
                format!(
                    "cannot change directory to '{}': {err}",
                    rawarg::decode(joined.as_os_str())
                ),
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
    let mut ctx = CliContext::new(CliContextNewArgs {
        work_dir: effective_dir,
        stdout,
        stderr,
        diag_renderer: renderer,
    });

    match cmd.execute(&mut ctx) {
        Ok(code) => code,
        Err(CliError::Reported { .. }) => 1,
        Err(CliError::Plain(message)) => {
            let message = error::relative_module_locations(&message, &ctx.work_dir);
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
