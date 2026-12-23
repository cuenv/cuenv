//! Which tasks of a module the changed files affect.
//!
//! The same engine as `cuenv task --affected` and `cuenv ci`, run for every
//! project of the module: it fails closed, so whatever cannot be shown to be
//! unaffected is reported as affected.

use super::load::LoadedModule;
use cuenv_ci::affected::{AffectedProjects, ChangedInputs, CheckoutAnchors, CheckoutFrame};
use cuenv_ci::configuration::{ConfigurationSources, ProjectInstance};
use cuenv_ci::provider::{CIProvider, ChangedFiles, LocalProvider};
use cuenv_core::Result;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

/// What to compare the working tree with.
#[derive(Debug, Clone, Default)]
pub struct AffectedBase {
    /// A git ref to compare against (its merge base with `HEAD`, plus
    /// uncommitted changes). Without one, uncommitted changes against `HEAD`.
    pub from: Option<String>,
}

/// The tasks the changes affect.
#[derive(Debug)]
pub enum AffectedSet {
    /// Nothing could be compared with the changes, so everything is selected.
    Everything,
    /// The affected tasks of each project, by project path.
    Tasks(HashMap<String, HashSet<String>>),
}

impl AffectedSet {
    /// Whether the task of the project at `path` is affected.
    #[must_use]
    pub fn selects_task(&self, path: &str, task: &str) -> bool {
        match self {
            Self::Everything => true,
            Self::Tasks(tasks) => tasks.get(path).is_some_and(|names| names.contains(task)),
        }
    }

    /// Whether any task of the project at `path` is affected.
    #[must_use]
    pub fn selects_project(&self, path: &str) -> bool {
        match self {
            Self::Everything => true,
            Self::Tasks(tasks) => tasks.get(path).is_some_and(|names| !names.is_empty()),
        }
    }
}

/// Compute the affected tasks of every project of `module`.
///
/// # Errors
///
/// Returns an error when git changes cannot be read at all.
pub async fn affected_tasks(module: &LoadedModule, base: &AffectedBase) -> Result<AffectedSet> {
    let provider = match &base.from {
        Some(reference) => LocalProvider::with_base_ref(reference.clone()),
        None => LocalProvider::detect()
            .ok_or_else(|| cuenv_core::Error::configuration("local VCS provider unavailable"))?,
    };
    let changed_files = match provider.changed_files().await? {
        ChangedFiles::Compared(files) => files,
        ChangedFiles::NoBase(why) => {
            cuenv_events::emit_stderr!(format!("warning: {why}"));
            return Ok(AffectedSet::Everything);
        }
    };
    Ok(compare(module, &changed_files))
}

/// Compare the projects of `module` with checkout-relative `changed_files`.
fn compare(module: &LoadedModule, changed_files: &[PathBuf]) -> AffectedSet {
    let frame = CheckoutFrame::around(&module.root);
    let Some(module_prefix) = frame.place(&module.root) else {
        cuenv_events::emit_stderr!(format!(
            "warning: the module at {} is outside the checkout at {}, so inputs cannot be \
             compared with changes; selecting everything",
            module.root.display(),
            frame.root().display()
        ));
        return AffectedSet::Everything;
    };

    let mut all_projects = HashMap::new();
    for loaded in &module.projects {
        if let Some(place) = frame.place(&loaded.directory) {
            all_projects.insert(loaded.name.clone(), (place, loaded.project.clone()));
        }
    }
    let anchors = CheckoutAnchors {
        projects: &all_projects,
        module_root: Some(module_prefix.as_path()),
    };

    // The CUE that evaluates a project decides its tasks, inputs and
    // dependencies: when it changed, no declared input says which tasks did.
    let changed_configuration: HashSet<PathBuf> = module
        .projects
        .iter()
        .filter_map(|loaded| {
            let place = frame.place(&loaded.directory)?;
            configuration_changed(
                ProjectInstance {
                    module_root: &module.root,
                    directory: &loaded.directory,
                    module_prefix: &module_prefix,
                },
                changed_files,
            )
            .then_some(place)
        })
        .collect();

    let mut selected = HashMap::new();
    for loaded in &module.projects {
        let names: Vec<String> = loaded
            .index
            .list()
            .iter()
            .map(|entry| entry.name.clone())
            .collect();
        let Some(project_rel) = frame.place(&loaded.directory) else {
            cuenv_events::emit_stderr!(format!(
                "warning: project {} is outside the checkout, so its inputs cannot be compared \
                 with changes; selecting all its tasks",
                loaded.path
            ));
            selected.insert(loaded.path.clone(), names.into_iter().collect());
            continue;
        };
        let affected = cuenv_ci::affected::compute_affected_tasks(
            ChangedInputs {
                files: changed_files,
                project_root: &project_rel,
                anchors: &anchors,
            },
            &names,
            &AffectedProjects {
                project: &loaded.project,
                all_projects: &all_projects,
                checkout_root: Some(frame.root()),
                changed_configuration: Some(&changed_configuration),
            },
        );
        selected.insert(loaded.path.clone(), affected.into_iter().collect());
    }
    AffectedSet::Tasks(selected)
}

/// Whether the CUE files the project is evaluated from changed.
fn configuration_changed(instance: ProjectInstance<'_>, changed_files: &[PathBuf]) -> bool {
    ConfigurationSources::load(instance).is_ok_and(|sources| sources.changed_by(changed_files))
}
