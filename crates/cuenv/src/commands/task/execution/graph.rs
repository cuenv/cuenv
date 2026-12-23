//! `cuenv task --graph`: draw the graph of the selected tasks.

use super::context::{TaskExecutionContext, TaskExecutionInput};
use super::selection::{self, TaskResolution};
use crate::commands::task::graph_view::{AffectedMarks, GraphDirection, GraphOptions, GraphView};
use cuenv_core::Result;
use cuenv_core::tasks::TaskNode;

/// What to draw, and what it is drawn from.
pub(super) struct GraphRequest<'request> {
    pub(super) input: &'request TaskExecutionInput<'request>,
    pub(super) context: &'request TaskExecutionContext,
    pub(super) resolution: &'request TaskResolution,
    pub(super) options: GraphOptions,
}

/// Draw what `resolution` would run, or what depends on it, and run nothing.
pub(super) async fn draw_task_graph(request: GraphRequest<'_>) -> Result<String> {
    let GraphRequest {
        input,
        context,
        resolution,
        options,
    } = request;
    let view = match options.direction {
        GraphDirection::Dependencies => {
            let graph = resolution
                .scope
                .graph([resolution.graph_root_name.as_str()])?;
            let hidden = resolution
                .root_is_stand_in
                .then_some(resolution.graph_root_name.as_str());
            GraphView::from_graph(&graph, hidden)?
        }
        GraphDirection::Dependents => {
            let Some(task) = input.task_name else {
                return Err(cuenv_core::Error::configuration(
                    "--dependents needs a task name",
                ));
            };
            let whole = selection::resolve_whole_project(input, context)?;
            let graph = whole.scope.graph([whole.graph_root_name.as_str()])?;
            GraphView::from_graph(&graph, Some(whole.graph_root_name.as_str()))?
                .dependents_of(task)?
        }
    };

    let view = match options.marks {
        AffectedMarks::Off => view,
        AffectedMarks::On => {
            let marked = affected_among(&view, input, context).await?;
            view.with_marked(marked)
        }
    };
    Ok(drawing(&view, options))
}

/// The tasks of the view that `--affected` would select. A task of another
/// project, or one that is a step of a sequence, is not compared.
async fn affected_among(
    view: &GraphView,
    input: &TaskExecutionInput<'_>,
    context: &TaskExecutionContext,
) -> Result<Vec<String>> {
    let candidates: Vec<String> = view
        .names()
        .filter(|name| {
            context
                .local_tasks
                .get(name)
                .is_some_and(|node| matches!(node, TaskNode::Task(_)))
        })
        .map(str::to_string)
        .collect();
    super::affected::filter_affected_candidates(candidates, context, input.affected.base_ref())
        .await
}

/// The view as the command prints it: the printer ends the text with a
/// newline of its own.
pub(super) fn drawing(view: &GraphView, options: GraphOptions) -> String {
    view.render(options.format)
        .trim_end_matches('\n')
        .to_string()
}
