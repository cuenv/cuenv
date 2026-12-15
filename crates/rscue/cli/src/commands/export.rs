//! `rscue export` subcommand implementation.

use rscue_evaluator::{EvalOptions, TagBinding};
use rscue_export::{AnyExporter, CueExporter, CueOptions, ExportFormat, JsonOptions};

use super::render::{BatchRenderPlan, render_batch};
use crate::args::ExportArgs;
use crate::error::CliError;
use crate::target::{EvalRequest, execute_eval_request};
use crate::traits::{CliCommand, CliContext};

/// Executes `rscue export`.
#[derive(Clone, Debug)]
pub struct ExportCommand {
    /// The args.
    pub args: ExportArgs,
    /// The all errors.
    pub all_errors: bool,
}

impl ExportCommand {
    #[must_use]
    /// Creates a new instance.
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
            skip_teardown: true,
            export_data_only: matches!(
                format,
                ExportFormat::Json | ExportFormat::Yaml | ExportFormat::Text
            ),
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

        let mut plan = BatchRenderPlan::new(format, true);
        match format {
            ExportFormat::Cue => {
                plan.exporter = AnyExporter::Cue(CueExporter::new(CueOptions::export()));
            }
            ExportFormat::Json => {
                let options = if self.args.compact {
                    JsonOptions::compact().with_trailing_newline(true)
                } else {
                    JsonOptions::pretty()
                };
                plan.exporter = AnyExporter::Json(rscue_export::JsonExporter::new(
                    options.with_escape_html(self.args.escape_html()),
                ));
            }
            _ => {}
        }

        let rendered = render_batch(
            ctx,
            &batch,
            &plan,
            self.all_errors,
            self.args.outfile.as_deref(),
        );
        // The process exits right after export; skip recursively dropping the value DAG.
        std::mem::forget(batch);
        rendered?;
        Ok(0)
    }
}
