//! `cuenv query`: the projects and tasks of a module as JSON.
//!
//! The output is a stable contract for scripts and agents (see [`model`]),
//! so it is always JSON, never colored, and reads the module without
//! changing it.

mod affected;
mod filter;
mod load;
mod model;

#[cfg(test)]
mod model_tests;

pub use affected::AffectedBase;
pub use filter::{ProjectFilter, TaskFilter};
pub use model::QUERY_VERSION;

use affected::{AffectedSet, affected_tasks};
use cuenv_core::Result;
use filter::{Glob, has_labels, sort_projects, sort_tasks};
use load::{LoadedModule, ModuleSource, load_module};
use model::{ProjectEntry, ProjectsOutput, TaskPlace, TasksOutput, task_entry};

/// What to list.
#[derive(Debug, Clone)]
pub enum QueryTarget {
    /// The module's projects.
    Projects(ProjectFilter),
    /// The tasks of the module's projects.
    Tasks(TaskFilter),
}

/// A query of a module.
#[derive(Debug, Clone)]
pub struct QueryRequest {
    /// A directory inside the module.
    pub path: String,
    /// The CUE package of the `env.cue` files.
    pub package: String,
    /// What to list.
    pub target: QueryTarget,
}

/// Run a query and return its JSON.
///
/// # Errors
///
/// Returns an error when the module cannot be read, a glob is invalid, or
/// `--affected` cannot read the git changes.
pub async fn execute_query(request: QueryRequest) -> Result<String> {
    let module = load_module(ModuleSource {
        path: &request.path,
        package: &request.package,
    })?;
    match request.target {
        QueryTarget::Projects(filter) => to_json(&query_projects(&module, filter).await?),
        QueryTarget::Tasks(filter) => to_json(&query_tasks(&module, filter).await?),
    }
}

async fn query_projects(module: &LoadedModule, filter: ProjectFilter) -> Result<ProjectsOutput> {
    let name = Glob::new("--name", filter.name.as_deref())?;
    let affected = match &filter.affected {
        Some(base) => Some(affected_tasks(module, base).await?),
        None => None,
    };
    let mut projects: Vec<ProjectEntry> = module
        .projects
        .iter()
        .filter(|project| name.matches(&project.name))
        .filter(|project| {
            affected
                .as_ref()
                .is_none_or(|set| set.selects_project(&project.path))
        })
        .map(|project| ProjectEntry {
            name: project.name.clone(),
            path: project.path.clone(),
            display_name: project.project.display_name.clone(),
            group: project.project.group.clone(),
        })
        .collect();
    sort_projects(&mut projects);
    Ok(ProjectsOutput {
        version: QUERY_VERSION,
        projects,
    })
}

async fn query_tasks(module: &LoadedModule, filter: TaskFilter) -> Result<TasksOutput> {
    let project_glob = Glob::new("--project", filter.project.as_deref())?;
    let name_glob = Glob::new("--name", filter.name.as_deref())?;
    let affected: Option<AffectedSet> = match &filter.affected {
        Some(base) => Some(affected_tasks(module, base).await?),
        None => None,
    };
    let mut tasks = Vec::new();
    for project in module
        .projects
        .iter()
        .filter(|project| project_glob.matches(&project.name))
    {
        let place = TaskPlace {
            project: &project.name,
            path: &project.path,
        };
        for entry in project.index.list() {
            if !name_glob.matches(&entry.name) {
                continue;
            }
            if affected
                .as_ref()
                .is_some_and(|set| !set.selects_task(&project.path, &entry.name))
            {
                continue;
            }
            let described = task_entry(&place, entry);
            if has_labels(&described, &filter.labels) {
                tasks.push(described);
            }
        }
    }
    sort_tasks(&mut tasks);
    Ok(TasksOutput {
        version: QUERY_VERSION,
        tasks,
    })
}

fn to_json<T: serde::Serialize>(output: &T) -> Result<String> {
    serde_json::to_string_pretty(output).map_err(|error| {
        cuenv_core::Error::configuration(format!("Failed to serialize JSON: {error}"))
    })
}
