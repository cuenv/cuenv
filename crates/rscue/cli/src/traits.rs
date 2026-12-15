//! Cold-boundary traits for CLI command dispatch, output sinks, and diagnostic rendering.

use std::fmt;
use std::path::PathBuf;

use rscue_core::{Diagnostic, DynSourceMap, rawarg};
use rscue_export::{ExportError, FormatWriter};
use rscue_loader::import_path::relative_path;

use crate::error::CliError;

/// Destination for CLI command output (`StdoutSink`, `FileSink`, `BufferSink`).
pub trait OutputSink {
    /// Writes text to the sink, restoring raw argument and path bytes escaped by
    /// [`rawarg`] as Go prints them.
    ///
    /// # Errors
    ///
    /// Returns an error if write str fails.
    fn write_str(&mut self, s: &str) -> Result<(), CliError> {
        self.write_bytes(&rawarg::to_bytes(s))
    }

    /// Writes raw bytes to the sink.
    ///
    /// # Errors
    ///
    /// Returns an error if write bytes fails.
    fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), CliError>;

    /// Flushes any buffered data to the underlying stream or file.
    ///
    /// # Errors
    ///
    /// Returns an error if flush fails.
    fn flush(&mut self) -> Result<(), CliError>;
}

/// Adapter bridging any [`OutputSink`] into [`rscue_export::FormatWriter`] for streaming export.
pub struct SinkFormatWriter<'a>(pub &'a mut dyn OutputSink);

impl FormatWriter for SinkFormatWriter<'_> {
    #[inline]
    fn write_str(&mut self, s: &str) -> Result<(), ExportError> {
        // Exported data is written as is: values never carry argument escapes.
        self.0
            .write_bytes(s.as_bytes())
            .map_err(|e| ExportError::Io(e.to_string()))
    }

    #[inline]
    fn write_bytes_raw(&mut self, bytes: &[u8]) -> Result<(), ExportError> {
        self.0
            .write_bytes(bytes)
            .map_err(|e| ExportError::Io(e.to_string()))
    }
}

/// Renderer formatting [`Diagnostic`] messages with source file/line/column snippets.
pub trait DiagnosticRenderer: Send + Sync {
    /// Renders a single diagnostic into `out` using `source_map` for span resolution.
    ///
    /// # Errors
    ///
    /// Returns an error if render fails.
    fn render(
        &self,
        diag: &Diagnostic,
        source_map: &dyn DynSourceMap,
        out: &mut dyn fmt::Write,
    ) -> fmt::Result;

    /// Renders a slice of diagnostics into `out`.
    ///
    /// # Errors
    ///
    /// Returns an error if render all fails.
    fn render_all(
        &self,
        diags: &[Diagnostic],
        source_map: &dyn DynSourceMap,
        out: &mut dyn fmt::Write,
    ) -> fmt::Result {
        for diag in diags {
            self.render(diag, source_map, out)?;
        }
        Ok(())
    }
}

/// Shared execution environment provided to every [`CliCommand`].
pub struct CliContext<'a> {
    /// The work dir.
    pub work_dir: PathBuf,
    /// The stdout.
    pub stdout: &'a mut dyn OutputSink,
    /// The stderr.
    pub stderr: &'a mut dyn OutputSink,
    /// The diag renderer.
    pub diag_renderer: &'a dyn DiagnosticRenderer,
}

/// Arguments for [`new`].
pub struct CliContextNewArgs<'a> {
    /// The `work_dir` argument.
    pub work_dir: PathBuf,
    /// The `stdout` argument.
    pub stdout: &'a mut dyn OutputSink,
    /// The `stderr` argument.
    pub stderr: &'a mut dyn OutputSink,
    /// The `diag_renderer` argument.
    pub diag_renderer: &'a dyn DiagnosticRenderer,
}

impl<'a> CliContext<'a> {
    /// Creates a new [`CliContext`].
    #[must_use]
    pub fn new(
        CliContextNewArgs {
            work_dir,
            stdout,
            stderr,
            diag_renderer,
        }: CliContextNewArgs<'a>,
    ) -> Self {
        Self {
            work_dir,
            stdout,
            stderr,
            diag_renderer,
        }
    }

    /// Formats and writes diagnostics to `stderr`.
    ///
    /// # Errors
    ///
    /// Returns an error if emit diagnostics fails.
    pub fn emit_diagnostics(
        &mut self,
        diags: &[Diagnostic],
        source_map: &dyn DynSourceMap,
    ) -> Result<(), CliError> {
        if diags.is_empty() {
            return Ok(());
        }
        let mut buf = String::new();
        for diag in diags {
            if diag.message == "expected 'EOF', found '}'"
                && let Some(file) = source_map.dyn_file(diag.span.file)
            {
                let path = rawarg::path(file.path());
                let path = path.as_ref();
                let relative = relative_path(&self.work_dir, path);
                let path = relative.as_deref().unwrap_or(path);
                let prefix = if path.is_absolute() || path.starts_with("..") {
                    ""
                } else {
                    "./"
                };
                let pos = file.line_col(diag.span.start);
                let _ = writeln!(
                    &mut buf as &mut dyn fmt::Write,
                    "{}:\n    {prefix}{}:{}:{}",
                    diag.message,
                    rawarg::decode(path.as_os_str()),
                    pos.line,
                    pos.col
                );
            } else if self
                .diag_renderer
                .render(diag, source_map, &mut buf)
                .is_err()
            {
                break;
            }
        }
        if !buf.is_empty() {
            self.stderr.write_str(&buf)?;
            self.stderr.flush()?;
        }
        Ok(())
    }
}

/// Cold-boundary dispatch trait implemented by each `rscue` CLI subcommand.
pub trait CliCommand: Send + Sync {
    /// Canonical subcommand name (`"eval"`, `"export"`, `"vet"`, `"version"`).
    fn name(&self) -> &'static str;

    /// Executes the subcommand and returns the process exit code (`0` on success).
    ///
    /// # Errors
    ///
    /// Returns an error if execute fails.
    fn execute(&self, ctx: &mut CliContext<'_>) -> Result<i32, CliError>;
}
