//! `infrastructure.state.s3.context.NAME` becomes scoped credential fields.

use super::source::Problem;
use super::{Edit, Run};
use serde_json::Value;

/// Whether the project's S3 state names credentials for contexts.
pub(super) fn has_state_context(project: &Value) -> bool {
    project
        .pointer("/infrastructure/state/s3/context")
        .is_some()
}

/// Rewrite the state contexts of every file that has them.
pub(super) fn rewrite_all(run: &mut Run<'_>) {
    let files: Vec<String> = run.files.keys().cloned().collect();
    for file in files {
        let Some(state) = run.files.get(&file) else {
            continue;
        };
        let schema = state.findings.schema_alias.clone();
        match state.source.state_context_edits(schema.as_deref()) {
            Ok(edits) => {
                if let Some(state) = run.files.get_mut(&file) {
                    state
                        .edits
                        .extend(edits.into_iter().map(|(start, end, text)| Edit {
                            start,
                            end,
                            text,
                        }));
                }
            }
            Err(problems) => {
                let list: &mut Vec<Problem> = run.problems.entry(file).or_default();
                list.extend(problems);
            }
        }
    }
}
