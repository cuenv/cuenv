//! `rescue eval` subcommand implementation.

use rescue_core::Diagnostic;
use rescue_eval::{EvalOptions, TagBinding};
use rescue_export::{
    CueExporter, CueOptions, ExportFormat, Exporter, JsonExporter, TextExporter, YamlExporter,
};

use crate::args::EvalArgs;
use crate::diag::{collect_value_diagnostics, export_error_to_diagnostic};
use crate::error::CliError;
use crate::output::{BufferSink, write_to_outfile};
use crate::target::{EvalRequest, execute_eval_request};
use crate::traits::{CliCommand, CliContext, SinkFormatWriter};

/// Executes `rescue eval`.
#[derive(Clone, Debug)]
pub struct EvalCommand {
    pub args: EvalArgs,
    pub all_errors: bool,
}

impl EvalCommand {
    pub fn new(args: EvalArgs, all_errors: bool) -> Self {
        Self { args, all_errors }
    }
}

impl CliCommand for EvalCommand {
    fn name(&self) -> &'static str {
        "eval"
    }

    fn execute(&self, ctx: &mut CliContext<'_>) -> Result<i32, CliError> {
        let format = self.args.output_format();
        let require_concrete = self.args.is_concrete() || format.requires_concrete();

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
            concrete: require_concrete,
            all_definitions: self.args.all || self.args.show_hidden,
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
            if require_concrete {
                errs.extend(collected.incomplete_errors);
            }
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
            ExportFormat::Cue => {
                let mut cue_opts = if self.args.all {
                    CueOptions::all()
                } else {
                    CueOptions::eval()
                };
                if self.args.show_hidden {
                    cue_opts = cue_opts.with_hidden(true);
                }
                if self.args.show_optional {
                    cue_opts = cue_opts.with_optional(true);
                }
                if self.args.show_attributes {
                    cue_opts = cue_opts.with_attributes(true);
                }
                if self.args.is_concrete() {
                    cue_opts = cue_opts.with_concrete_only(true);
                    if !self.args.all {
                        cue_opts = cue_opts.with_definitions(false);
                    }
                }
                let exporter = CueExporter::new(cue_opts);
                if let Some(pkg) = &self.args.package
                    && self.args.expressions.is_empty()
                    && !pkg.is_empty()
                {
                    use crate::traits::OutputSink;
                    buf.write_str(&format!("package {pkg}\n\n"))?;
                }
                let multiple_exprs = self.args.expressions.len() > 1;
                for (idx, (label, val)) in batch.items.iter().enumerate() {
                    use crate::traits::OutputSink;
                    if multiple_exprs {
                        buf.write_str(&format!("// {label}\n"))?;
                    } else if idx > 0 {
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
            ExportFormat::Json => {
                let exporter = JsonExporter::pretty();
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
                        use crate::traits::OutputSink;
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
