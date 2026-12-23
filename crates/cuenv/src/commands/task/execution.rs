//! Task selection and execution.

mod affected;
mod context;
mod environments;
mod graph;
mod help;
mod implementation;
mod listing;
mod picker;
mod selection;

pub(super) use implementation::execute_task_impl;
