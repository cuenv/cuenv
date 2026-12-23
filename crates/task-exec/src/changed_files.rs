//! The changed-files argument of a task (`schema.#ChangedFiles`).
//!
//! A task whose `args` hold the placeholder gets one argument per file in its
//! place: the files among its own path `inputs` that changed and match the
//! argument's filter. The expansion happens just before the action key is
//! built, so the key covers the arguments the process receives, and a cached
//! result is only ever reused for the same list.
//!
//! What counts as changed is the run's [`ChangeScope`]: the files a
//! comparison with a base found, or nothing known, in which case every file
//! the filter matches among the inputs counts, as if the whole project had
//! changed.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use super::cache::HasherRoot;
use cuenv_core::{Error, Result};
use cuenv_manifest::tasks::{CHANGED_FILES_PREFIX, ChangedFilesArg, Input, Task};
use cuenv_vcs::pattern::PathFilter;

/// The most bytes an expanded argument list may add to a command.
///
/// Operating systems cap a command's arguments and environment together
/// (about 1 MiB on macOS, 2 MiB on Linux, 128 KiB for a single argument on
/// Linux). A list beyond this fails with a message instead of an obscure
/// `E2BIG` from the kernel.
pub const MAX_EXPANDED_BYTES: usize = 256 * 1024;

/// What a run knows about the files it changed.
#[derive(Debug, Clone, Default)]
pub enum ChangeScope {
    /// Nothing is known: no `--affected`, or no base to compare with. Every
    /// file a filter matches among a task's inputs counts as changed.
    #[default]
    Unknown,
    /// A comparison with a base found these files.
    Compared(Arc<ComparedFiles>),
}

/// The files a comparison found, relative to the checkout they were found in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComparedFiles {
    checkout_root: PathBuf,
    files: BTreeSet<PathBuf>,
}

impl ChangeScope {
    /// A comparison that found `files`, relative to `checkout_root`.
    #[must_use]
    pub fn compared(
        checkout_root: impl Into<PathBuf>,
        files: impl IntoIterator<Item = PathBuf>,
    ) -> Self {
        Self::Compared(Arc::new(ComparedFiles {
            checkout_root: checkout_root.into(),
            files: files.into_iter().collect(),
        }))
    }

    /// Whether `absolute` changed. `None` when the scope cannot tell: nothing
    /// is known, or the file lies outside the checkout compared.
    fn changed(&self, absolute: &Path) -> Option<bool> {
        let Self::Compared(compared) = self else {
            return None;
        };
        let relative = absolute.strip_prefix(&compared.checkout_root).ok()?;
        Some(compared.files.contains(relative))
    }
}

/// What a task's arguments became.
#[derive(Debug)]
pub(crate) enum Expansion {
    /// The task, with its placeholders replaced.
    Task(Box<Task>),
    /// A placeholder matched no file: running the tool without files would
    /// mean "everything" to most of them, so the task does not run.
    NothingChanged,
}

/// The pieces an expansion needs.
pub(crate) struct ExpandRequest<'request> {
    pub(crate) task_name: &'request str,
    pub(crate) task: &'request Task,
    pub(crate) project_root: &'request Path,
    pub(crate) workdir: &'request Path,
    pub(crate) hasher: HasherRoot<'request>,
}

/// Replaces the changed-files placeholders of `request.task`.
///
/// # Errors
///
/// Returns an error when the task declares no path input to take files from,
/// a filter is not a valid pattern, the inputs cannot be resolved, a path is
/// not valid UTF-8, or the list does not fit in a command.
pub(crate) async fn expand(scope: &ChangeScope, request: ExpandRequest<'_>) -> Result<Expansion> {
    let ExpandRequest {
        task_name,
        task,
        project_root,
        workdir,
        hasher,
    } = request;

    let patterns: Vec<String> = task
        .inputs
        .iter()
        .filter_map(|input| match input {
            Input::Path(path) => Some(path.clone()),
            _ => None,
        })
        .collect();
    if patterns.is_empty() {
        return Err(Error::configuration(format!(
            "task '{task_name}' uses schema.#ChangedFiles but declares no path inputs to take the \
             files from; add `inputs: [\"src/**\"]`"
        )));
    }

    let candidates = super::cache::resolve_input_paths(
        super::cache::InputPaths {
            task_name,
            patterns: &patterns,
            project_root,
        },
        hasher,
    )
    .await?;

    let mut args = Vec::with_capacity(task.args.len());
    let mut added = 0_usize;
    for argument in &task.args {
        let Some(request) = ChangedFilesArg::parse(argument) else {
            if argument.starts_with(CHANGED_FILES_PREFIX) {
                return Err(Error::configuration(format!(
                    "task '{task_name}' has a changed-files argument that cannot be read: {argument}"
                )));
            }
            args.push(argument.clone());
            continue;
        };
        let filter = PathFilter::new(&request.filter)
            .map_err(|message| Error::configuration(format!("task '{task_name}': {message}")))?;

        let mut files = Vec::new();
        for relative in &candidates {
            let Some(text) = relative.to_str() else {
                return Err(Error::configuration(format!(
                    "task '{task_name}': input path {} is not valid UTF-8",
                    relative.display()
                )));
            };
            if !filter.matches(text) {
                continue;
            }
            let absolute = project_root.join(relative);
            // A file the comparison cannot speak for counts as changed, as
            // when nothing is known: leaving it out would hide it.
            if scope.changed(&absolute).unwrap_or(true) {
                files.push(path_from(workdir, &absolute));
            }
        }
        files.sort();
        files.dedup();
        if files.is_empty() {
            return Ok(Expansion::NothingChanged);
        }
        added += files.iter().map(|file| file.len() + 1).sum::<usize>();
        if added > MAX_EXPANDED_BYTES {
            return Err(Error::configuration(format!(
                "task '{task_name}': the changed files do not fit in one command ({added} bytes, \
                 limit {MAX_EXPANDED_BYTES}); narrow the filter or run it on fewer files"
            )));
        }
        args.extend(files);
    }

    let mut expanded = task.clone();
    expanded.args = args;
    Ok(Expansion::Task(Box::new(expanded)))
}

/// `absolute` as a path relative to `from`, spelled with `/`.
fn path_from(from: &Path, absolute: &Path) -> String {
    let relative = relative_path(from, absolute);
    relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

fn relative_path(from: &Path, to: &Path) -> PathBuf {
    let from: Vec<Component<'_>> = from.components().collect();
    let to: Vec<Component<'_>> = to.components().collect();
    let shared = from
        .iter()
        .zip(&to)
        .take_while(|(left, right)| left == right)
        .count();
    let mut relative = PathBuf::new();
    for _ in &from[shared..] {
        relative.push("..");
    }
    for component in &to[shared..] {
        relative.push(component.as_os_str());
    }
    relative
}

#[cfg(test)]
#[path = "changed_files_tests.rs"]
mod tests;
