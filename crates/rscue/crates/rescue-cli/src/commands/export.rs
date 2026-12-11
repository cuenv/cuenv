//! `rescue export` subcommand implementation.

use rescue_core::Diagnostic;
use rescue_eval::{EvalOptions, TagBinding};
use rescue_export::{
    CueExporter, CueOptions, ExportFormat, Exporter, JsonExporter, JsonOptions, TextExporter,
    YamlExporter,
};

use crate::args::ExportArgs;
use crate::diag::{collect_value_diagnostics, export_error_to_diagnostic};
use crate::error::CliError;
use crate::output::{BufferSink, write_to_outfile};
use crate::target::{EvalRequest, execute_eval_request};
use crate::traits::{CliCommand, CliContext, OutputSink, SinkFormatWriter};

/// Executes `rescue export`.
#[derive(Clone, Debug)]
pub struct ExportCommand {
    pub args: ExportArgs,
    pub all_errors: bool,
}

impl ExportCommand {
    pub fn new(args: ExportArgs, all_errors: bool) -> Self {
        Self { args, all_errors }
    }
}

impl CliCommand for ExportCommand {
    fn name(&self) -> &'static str {
        "export"
    }

    fn execute(&self, ctx: &mut CliContext<'_>) -> Result<i32, CliError> {
        let format = self.args.output_format();
        let eval_options = EvalOptions {
            tags: self
                .args
                .inject
                .iter()
                .map(|s| TagBinding::parse(s))
                .collect(),
            inject_vars: self.args.inject_vars,
            include_tests: self.args.tests,
            include_tools: self.args.tools,
            concrete: true,
            all_definitions: false,
            expression: None,
            package_name: self.args.package.clone(),
            ..EvalOptions::default()
        };

        let batch = execute_eval_request(
            ctx,
            &EvalRequest {
                inputs: &self.args.inputs,
                eval_options: &eval_options,
                expressions: &self.args.expressions,
                schemas: &self.args.schemas,
                independent_data_docs: false,
                require_schema_for_data: false,
            },
        )?;

        let mut errs: Vec<Diagnostic> = batch
            .diagnostics
            .iter()
            .filter(|d| d.severity == rescue_core::Severity::Error)
            .cloned()
            .collect();

        for (_, val) in &batch.items {
            let collected = collect_value_diagnostics(val, self.all_errors);
            errs.extend(collected.hard_errors);
            errs.extend(collected.incomplete_errors);
            if !self.all_errors && !errs.is_empty() {
                break;
            }
        }

        if !errs.is_empty() {
            if !self.all_errors {
                errs.truncate(1);
            }
            let count = errs.len();
            ctx.emit_diagnostics(&errs, &batch.source_map)?;
            return Err(CliError::Reported { count });
        }

        let mut buf = BufferSink::with_capacity(1024);

        match format {
            ExportFormat::Json => {
                let json_opts = if self.args.compact {
                    JsonOptions::compact().with_trailing_newline(true)
                } else {
                    JsonOptions::pretty()
                }
                .with_escape_html(self.args.escape_html());
                let exporter = JsonExporter::new(json_opts);
                for (_, val) in &batch.items {
                    let mut fw = SinkFormatWriter(&mut buf);
                    if let Err(err) = exporter.export_to(val, &mut fw) {
                        let diag = export_error_to_diagnostic(&err);
                        ctx.emit_diagnostics(&[diag], &batch.source_map)?;
                        return Err(CliError::Reported { count: 1 });
                    }
                }
            }
            ExportFormat::Yaml => {
                let exporter = YamlExporter::default();
                for (idx, (_, val)) in batch.items.iter().enumerate() {
                    if idx > 0 {
                        buf.write_str("---\n")?;
                    }
                    let mut fw = SinkFormatWriter(&mut buf);
                    if let Err(err) = exporter.export_to(val, &mut fw) {
                        let diag = export_error_to_diagnostic(&err);
                        ctx.emit_diagnostics(&[diag], &batch.source_map)?;
                        return Err(CliError::Reported { count: 1 });
                    }
                }
            }
            ExportFormat::Cue => {
                let exporter = CueExporter::new(CueOptions::export());
                for (idx, (_, val)) in batch.items.iter().enumerate() {
                    if idx > 0 {
                        buf.write_str("// ---\n")?;
                    }
                    let mut fw = SinkFormatWriter(&mut buf);
                    if let Err(err) = exporter.export_to(val, &mut fw) {
                        let diag = export_error_to_diagnostic(&err);
                        ctx.emit_diagnostics(&[diag], &batch.source_map)?;
                        return Err(CliError::Reported { count: 1 });
                    }
                }
            }
            ExportFormat::Text => {
                let exporter = TextExporter::default();
                for (_, val) in &batch.items {
                    let mut fw = SinkFormatWriter(&mut buf);
                    if let Err(err) = exporter.export_to(val, &mut fw) {
                        let diag = export_error_to_diagnostic(&err);
                        ctx.emit_diagnostics(&[diag], &batch.source_map)?;
                        return Err(CliError::Reported { count: 1 });
                    }
                }
            }
        }

        write_to_outfile(
            &ctx.work_dir,
            self.args.outfile.as_deref(),
            ctx.stdout,
            buf.as_bytes(),
        )?;
        Ok(0)
    }
}
