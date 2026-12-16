//! `rscue eval` subcommand implementation.

use crate::diag::AllErrors;
use rscue_evaluator::{EvalOptions, TagBinding};
use rscue_export::options::{ConcreteOnly, Include};
use rscue_export::{AnyExporter, CueExporter, CueOptions, ExportFormat};

use super::render::{BatchRenderPlan, render_batch};
use crate::args::EvalArgs;
use crate::commands::render::{RenderBatchArgs, RequireConcrete};
use crate::error::CliError;
use crate::target::{EvalRequest, execute_eval_request};
use crate::traits::{CliCommand, CliContext};

/// Executes `rscue eval`.
#[derive(Clone, Debug)]
pub struct EvalCommand {
    /// The args.
    pub args: EvalArgs,
    /// The all errors.
    pub all_errors: bool,
}

impl EvalCommand {
    #[must_use]
    /// Creates a new instance.
    pub fn new(args: EvalArgs, all_errors: AllErrors) -> Self {
        let all_errors = matches!(all_errors, AllErrors::Yes);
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
            skip_teardown: true,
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

        let mut plan = BatchRenderPlan::new(
            format,
            if require_concrete {
                RequireConcrete::Yes
            } else {
                RequireConcrete::No
            },
        );
        if format == ExportFormat::Cue {
            let mut options = if self.args.all {
                CueOptions::all()
            } else {
                CueOptions::eval()
            };
            if self.args.show_hidden {
                options = options.with_hidden(Include::Yes);
            }
            if self.args.show_optional {
                options = options.with_optional(Include::Yes);
            }
            if self.args.show_attributes {
                options = options.with_attributes(Include::Yes);
            }
            if self.args.is_concrete() {
                options = options.with_concrete_only(ConcreteOnly::Yes);
                if !self.args.all {
                    options = options.with_definitions(Include::No);
                }
            }
            plan.exporter = AnyExporter::Cue(CueExporter::new(options));
            if self.args.expressions.is_empty() {
                plan.package_header = self.args.package.as_deref().filter(|pkg| !pkg.is_empty());
            }
            plan.expression_headers = self.args.expressions.len() > 1;
        }

        render_batch(RenderBatchArgs {
            ctx,
            batch: &batch,
            plan: &plan,
            all_errors: self.all_errors,
            outfile: self.args.outfile.as_deref(),
        })?;
        Ok(0)
    }
}
