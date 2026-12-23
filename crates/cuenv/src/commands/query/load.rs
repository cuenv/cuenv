//! Read every project of a module, without changing anything.
//!
//! Like `cuenv info`, this evaluates each `env.cue` directory on its own and
//! never runs a sync, so querying a module cannot rewrite its files.

use crate::commands::CommandExecutor;
use crate::commands::task::list_builder;
use cuenv_core::Result;
use cuenv_core::manifest::Project;
use cuenv_task_exec::TaskIndex;
use std::path::{Path, PathBuf};

/// A project of the module with its tasks indexed.
#[derive(Debug)]
pub struct LoadedProject {
    /// The project's `name`.
    pub name: String,
    /// The project's directory, relative to the module root, written with `/`.
    pub path: String,
    /// The project's directory.
    pub directory: PathBuf,
    /// The project as evaluated, with workspace contributors applied.
    pub project: Project,
    /// Every addressable task of the project.
    pub index: TaskIndex,
}

/// Every project of a module, ordered by name and then path.
#[derive(Debug)]
pub struct LoadedModule {
    /// The directory that holds `cue.mod`.
    pub root: PathBuf,
    /// The module's projects.
    pub projects: Vec<LoadedProject>,
}

/// Where to read a module from.
#[derive(Debug, Clone, Copy)]
pub struct ModuleSource<'source> {
    /// A directory inside the module.
    pub path: &'source str,
    /// The CUE package of the `env.cue` files.
    pub package: &'source str,
}

/// Evaluate the module that holds `source.path`.
///
/// This is the evaluation `cuenv ci` and `cuenv sync -A` read, with
/// autosync off, so querying a module cannot rewrite its files. A project
/// that does not load is reported on stderr and left out.
///
/// # Errors
///
/// Returns an error when `source.path` is not inside a CUE module, the module
/// has no `env.cue` of the package, or it does not evaluate.
pub fn load_module(source: ModuleSource<'_>) -> Result<LoadedModule> {
    let executor = CommandExecutor::new(source.package.to_owned());
    executor.disable_autosync();
    let module = executor.discover_all_modules(Path::new(source.path))?;
    let root = module.root.clone();

    let mut projects = Vec::new();
    for instance in module.projects() {
        let directory = root.join(&instance.path);
        let path = slash_path(&instance.path);
        match load_project(instance, &directory) {
            Ok((project, index)) => projects.push(LoadedProject {
                name: project.name.clone(),
                path,
                directory,
                project,
                index,
            }),
            Err(error) => cuenv_events::emit_stderr!(format!(
                "warning: skipped project {path}, which does not load: {error}"
            )),
        }
    }
    projects.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.path.cmp(&b.path)));
    Ok(LoadedModule { root, projects })
}

fn load_project(
    instance: &cuenv_core::module::Instance,
    directory: &Path,
) -> Result<(Project, TaskIndex)> {
    let mut project = instance.to_project()?;
    let index = list_builder::prepare_task_index(&mut project, directory)?;
    Ok((project, index))
}

/// A relative path written with `/` on every platform.
fn slash_path(path: &Path) -> String {
    let parts: Vec<_> = path
        .components()
        .filter_map(|component| match component {
            std::path::Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    if parts.is_empty() {
        ".".to_owned()
    } else {
        parts.join("/")
    }
}
