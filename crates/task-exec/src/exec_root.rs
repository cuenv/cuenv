//! Per-action exec roots: the directory a sandboxed task actually runs in.
//!
//! A task under [`Sandbox::Dir`](cuenv_core::tasks::Sandbox::Dir) does not run
//! in the project. It runs in a directory built from its declared inputs, and
//! only its declared outputs come back. This isolates relative workspace
//! access; it does not prevent a command from opening an absolute host path.
//!
//! Strict shared-cache publication needs an OS-level filesystem boundary in
//! addition to this execution root, so remote uploads remain disabled.

use cuenv_cas::{Cas, Digest, LinkPolicy, LinkSite, TreeStore};
use cuenv_core::{Error, Result};
use cuenv_vcs::{HashedInput, SCRATCH_PREFIX};
use sha2::{Digest as _, Sha256};
use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// A materialized exec root, removed when dropped.
///
/// Dropping cleans up on the success path *and* on every error path, which is
/// the reason this is a guard rather than a pair of functions: a task that
/// fails mid-run would otherwise leave its inputs behind, and the next run of
/// the same action would find a directory it did not build.
#[derive(Debug)]
pub struct ExecRoot {
    path: PathBuf,
    /// Files staged as second names for blobs of the store, which the task
    /// must not have written to; see [`ExecRoot::verify_staged`].
    shared: std::sync::Mutex<Vec<cuenv_cas::SharedFile>>,
}

impl ExecRoot {
    /// The directory the task should run in.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Resolve and create the action working directory inside this root.
    ///
    /// # Errors
    ///
    /// Returns an error when `relative` escapes the root or the directory
    /// cannot be created.
    pub fn workdir(&self, relative: &Path) -> Result<PathBuf> {
        let workdir = safe_join(self.path(), relative)?;
        std::fs::create_dir_all(&workdir)
            .map_err(|e| Error::io_with_path("create action workdir", workdir.clone(), e))?;
        Ok(workdir)
    }
}

impl Drop for ExecRoot {
    fn drop(&mut self) {
        // A failure to clean up is worth knowing about but never worth
        // failing a task that already finished.
        if let Err(error) = std::fs::remove_dir_all(&self.path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(
                path = %self.path.display(),
                error = %error,
                "could not remove exec root"
            );
        }
    }
}

/// A uniquely named scratch directory, removed when dropped.
///
/// Every transient directory cuenv creates inside a workspace — staging a
/// cache hit, projecting a first run's outputs, backing up the outputs they
/// replace — is one of these. They share [`SCRATCH_PREFIX`] so that input
/// hashing and output collection can recognise and skip them.
///
/// Staging happens beside the destination rather than under the cache root so
/// that installing is a same-filesystem rename; a directory under
/// `$XDG_CACHE_HOME` would degrade to a copy whenever the cache and the
/// workspace sit on different devices.
pub(crate) struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    pub(crate) fn create(parent: &Path) -> Result<Self> {
        static INVOCATION: AtomicU64 = AtomicU64::new(0);

        loop {
            let suffix = INVOCATION.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!("{SCRATCH_PREFIX}{}-{suffix}", std::process::id()));
            match std::fs::create_dir(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => {
                    return Err(Error::io_with_path("create scratch directory", path, error));
                }
            }
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(
                path = %self.path.display(),
                %error,
                "could not remove scratch directory"
            );
        }
    }
}

/// Build an exec root under `cache_root` holding exactly `inputs`.
///
/// Each input is copied and the staged copy is verified against the digest
/// produced during input resolution. Hard links are deliberately forbidden:
/// writing a hard-linked sandbox input would mutate the source workspace.
///
/// # Errors
///
/// Returns an error if the root cannot be created, if an input's destination
/// escapes the root, or if an input can be neither linked nor copied.
pub fn prepare(cache_root: &Path, action_digest: &str, inputs: &[HashedInput]) -> Result<ExecRoot> {
    static INVOCATION: AtomicU64 = AtomicU64::new(0);

    let parent = cache_root.join("exec");
    std::fs::create_dir_all(&parent)
        .map_err(|e| Error::io_with_path("create exec root parent", parent.clone(), e))?;
    let path = loop {
        let suffix = INVOCATION.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!("{action_digest}-{}-{suffix}", std::process::id()));
        match std::fs::create_dir(&candidate) {
            Ok(()) => break candidate,
            // Another invocation took this name; try the next suffix.
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(Error::io_with_path("create exec root", candidate, error));
            }
        }
    };

    let root = ExecRoot {
        path,
        shared: std::sync::Mutex::new(Vec::new()),
    };
    for input in inputs.iter().filter(|input| !input.is_tree()) {
        let destination = safe_join(root.path(), &input.relative_path)?;
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                Error::io_with_path("create exec root directory", parent.to_path_buf(), e)
            })?;
        }
        match &input.link_target {
            Some(target) => place_link(input, target, &destination)?,
            None => place(input, &destination)?,
        }
    }
    // Links may point into a directory that is staged from the store, which
    // happens after this; `ExecRoot::stage_trees` then does the check.
    if !inputs.iter().any(HashedInput::is_tree) {
        check_links_resolve(root.path(), inputs)?;
    }

    tracing::debug!(
        path = %root.path().display(),
        inputs = inputs.len(),
        "prepared exec root"
    );
    Ok(root)
}

/// What [`ExecRoot::stage_trees`] stages, and from where.
#[derive(Clone, Copy)]
pub struct StageTrees<'stage> {
    /// The store the directories are in.
    pub cas: &'stage dyn Cas,
    /// The action's inputs, of which only directories held in the store are
    /// staged here; [`prepare`] staged the rest.
    pub inputs: &'stage [HashedInput],
}

impl ExecRoot {
    /// Stage every input that names a directory held in the store, then check
    /// that every link in the root, staged now or by [`prepare`], leads to
    /// something staged.
    ///
    /// A directory is written from the store's blobs; nothing about it is read
    /// from the workspace. A link the directory holds may point outside it,
    /// as a workspace member's `node_modules` links to a sibling package, but
    /// only to something the task declared.
    ///
    /// # Errors
    ///
    /// Returns an error if a directory cannot be written from the store, or a
    /// link leads to something that is not staged.
    pub async fn stage_trees(&self, input: StageTrees<'_>) -> Result<()> {
        let StageTrees { cas, inputs } = input;
        let mut tree_links = Vec::new();
        for input in inputs.iter().filter(|input| input.is_tree()) {
            let Some(root) = &input.tree else { continue };
            let destination = safe_join(self.path(), &input.relative_path)?;
            if let Some(parent) = destination.parent() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    Error::io_with_path("create exec root directory", parent.to_path_buf(), e)
                })?;
            }
            let digest = Digest {
                hash: root.hash.clone(),
                size_bytes: root.size_bytes,
            };
            // The directory may link to anything in the root, never above it.
            let policy = LinkPolicy::within_ancestors(input.relative_path.components().count());
            let store = TreeStore::new(cas, policy);
            let written = match store.stage_input(&digest, &destination).await {
                Ok(staged) => staged,
                Err(error) => {
                    // The directory is on disk, because a task of this run
                    // built or restored it, so a store that lost some of its
                    // files can have them back, provided the directory is
                    // still what the key says it is.
                    heal_from_disk(&store, input, &destination).await.map_err(|healed| {
                        Error::configuration(format!(
                            "stage '{}' from the store: {error}; and it could not be restored from \
                             the workspace: {healed}",
                            input.relative_path.display()
                        ))
                    })?
                }
            };
            tree_links.extend(
                written
                    .links
                    .into_iter()
                    .map(|link| (input.relative_path.join(link.path), link.target)),
            );
            self.shared
                .lock()
                .map_err(|_| Error::configuration("exec root state was poisoned"))?
                .extend(
                    written
                        .shared
                        .into_iter()
                        .map(|file| file.under(&input.relative_path)),
                );
        }
        for (at, target) in &tree_links {
            if cuenv_vcs::link_destination(at, target).is_none() {
                return Err(Error::configuration(format!(
                    "link '{}' points outside the execution root ('{target}')",
                    at.display()
                )));
            }
            if std::fs::metadata(self.path().join(at)).is_err() {
                return Err(Error::configuration(format!(
                    "link '{}' points at '{target}', which is not one of the task's inputs; \
                     declare what it points at",
                    at.display()
                )));
            }
        }
        check_links_resolve(self.path(), inputs)
    }
}

impl ExecRoot {
    /// Check that the task wrote to none of the files that are the store's
    /// own, and evict the blob of each it did.
    ///
    /// Staging a directory gives each of its plain files a second name for its
    /// blob instead of a copy. A task that writes to one writes the blob, and
    /// the next task to be staged from it would run on bytes the digest does
    /// not describe, so a write is an error and the blob is gone from the
    /// store before anything else can be staged from it.
    ///
    /// # Errors
    ///
    /// Returns an error naming the first file written to.
    pub async fn verify_staged(&self, cas: &dyn Cas) -> Result<()> {
        let shared = std::mem::take(
            &mut *self
                .shared
                .lock()
                .map_err(|_| Error::configuration("exec root state was poisoned"))?,
        );
        let damaged = cuenv_cas::sweep(cas, self.path(), &shared)
            .await
            .map_err(|e| Error::configuration(e.to_string()))?;
        match damaged.first() {
            Some(first) => Err(Error::configuration(format!(
                "'{}' changed while the task ran ({} such files in all): it is a file of an input \
                 directory staged from the store, written to by this task or by another that \
                 shared it. Inputs are read-only, so write what a task produces to an output \
                 path",
                first.display(),
                damaged.len()
            ))),
            None => Ok(()),
        }
    }
}

/// Put a directory's files back into the store from where it sits on disk,
/// then stage it again.
///
/// The directory is trusted only if it is what the key says: stored afresh it
/// must have the digest the input names, or nothing is staged.
async fn heal_from_disk(
    store: &TreeStore<'_>,
    input: &HashedInput,
    destination: &Path,
) -> Result<cuenv_cas::StagedTree> {
    let Some(root) = &input.tree else {
        return Err(Error::configuration("input is not a stored directory"));
    };
    let rebuilt = store
        .build_output(&input.absolute_path)
        .await
        .map_err(|e| Error::configuration(e.to_string()))?;
    if rebuilt.root_directory_digest.hash != root.hash {
        return Err(Error::configuration(format!(
            "'{}' no longer holds what the task that built it left there; run that task again",
            input.absolute_path.display()
        )));
    }
    std::fs::remove_dir_all(destination).map_err(|e| {
        Error::io_with_path(
            "clear partly staged directory",
            destination.to_path_buf(),
            e,
        )
    })?;
    store
        .stage_input(&rebuilt.root_directory_digest, destination)
        .await
        .map_err(|e| Error::configuration(e.to_string()))
}

/// Inputs to [`project_outputs`].
#[derive(Clone, Copy)]
pub struct ProjectOutputs<'project> {
    /// Root containing the completed task's outputs.
    pub exec_root: &'project Path,
    /// Live workspace directory that owns the declarations.
    pub workdir: &'project Path,
    /// Paths produced by this invocation.
    pub resolved: &'project [PathBuf],
    /// Paths currently owned by the declarations in the live workspace.
    pub existing: &'project [PathBuf],
    /// Cache root, where the lock that serialises writers of one workspace lives.
    pub cache_root: &'project Path,
}

/// Copy the task's declared outputs out of the exec root and into `workdir`.
///
/// Without this the user would run a build and find nothing built: the exec
/// root is transient, so an output that stays there is an output that was
/// thrown away. Only declared outputs are projected, which is the other half
/// of the contract — a task that writes somewhere it did not declare loses
/// that write, visibly, on the first run rather than mysteriously on the
/// hundredth.
///
/// An output may name a directory. `outputs: ["dist"]` is how most real tasks
/// describe what they produce, and since isolation is the default, refusing a
/// directory here would fail builds that have always worked.
///
/// # Errors
///
/// Returns an error if an output cannot be copied into `workdir`.
pub fn project_outputs(input: ProjectOutputs<'_>) -> Result<()> {
    let ProjectOutputs {
        exec_root,
        workdir,
        resolved,
        existing,
        cache_root,
    } = input;
    reject_symlink_base(workdir)?;
    reject_overlapping_paths(resolved)?;

    // Validate and copy every new output before changing the live workspace.
    // A deep symlink or read error therefore leaves the previous good output
    // untouched.
    let staging = ScratchDir::create(workdir)?;
    for relative in resolved {
        let source = secure_source(exec_root, relative)?;
        let destination = safe_join(staging.path(), relative)?;
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                Error::io_with_path("create staged output directory", parent.to_path_buf(), e)
            })?;
        }
        project_entry(&source, &destination, relative)?;
    }

    commit_staged_outputs(
        staging.path(),
        workdir,
        OutputPaths {
            resolved,
            existing,
            cache_root,
        },
    )
}

/// Copy one output, recursing into directories.
///
/// Copying rather than linking: the workspace copy is the user's to edit, and
/// a hard link would write through to the exec root of any concurrent action
/// sharing the same blob.
///
/// A symbolic link inside a directory output is projected as a link, when its
/// text is one the output may hold: relative, and not climbing out of the
/// working directory. An output that is itself a link is refused.
fn project_entry(source: &Path, destination: &Path, output: &Path) -> Result<()> {
    let metadata = std::fs::symlink_metadata(source)
        .map_err(|e| Error::io_with_path("inspect projected output", source.to_path_buf(), e))?;
    if metadata.file_type().is_symlink() {
        return Err(Error::configuration(format!(
            "refusing to project symlink output '{}'",
            source.display()
        )));
    }
    let policy = LinkPolicy::within_ancestors(output.components().count());
    project_inside(source, destination, Projection { policy, depth: 0 })
}

/// How far down an output a projected entry sits, and the links it may hold.
#[derive(Clone, Copy)]
struct Projection {
    policy: LinkPolicy,
    depth: usize,
}

fn project_inside(source: &Path, destination: &Path, at: Projection) -> Result<()> {
    let metadata = std::fs::symlink_metadata(source)
        .map_err(|e| Error::io_with_path("inspect projected output", source.to_path_buf(), e))?;

    if metadata.file_type().is_symlink() {
        let target = std::fs::read_link(source)
            .map_err(|e| Error::io_with_path("read output link", source.to_path_buf(), e))?;
        let target = target.to_str().ok_or_else(|| {
            Error::configuration(format!(
                "output link '{}' has a target that is not UTF-8",
                source.display()
            ))
        })?;
        let name = source
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        // The link sits in the directory `depth` levels below the output.
        at.policy
            .check(LinkSite {
                depth: at.depth.saturating_sub(1),
                name,
                target,
            })
            .map_err(|e| Error::configuration(e.to_string()))?;
        remove_existing(destination)?;
        return create_projected_link(target, destination);
    }

    if metadata.is_dir() {
        remove_existing(destination)?;
        std::fs::create_dir_all(destination).map_err(|e| {
            Error::io_with_path("create projected directory", destination.to_path_buf(), e)
        })?;
        let entries = std::fs::read_dir(source)
            .map_err(|e| Error::io_with_path("read output directory", source.to_path_buf(), e))?;
        for entry in entries {
            let entry = entry.map_err(|e| {
                Error::io_with_path("read output directory entry", source.to_path_buf(), e)
            })?;
            project_inside(
                &entry.path(),
                &destination.join(entry.file_name()),
                Projection {
                    policy: at.policy,
                    depth: at.depth + 1,
                },
            )?;
        }
        return Ok(());
    }

    remove_existing(destination)?;
    std::fs::copy(source, destination)
        .map(|_| ())
        .map_err(|e| Error::io_with_path("project output", destination.to_path_buf(), e))
}

#[cfg(unix)]
fn create_projected_link(target: &str, destination: &Path) -> Result<()> {
    std::os::unix::fs::symlink(target, destination)
        .map_err(|e| Error::io_with_path("project output link", destination.to_path_buf(), e))
}

#[cfg(not(unix))]
fn create_projected_link(_target: &str, destination: &Path) -> Result<()> {
    Err(Error::configuration(format!(
        "cannot project a symbolic link on this platform: {}",
        destination.display()
    )))
}

#[derive(Clone, Copy)]
pub(crate) struct OutputPaths<'output> {
    pub(crate) resolved: &'output [PathBuf],
    pub(crate) existing: &'output [PathBuf],
    pub(crate) cache_root: &'output Path,
}

/// Install a complete staged output set and remove stale owned paths.
///
/// Existing outputs move to a same-filesystem backup before the new set is
/// installed. Any installation failure restores that backup, so a cache hit
/// or successful task cannot leave a half-updated workspace.
///
/// Writers of one workspace take turns: two cuenv processes, or two tasks of
/// one run, that declare overlapping outputs each replace the set whole, in
/// order, and the later one wins. A process that dies part-way leaves a
/// journal beside its backup; the next writer rolls that replacement back
/// before it starts (see [`super::output_transaction`]).
pub(crate) fn commit_staged_outputs(
    staging: &Path,
    workdir: &Path,
    paths: OutputPaths<'_>,
) -> Result<()> {
    let OutputPaths {
        resolved,
        existing,
        cache_root,
    } = paths;
    reject_symlink_base(workdir)?;
    reject_overlapping_paths(resolved)?;

    let _turn = super::output_transaction::OutputLock::acquire(cache_root, workdir)?;
    super::output_transaction::recover_interrupted(workdir);

    let mut transaction = super::output_transaction::Transaction::begin(workdir)?;
    for relative in &collapse_owned_roots(existing, resolved) {
        if let Err(error) = transaction.back_up(workdir, relative) {
            transaction.roll_back();
            return Err(error);
        }
    }
    for relative in resolved {
        if let Err(error) = transaction.install(staging, workdir, relative) {
            transaction.roll_back();
            return Err(error);
        }
    }
    transaction.complete()
}

pub(crate) fn backup_owned_output(
    backup: &Path,
    workdir: &Path,
    relative: &Path,
) -> Result<Option<(PathBuf, PathBuf)>> {
    let destination = secure_destination(workdir, relative)?;
    match std::fs::symlink_metadata(&destination) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(Error::io_with_path(
                "inspect existing output",
                destination,
                error,
            ));
        }
    }
    let saved = safe_join(backup, relative)?;
    if let Some(parent) = saved.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            Error::io_with_path("create output backup parent", parent.to_path_buf(), e)
        })?;
    }
    std::fs::rename(&destination, &saved)
        .map_err(|e| Error::io_with_path("backup existing output", destination.clone(), e))?;
    Ok(Some((saved, destination)))
}

pub(crate) fn install_staged_output(
    staging: &Path,
    workdir: &Path,
    relative: &Path,
) -> Result<PathBuf> {
    let source = safe_join(staging, relative)?;
    let destination = secure_destination(workdir, relative)?;
    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            Error::io_with_path("create output directory", parent.to_path_buf(), error)
        })?;
    }
    std::fs::rename(&source, &destination).map_err(|error| {
        Error::io_with_path("install projected output", destination.clone(), error)
    })?;
    Ok(destination)
}

fn collapse_owned_roots(existing: &[PathBuf], resolved: &[PathBuf]) -> Vec<PathBuf> {
    let mut candidates = existing
        .iter()
        .chain(resolved)
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    candidates.sort_by_key(|path| path.components().count());

    candidates.into_iter().fold(Vec::new(), |mut roots, path| {
        if !roots.iter().any(|root: &PathBuf| path.starts_with(root)) {
            roots.push(path);
        }
        roots
    })
}

pub(crate) fn rollback_outputs(installed: &[PathBuf], backed_up: &[(PathBuf, PathBuf)]) {
    for path in installed.iter().rev() {
        if let Err(error) = remove_existing(path) {
            tracing::error!(path = %path.display(), %error, "could not remove partially installed output");
        }
    }
    for (saved, destination) in backed_up.iter().rev() {
        if let Some(parent) = destination.parent()
            && let Err(error) = std::fs::create_dir_all(parent)
        {
            tracing::error!(path = %parent.display(), %error, "could not recreate output parent during rollback");
            continue;
        }
        if let Err(error) = std::fs::rename(saved, destination) {
            tracing::error!(
                from = %saved.display(),
                to = %destination.display(),
                %error,
                "could not restore output during rollback"
            );
        }
    }
}

fn reject_overlapping_paths(paths: &[PathBuf]) -> Result<()> {
    let mut sorted = paths.to_vec();
    sorted.sort();
    for (index, path) in sorted.iter().enumerate() {
        if sorted
            .iter()
            .skip(index + 1)
            .any(|candidate| candidate.starts_with(path))
        {
            return Err(Error::configuration(format!(
                "declared outputs overlap at '{}'",
                path.display()
            )));
        }
    }
    Ok(())
}

/// Join `relative` onto `base`, refusing anything that escapes it.
///
/// `..` in a declared input or output would write outside the sandbox, which
/// would defeat the entire point of having one.
pub(crate) fn safe_join(base: &Path, relative: &Path) -> Result<PathBuf> {
    let mut joined = base.to_path_buf();
    for component in relative.components() {
        match component {
            Component::Normal(name) => joined.push(name),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(Error::configuration(format!(
                    "path '{}' escapes its sandbox root",
                    relative.display()
                )));
            }
        }
    }
    Ok(joined)
}

pub(crate) fn secure_destination(base: &Path, relative: &Path) -> Result<PathBuf> {
    reject_symlink_base(base)?;
    let destination = safe_join(base, relative)?;
    reject_symlink_parents(base, relative, "project output")?;
    Ok(destination)
}

fn secure_source(base: &Path, relative: &Path) -> Result<PathBuf> {
    reject_symlink_base(base)?;
    let source = safe_join(base, relative)?;
    reject_symlink_parents(base, relative, "read output")?;
    Ok(source)
}

fn reject_symlink_base(base: &Path) -> Result<()> {
    let metadata = std::fs::symlink_metadata(base)
        .map_err(|error| Error::io_with_path("inspect output root", base, error))?;
    if metadata.file_type().is_symlink() {
        return Err(Error::configuration(format!(
            "refusing to use symlink output root '{}'",
            base.display()
        )));
    }
    Ok(())
}

fn reject_symlink_parents(base: &Path, relative: &Path, operation: &str) -> Result<()> {
    let mut current = base.to_path_buf();
    let mut components = relative.components().peekable();
    while let Some(component) = components.next() {
        let Component::Normal(name) = component else {
            continue;
        };
        current.push(name);
        if components.peek().is_none() {
            break;
        }
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(Error::configuration(format!(
                    "refusing to {operation} through symlink parent '{}'",
                    current.display()
                )));
            }
            Ok(metadata) if !metadata.is_dir() => break,
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => {
                return Err(Error::io_with_path("inspect output parent", current, error));
            }
        }
    }
    Ok(())
}

pub(crate) fn remove_existing(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
            std::fs::remove_dir_all(path)
                .map_err(|e| Error::io_with_path("replace projected output", path.to_path_buf(), e))
        }
        Ok(_) => std::fs::remove_file(path)
            .map_err(|e| Error::io_with_path("replace projected output", path.to_path_buf(), e)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(Error::io_with_path(
            "inspect projected output",
            path.to_path_buf(),
            error,
        )),
    }
}

/// Stage a link input as a link: the text it was resolved with, which names
/// where it points relative to its own directory. The task sees the same
/// layout the checkout has, so a package that finds its dependencies beside
/// its real location still does.
#[cfg(unix)]
fn place_link(input: &HashedInput, target: &str, destination: &Path) -> Result<()> {
    // A link may only point somewhere inside the root; `check_links_resolve`
    // proves it exists once everything is staged.
    if cuenv_vcs::link_destination(&input.relative_path, target).is_none() {
        return Err(Error::configuration(format!(
            "link input '{}' points outside the execution root ('{target}')",
            input.relative_path.display()
        )));
    }
    std::os::unix::fs::symlink(target, destination)
        .map_err(|e| Error::io_with_path("stage link into exec root", destination.to_path_buf(), e))
}

#[cfg(not(unix))]
fn place_link(input: &HashedInput, _target: &str, _destination: &Path) -> Result<()> {
    Err(Error::configuration(format!(
        "link input '{}' cannot be staged on this platform",
        input.relative_path.display()
    )))
}

/// Every staged link must lead to something staged: a link that does not is
/// an input set that disagrees with itself, and the task would fail later with
/// a message that names neither.
fn check_links_resolve(root: &Path, inputs: &[HashedInput]) -> Result<()> {
    for input in inputs.iter().filter(|input| input.is_link()) {
        let staged = root.join(&input.relative_path);
        if std::fs::metadata(&staged).is_err() {
            let target = input.link_target.as_deref().unwrap_or_default();
            return Err(Error::configuration(format!(
                "input link '{}' points at '{target}', which is not one of the task's inputs; \
                 declare what it points at, or the task's inputs may be incomplete",
                input.relative_path.display()
            )));
        }
    }
    Ok(())
}

/// Stage one input and verify the staged bytes match the resolved digest.
///
/// The file is cloned where the file system can share its blocks (a reflink,
/// on btrfs and xfs) and copied where it cannot. A hard link would let the
/// task write through to the workspace; a clone is a copy that happens to cost
/// no I/O. The staged bytes are read back and compared with the digest either
/// way, because the source may have changed since it was hashed.
fn place(input: &HashedInput, destination: &Path) -> Result<()> {
    clone_or_copy(input, destination)?;
    verify_staged(input, destination)?;
    normalize_executable(destination, input)?;
    Ok(())
}

/// Put the input at `destination`.
fn clone_or_copy(input: &HashedInput, destination: &Path) -> Result<()> {
    let stage = |e| Error::io_with_path("stage input into exec root", destination.to_path_buf(), e);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if try_reflink(input, destination).map_err(stage)? {
        return Ok(());
    }
    std::fs::copy(&input.absolute_path, destination).map_err(stage)?;
    Ok(())
}

/// The device pairs known not to clone, shared by every task of the process:
/// an exec root is on one file system for the whole run, and asking it again
/// for each input costs a create, an ioctl and an unlink.
#[cfg(any(target_os = "linux", target_os = "macos"))]
static CLONE_REFUSALS: std::sync::LazyLock<cuenv_cas::CloneRefusals> =
    std::sync::LazyLock::new(cuenv_cas::CloneRefusals::default);

/// Clone the input's blocks into `destination`. `false` when the file system
/// cannot, in which case nothing was left at `destination`.
#[cfg(target_os = "linux")]
fn try_reflink(input: &HashedInput, destination: &Path) -> std::io::Result<bool> {
    if CLONE_REFUSALS.refused(&input.absolute_path, destination) {
        return Ok(false);
    }
    let source = std::fs::File::open(&input.absolute_path)?;
    let source_metadata = source.metadata()?;
    let target = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)?;
    if let Err(errno) = rustix::fs::ioctl_ficlone(&target, &source) {
        // Not supported here (another file system, another device, or a
        // file the kernel will not share): remove the empty file so the
        // copy that follows starts from nothing.
        drop(target);
        std::fs::remove_file(destination)?;
        CLONE_REFUSALS.note(&input.absolute_path, destination, &errno.into());
        return Ok(false);
    }
    target.set_permissions(source_metadata.permissions())?;
    Ok(true)
}

/// Clone the input into `destination` with `clonefile` (APFS). `false` when
/// the volume cannot, in which case nothing was left at `destination`.
#[cfg(target_os = "macos")]
fn try_reflink(input: &HashedInput, destination: &Path) -> std::io::Result<bool> {
    if CLONE_REFUSALS.refused(&input.absolute_path, destination) {
        return Ok(false);
    }
    let source = std::fs::File::open(&input.absolute_path)?;
    let permissions = source.metadata()?.permissions();
    if let Err(errno) = rustix::fs::fclonefileat(
        &source,
        rustix::fs::CWD,
        destination,
        rustix::fs::CloneFlags::empty(),
    ) {
        CLONE_REFUSALS.note(&input.absolute_path, destination, &errno.into());
        return Ok(false);
    }
    std::fs::set_permissions(destination, permissions)?;
    Ok(true)
}

/// Read the staged file back and compare it with the resolved digest.
fn verify_staged(input: &HashedInput, destination: &Path) -> Result<()> {
    let mut file = std::fs::File::open(destination)
        .map_err(|e| Error::io_with_path("verify staged input", destination.to_path_buf(), e))?;
    let mut hasher = Sha256::new();
    let mut size = 0_u64;
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer).map_err(|e| {
            Error::io_with_path("verify staged input", destination.to_path_buf(), e)
        })?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
        size += count as u64;
    }
    let hash = hex::encode(hasher.finalize());
    if hash != input.sha256 || size != input.size {
        return Err(Error::configuration(format!(
            "input '{}' changed while preparing the execution root",
            input.relative_path.display()
        )));
    }
    Ok(())
}

#[cfg(unix)]
fn normalize_executable(path: &Path, input: &HashedInput) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let mut permissions = std::fs::metadata(path)
        .map_err(|e| Error::io_with_path("inspect staged input mode", path, e))?
        .permissions();
    let mode = if input.is_executable {
        permissions.mode() | 0o111
    } else {
        permissions.mode() & !0o111
    };
    permissions.set_mode(mode);
    std::fs::set_permissions(path, permissions)
        .map_err(|e| Error::io_with_path("normalize staged input mode", path, e))
}

#[cfg(not(unix))]
fn normalize_executable(_path: &Path, _input: &HashedInput) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn hashed(absolute: &Path, relative: &str) -> HashedInput {
        let bytes = fs::read(absolute).unwrap();
        let digest = cuenv_cas::Digest::of_bytes(&bytes);
        HashedInput {
            relative_path: PathBuf::from(relative),
            absolute_path: absolute.to_path_buf(),
            sha256: digest.hash,
            size: digest.size_bytes,
            is_executable: false,
            link_target: None,
            tree: None,
        }
    }

    fn link(relative: &str, text: &str) -> HashedInput {
        HashedInput {
            relative_path: PathBuf::from(relative),
            absolute_path: PathBuf::from("/does/not/matter"),
            sha256: String::new(),
            size: 0,
            is_executable: false,
            link_target: Some(text.to_string()),
            tree: None,
        }
    }

    #[test]
    fn an_exec_root_holds_exactly_the_declared_inputs() {
        let tmp = TempDir::new().unwrap();
        let workspace = tmp.path().join("workspace");
        fs::create_dir_all(workspace.join("src")).unwrap();
        fs::write(workspace.join("src/main.rs"), "declared").unwrap();
        fs::write(workspace.join("secret.txt"), "undeclared").unwrap();

        let inputs = vec![hashed(&workspace.join("src/main.rs"), "src/main.rs")];
        let root = prepare(tmp.path(), "abc123", &inputs).unwrap();

        assert_eq!(
            fs::read_to_string(root.path().join("src/main.rs")).unwrap(),
            "declared"
        );
        assert!(
            !root.path().join("secret.txt").exists(),
            "an undeclared file must not be reachable"
        );
    }

    #[test]
    fn concurrent_roots_for_one_action_are_unique() {
        let tmp = TempDir::new().unwrap();
        let first = prepare(tmp.path(), "abc123", &[]).unwrap();
        let second = prepare(tmp.path(), "abc123", &[]).unwrap();
        assert_ne!(first.path(), second.path());
        assert!(first.path().exists());
        assert!(second.path().exists());
    }

    #[test]
    fn dropping_the_root_removes_it() {
        let tmp = TempDir::new().unwrap();
        let path = {
            let root = prepare(tmp.path(), "abc123", &[]).unwrap();
            root.path().to_path_buf()
        };
        assert!(!path.exists(), "the exec root must not outlive its guard");
    }

    #[test]
    fn an_input_may_not_escape_the_root() {
        let tmp = TempDir::new().unwrap();
        let outside = tmp.path().join("outside.txt");
        fs::write(&outside, "elsewhere").unwrap();

        let inputs = vec![hashed(&outside, "../escaped.txt")];
        let error = prepare(tmp.path(), "abc123", &inputs).unwrap_err();
        assert!(
            error.to_string().contains("escapes its sandbox root"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn mutating_a_staged_input_does_not_mutate_the_workspace() {
        let tmp = TempDir::new().unwrap();
        let source = tmp.path().join("source.txt");
        fs::write(&source, "original").unwrap();
        let digest = cuenv_cas::Digest::of_bytes(b"original");
        let input = HashedInput {
            relative_path: PathBuf::from("source.txt"),
            absolute_path: source.clone(),
            sha256: digest.hash,
            size: digest.size_bytes,
            is_executable: false,
            link_target: None,
            tree: None,
        };

        let root = prepare(tmp.path(), "abc123", &[input]).unwrap();
        fs::write(root.path().join("source.txt"), "changed").unwrap();

        assert_eq!(fs::read_to_string(source).unwrap(), "original");
    }

    #[test]
    fn declared_outputs_come_back_and_undeclared_ones_do_not() {
        let tmp = TempDir::new().unwrap();
        let exec_root = tmp.path().join("exec");
        let workdir = tmp.path().join("workdir");
        fs::create_dir_all(exec_root.join("target")).unwrap();
        fs::create_dir_all(&workdir).unwrap();
        fs::write(exec_root.join("target/app"), "built").unwrap();
        fs::write(exec_root.join("scratch.tmp"), "noise").unwrap();

        project_outputs(ProjectOutputs {
            exec_root: &exec_root,
            workdir: &workdir,
            resolved: &[PathBuf::from("target/app")],
            existing: &[],
            cache_root: tmp.path(),
        })
        .unwrap();

        assert_eq!(
            fs::read_to_string(workdir.join("target/app")).unwrap(),
            "built"
        );
        assert!(
            !workdir.join("scratch.tmp").exists(),
            "an undeclared write is lost, visibly, on the first run"
        );
    }

    #[test]
    fn a_declared_output_the_task_never_produced_is_not_an_error() {
        let tmp = TempDir::new().unwrap();
        let exec_root = tmp.path().join("exec");
        let workdir = tmp.path().join("workdir");
        fs::create_dir_all(&exec_root).unwrap();
        fs::create_dir_all(&workdir).unwrap();

        project_outputs(ProjectOutputs {
            exec_root: &exec_root,
            workdir: &workdir,
            resolved: &[],
            existing: &[],
            cache_root: tmp.path(),
        })
        .unwrap();
        assert!(!workdir.join("target/app").exists());
    }

    #[test]
    fn a_declared_output_directory_comes_back_whole() {
        // `outputs: ["dist"]` is how most real tasks describe what they
        // produce. Isolation is the default, so refusing a directory here
        // would break builds that have always worked.
        let tmp = TempDir::new().unwrap();
        let exec_root = tmp.path().join("exec");
        let workdir = tmp.path().join("workdir");
        fs::create_dir_all(exec_root.join("dist/nested")).unwrap();
        fs::create_dir_all(workdir.join("dist")).unwrap();
        fs::write(exec_root.join("dist/app.js"), "built").unwrap();
        fs::write(exec_root.join("dist/nested/chunk.js"), "chunk").unwrap();
        fs::write(workdir.join("dist/stale.js"), "stale").unwrap();

        project_outputs(ProjectOutputs {
            exec_root: &exec_root,
            workdir: &workdir,
            resolved: &[PathBuf::from("dist")],
            existing: &[PathBuf::from("dist")],
            cache_root: tmp.path(),
        })
        .unwrap();

        assert_eq!(
            fs::read_to_string(workdir.join("dist/app.js")).unwrap(),
            "built"
        );
        assert_eq!(
            fs::read_to_string(workdir.join("dist/nested/chunk.js")).unwrap(),
            "chunk"
        );
        assert!(!workdir.join("dist/stale.js").exists());
    }

    #[test]
    fn a_projected_directory_replaces_a_stale_file_of_the_wrong_kind() {
        let tmp = TempDir::new().unwrap();
        let exec_root = tmp.path().join("exec");
        let workdir = tmp.path().join("workdir");
        fs::create_dir_all(exec_root.join("dist")).unwrap();
        fs::create_dir_all(&workdir).unwrap();
        fs::write(exec_root.join("dist/app.js"), "built").unwrap();
        // The workspace holds a *file* named `dist` from some earlier run.
        fs::write(workdir.join("dist"), "stale file").unwrap();

        project_outputs(ProjectOutputs {
            exec_root: &exec_root,
            workdir: &workdir,
            resolved: &[PathBuf::from("dist")],
            existing: &[PathBuf::from("dist")],
            cache_root: tmp.path(),
        })
        .unwrap();
        assert_eq!(
            fs::read_to_string(workdir.join("dist/app.js")).unwrap(),
            "built"
        );
    }

    #[test]
    fn projecting_replaces_an_existing_workspace_file() {
        let tmp = TempDir::new().unwrap();
        let exec_root = tmp.path().join("exec");
        let workdir = tmp.path().join("workdir");
        fs::create_dir_all(&exec_root).unwrap();
        fs::create_dir_all(&workdir).unwrap();
        fs::write(exec_root.join("out"), "fresh").unwrap();
        fs::write(workdir.join("out"), "stale").unwrap();

        project_outputs(ProjectOutputs {
            exec_root: &exec_root,
            workdir: &workdir,
            resolved: &[PathBuf::from("out")],
            existing: &[PathBuf::from("out")],
            cache_root: tmp.path(),
        })
        .unwrap();
        assert_eq!(fs::read_to_string(workdir.join("out")).unwrap(), "fresh");
    }

    #[test]
    fn an_absent_output_removes_the_previous_owned_path() {
        let tmp = TempDir::new().unwrap();
        let exec_root = tmp.path().join("exec");
        let workdir = tmp.path().join("workdir");
        fs::create_dir_all(&exec_root).unwrap();
        fs::create_dir_all(&workdir).unwrap();
        fs::write(workdir.join("stale.txt"), "old").unwrap();

        project_outputs(ProjectOutputs {
            exec_root: &exec_root,
            workdir: &workdir,
            resolved: &[],
            existing: &[PathBuf::from("stale.txt")],
            cache_root: tmp.path(),
        })
        .unwrap();

        assert!(!workdir.join("stale.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_input_is_staged_as_a_link_that_resolves_inside_the_root() {
        let tmp = TempDir::new().unwrap();
        let workspace = tmp.path().join("workspace");
        fs::create_dir_all(workspace.join("store/pkg")).unwrap();
        fs::write(workspace.join("store/pkg/index.js"), "module").unwrap();
        fs::write(workspace.join("store/sibling.js"), "sibling").unwrap();
        let inputs = vec![
            hashed(&workspace.join("store/pkg/index.js"), "store/pkg/index.js"),
            hashed(&workspace.join("store/sibling.js"), "store/sibling.js"),
            link("app/node_modules/pkg", "../../store/pkg"),
        ];

        let root = prepare(tmp.path(), "abc123", &inputs).unwrap();

        let staged = root.path().join("app/node_modules/pkg");
        assert!(
            fs::symlink_metadata(&staged)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            fs::read_link(&staged).unwrap(),
            PathBuf::from("../../store/pkg")
        );
        assert_eq!(
            fs::read_to_string(staged.join("index.js")).unwrap(),
            "module"
        );
        // The layout is the checkout's: a sibling of the real location is
        // still a sibling of it, which is what a flattened copy loses.
        assert_eq!(
            fs::read_to_string(staged.canonicalize().unwrap().join("../sibling.js")).unwrap(),
            "sibling"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_something_not_staged_is_an_error_naming_it() {
        let tmp = TempDir::new().unwrap();
        let error = prepare(tmp.path(), "abc123", &[link("app/pkg", "../store/pkg")]).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("app/pkg"), "{message}");
        assert!(message.contains("../store/pkg"), "{message}");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_that_leaves_the_root_is_refused() {
        let tmp = TempDir::new().unwrap();
        let error = prepare(tmp.path(), "abc123", &[link("app/pkg", "../../../etc")]).unwrap_err();
        assert!(error.to_string().contains("outside"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn dropping_a_root_never_deletes_what_its_links_point_at() {
        let tmp = TempDir::new().unwrap();
        let workspace = tmp.path().join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        fs::write(workspace.join("a.txt"), "kept").unwrap();
        let inputs = vec![
            hashed(&workspace.join("a.txt"), "a.txt"),
            link("b.txt", "a.txt"),
        ];
        let root = prepare(tmp.path(), "abc123", &inputs).unwrap();
        let path = root.path().to_path_buf();
        drop(root);
        assert!(!path.exists());
        assert_eq!(fs::read_to_string(workspace.join("a.txt")).unwrap(), "kept");
    }

    #[cfg(unix)]
    fn projected(exec_root: &Path, target: &str) -> Result<()> {
        let workdir = TempDir::new().unwrap();
        let cache = TempDir::new().unwrap();
        fs::create_dir_all(exec_root.join("out/inner")).unwrap();
        std::os::unix::fs::symlink(target, exec_root.join("out/inner/link")).unwrap();
        project_outputs(ProjectOutputs {
            exec_root,
            workdir: workdir.path(),
            resolved: &[PathBuf::from("out")],
            existing: &[],
            cache_root: cache.path(),
        })?;
        assert_eq!(
            fs::read_link(workdir.path().join("out/inner/link")).unwrap(),
            Path::new(target)
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_relative_link_inside_an_output_is_projected_as_a_link() {
        let exec_root = TempDir::new().unwrap();
        projected(exec_root.path(), "../sibling").unwrap();
        // Up to the working directory is allowed: `out/inner` is two deep.
        let exec_root = TempDir::new().unwrap();
        projected(exec_root.path(), "../../elsewhere").unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn an_output_link_that_is_absolute_or_climbs_out_of_the_workdir_is_refused() {
        for target in ["/etc/passwd", "../../../outside"] {
            let exec_root = TempDir::new().unwrap();
            assert!(
                projected(exec_root.path(), target).is_err(),
                "{target:?} must be refused"
            );
        }
    }
}
