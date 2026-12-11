use std::path::Path;

use rscue_core::{Diagnostic, Severity};
use rscue_export::{AnyExporter, ExportFormat};

use crate::diag::{collect_value_diagnostics, export_error_to_diagnostic};
use crate::error::CliError;
use crate::output::write_to_outfile;
use crate::target::EvalBatch;
use crate::traits::CliContext;

pub(super) struct BatchRenderPlan<'a> {
    pub exporter: AnyExporter,
    pub package_header: Option<&'a str>,
    pub expression_headers: bool,
    require_concrete: bool,
    separator: &'static [u8],
}

impl BatchRenderPlan<'_> {
    pub(super) fn new(format: ExportFormat, require_concrete: bool) -> Self {
        Self {
            exporter: AnyExporter::from_format(format),
            package_header: None,
            expression_headers: false,
            require_concrete,
            separator: match format {
                ExportFormat::Cue => b"// ---\n",
                ExportFormat::Yaml => b"---\n",
                _ => b"",
            },
        }
    }
}

pub(super) fn render_batch(
    ctx: &mut CliContext<'_>,
    batch: &EvalBatch,
    plan: &BatchRenderPlan<'_>,
    all_errors: bool,
    outfile: Option<&Path>,
) -> Result<(), CliError> {
    let mut errors: Vec<Diagnostic> = batch
        .diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .cloned()
        .collect();

    for (_, value) in &batch.items {
        let collected = collect_value_diagnostics(value, all_errors);
        errors.extend(collected.hard_errors);
        if plan.require_concrete {
            errors.extend(collected.incomplete_errors);
        }
        if !all_errors && !errors.is_empty() {
            break;
        }
    }

    if !errors.is_empty() {
        if !all_errors {
            errors.truncate(1);
        }
        ctx.emit_diagnostics(&errors, &batch.source_map)?;
        return Err(CliError::Reported {
            count: errors.len(),
        });
    }

    let mut output = Vec::with_capacity(1024);
    if let Some(package) = plan.package_header {
        output.extend_from_slice(b"package ");
        output.extend_from_slice(package.as_bytes());
        output.extend_from_slice(b"\n\n");
    }
    for (index, (label, value)) in batch.items.iter().enumerate() {
        if plan.expression_headers {
            output.extend_from_slice(b"// ");
            output.extend_from_slice(label.as_bytes());
            output.push(b'\n');
        } else if index > 0 {
            output.extend_from_slice(plan.separator);
        }
        if let Err(err) = plan.exporter.export_to(value, &mut output) {
            let diag = export_error_to_diagnostic(&err);
            ctx.emit_diagnostics(&[diag], &batch.source_map)?;
            return Err(CliError::Reported { count: 1 });
        }
    }

    write_to_outfile(&ctx.work_dir, outfile, ctx.stdout, &output)
}
