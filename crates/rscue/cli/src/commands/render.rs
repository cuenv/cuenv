use std::path::Path;

use rayon::prelude::*;

use rscue_core::{Diagnostic, Severity, rawarg};
use rscue_evaluator::EvaluatedValue;
use rscue_export::{AnyExporter, ExportError, ExportFormat};

use crate::diag::{
    AllErrors, CollectedValidation, collect_value_diagnostics, export_error_to_diagnostic,
};
use crate::error::CliError;
use crate::output::{WriteToOutfileArgs, write_to_outfile};
use crate::target::EvalBatch;
use crate::traits::CliContext;

pub(super) struct BatchRenderPlan<'a> {
    pub exporter: AnyExporter,
    pub package_header: Option<&'a str>,
    pub expression_headers: bool,
    require_concrete: bool,
    separator: &'static [u8],
}

/// The `RequireConcrete` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RequireConcrete {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

impl BatchRenderPlan<'_> {
    pub(super) fn new(format: ExportFormat, require_concrete: RequireConcrete) -> Self {
        let require_concrete = matches!(require_concrete, RequireConcrete::Yes);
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

/// Per-item work done independently (and in parallel) for every batch item.
struct RenderedItem {
    collected: CollectedValidation,
    exported: Result<Vec<u8>, ExportError>,
}

/// Arguments for [`render_batch`].
pub(super) struct RenderBatchArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    /// The `ctx` argument.
    pub(super) ctx: &'a0 mut CliContext<'a1>,
    /// The `batch` argument.
    pub(super) batch: &'a2 EvalBatch,
    /// The `plan` argument.
    pub(super) plan: &'a3 BatchRenderPlan<'a4>,
    /// The `all_errors` argument.
    pub(super) all_errors: bool,
    /// The `outfile` argument.
    pub(super) outfile: Option<&'a5 Path>,
}

pub(super) fn render_batch(
    RenderBatchArgs {
        ctx,
        batch,
        plan,
        all_errors,
        outfile,
    }: RenderBatchArgs<'_, '_, '_, '_, '_, '_>,
) -> Result<(), CliError> {
    let mut errors: Vec<Diagnostic> = batch
        .diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .cloned()
        .collect();

    // Validate and export every item up front (in parallel for multi-package batches such
    // as `./...`); results are then consumed in item order, exactly as a sequential pass.
    let rendered = if errors.is_empty() || all_errors {
        render_items(
            &batch.items,
            plan,
            if all_errors {
                AllErrors::Yes
            } else {
                AllErrors::No
            },
        )
    } else {
        Vec::new()
    };

    for item in &rendered {
        errors.extend(item.collected.hard_errors.iter().cloned());
        if plan.require_concrete {
            errors.extend(item.collected.incomplete_errors.iter().cloned());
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

    let total: usize = rendered
        .iter()
        .map(|item| item.exported.as_ref().map_or(0, Vec::len))
        .sum();
    let mut output = Vec::with_capacity(total + 1024);
    if let Some(package) = plan.package_header {
        output.extend_from_slice(b"package ");
        output.extend_from_slice(&rawarg::to_bytes(package));
        output.extend_from_slice(b"\n\n");
    }
    let labelled = batch.items.iter().zip(&rendered).enumerate();
    for (index, ((label, _), item)) in labelled {
        if plan.expression_headers {
            output.extend_from_slice(b"// ");
            output.extend_from_slice(label.as_bytes());
            output.push(b'\n');
        } else if index > 0 {
            output.extend_from_slice(plan.separator);
        }
        match &item.exported {
            Ok(bytes) => output.extend_from_slice(bytes),
            Err(err) => {
                let diag = export_error_to_diagnostic(err);
                ctx.emit_diagnostics(&[diag], &batch.source_map)?;
                return Err(CliError::Reported { count: 1 });
            }
        }
    }

    write_to_outfile(WriteToOutfileArgs {
        work_dir: &ctx.work_dir,
        outfile,
        default_stdout: ctx.stdout,
        contents: &output,
    })
}

fn render_item(
    value: &EvaluatedValue,
    plan: &BatchRenderPlan<'_>,
    all_errors: AllErrors,
) -> RenderedItem {
    let all_errors = matches!(all_errors, AllErrors::Yes);
    let collected = collect_value_diagnostics(
        value,
        if all_errors {
            AllErrors::Yes
        } else {
            AllErrors::No
        },
    );
    let mut bytes = Vec::new();
    let exported = plan.exporter.export_to(value, &mut bytes).map(|()| bytes);
    RenderedItem {
        collected,
        exported,
    }
}

fn render_items(
    items: &[(String, EvaluatedValue)],
    plan: &BatchRenderPlan<'_>,
    all_errors: AllErrors,
) -> Vec<RenderedItem> {
    let all_errors = matches!(all_errors, AllErrors::Yes);
    if items.len() < 4 {
        return items
            .iter()
            .map(|(_, value)| {
                render_item(
                    value,
                    plan,
                    if all_errors {
                        AllErrors::Yes
                    } else {
                        AllErrors::No
                    },
                )
            })
            .collect();
    }

    items
        .par_iter()
        .map(|(_, value)| {
            render_item(
                value,
                plan,
                if all_errors {
                    AllErrors::Yes
                } else {
                    AllErrors::No
                },
            )
        })
        .collect()
}
