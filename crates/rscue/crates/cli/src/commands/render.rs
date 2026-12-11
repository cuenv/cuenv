use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use rscue_core::{Diagnostic, Severity};
use rscue_evaluator::EvaluatedValue;
use rscue_export::{AnyExporter, ExportError, ExportFormat};

use crate::diag::{CollectedValidation, collect_value_diagnostics, export_error_to_diagnostic};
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

/// Per-item work done independently (and in parallel) for every batch item.
struct RenderedItem {
    collected: CollectedValidation,
    exported: Result<Vec<u8>, ExportError>,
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

    // Validate and export every item up front (in parallel for multi-package batches such
    // as `./...`); results are then consumed in item order, exactly as a sequential pass.
    let rendered = if errors.is_empty() || all_errors {
        render_items(&batch.items, plan, all_errors)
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
        output.extend_from_slice(package.as_bytes());
        output.extend_from_slice(b"\n\n");
    }
    for (index, ((label, _), item)) in batch.items.iter().zip(&rendered).enumerate() {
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

    write_to_outfile(&ctx.work_dir, outfile, ctx.stdout, &output)
}

fn render_item(
    value: &EvaluatedValue,
    plan: &BatchRenderPlan<'_>,
    all_errors: bool,
) -> RenderedItem {
    let collected = collect_value_diagnostics(value, all_errors);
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
    all_errors: bool,
) -> Vec<RenderedItem> {
    let workers = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
        .min(items.len());
    if workers <= 1 {
        return items
            .iter()
            .map(|(_, value)| render_item(value, plan, all_errors))
            .collect();
    }

    let next = AtomicUsize::new(0);
    let slots: Mutex<Vec<Option<RenderedItem>>> =
        Mutex::new((0..items.len()).map(|_| None).collect());
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some((_, value)) = items.get(i) else {
                        break;
                    };
                    let item = render_item(value, plan, all_errors);
                    slots.lock().unwrap_or_else(PoisonError::into_inner)[i] = Some(item);
                }
            });
        }
    });
    slots
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner)
        .into_iter()
        .map(|item| item.expect("every batch item rendered"))
        .collect()
}
