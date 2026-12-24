//! GitHub workflow sync operations.

mod batch;
mod implementation;
pub(super) mod infrastructure;
mod matrix;

#[cfg(test)]
pub(super) use implementation::has_matrix_tasks;
pub(super) use implementation::{
    GithubSyncRequest, WorkflowsRequest, execute_sync_github, leftover_workflows,
    shared_workflow_needs_module,
};
