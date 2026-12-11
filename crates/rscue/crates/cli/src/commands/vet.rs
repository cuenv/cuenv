//! `rscue vet` subcommand implementation.

use rscue_core::{Diagnostic, Severity, Span};
use rscue_evaluator::{EvalOptions, TagBinding};

use crate::args::VetArgs;
use crate::diag::collect_value_diagnostics;
use crate::error::CliError;
use crate::target::{EvalRequest, execute_eval_request};
use crate::traits::{CliCommand, CliContext};

/// Executes `rscue vet`.
#[derive(Clone, Debug)]
pub struct VetCommand {
    pub args: VetArgs,
    pub all_errors: bool,
}

impl VetCommand {
    pub fn new(args: VetArgs, all_errors: bool) -> Self {
        Self { args, all_errors }
    }
}

impl CliCommand for VetCommand {
    fn name(&self) -> &'static str {
        "vet"
    }

    fn execute(&self, ctx: &mut CliContext<'_>) -> Result<i32, CliError> {
        let check_concrete = self.args.concrete != Some(false);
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
            concrete: check_concrete,
            all_definitions: false,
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
                expressions: &[],
                schemas: &self.args.schemas,
                independent_data_docs: true,
                require_schema_for_data: true,
            },
        )?;

        let mut hard_errors: Vec<Diagnostic> = batch
            .diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .cloned()
            .collect();
        let mut incomplete_errors: Vec<Diagnostic> = Vec::new();

        for (_, val) in &batch.items {
            let collected = collect_value_diagnostics(val, self.all_errors);
            hard_errors.extend(collected.hard_errors);
            incomplete_errors.extend(collected.incomplete_errors);
            if !self.all_errors && !hard_errors.is_empty() {
                break;
            }
        }

        if !hard_errors.is_empty() {
            if !self.all_errors {
                hard_errors.truncate(1);
            }
            let count = hard_errors.len();
            ctx.emit_diagnostics(&hard_errors, &batch.source_map)?;
            return Err(CliError::Reported { count });
        }

        if !incomplete_errors.is_empty() {
            match self.args.concrete {
                Some(false) => return Ok(0),
                Some(true) => {
                    if !self.all_errors {
                        incomplete_errors.truncate(1);
                    }
                    let count = incomplete_errors.len();
                    ctx.emit_diagnostics(&incomplete_errors, &batch.source_map)?;
                    return Err(CliError::Reported { count });
                }
                None => {
                    let diag = Diagnostic::error(
                        Span::dummy(),
                        "some instances are incomplete; use the -c flag to show errors or -c=false to allow incomplete instances",
                    );
                    ctx.emit_diagnostics(&[diag], &batch.source_map)?;
                    return Err(CliError::Reported { count: 1 });
                }
            }
        }

        Ok(0)
    }
}
