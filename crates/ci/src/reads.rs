//! What a pipeline reads, as a manifest somebody else can compare changed
//! files with.
//!
//! `cuenv ci` selects the tasks a change affects once it runs. A launcher
//! that has the manifest of an earlier commit can tell beforehand, without a
//! checkout, that a change affects none: no changed file is under one of the
//! manifest's paths, and no `.cue` file changed in one of its directories.
//! The manifest covers at least what [`crate::affected`] looks at, so where
//! the two differ, it names more.

use crate::affected::{CheckoutAnchors, collect_dag_tasks, node_dependency_names};
use crate::compiler::input_filters;
use crate::configuration::{ConfigurationSources, ProjectInstance};
use crate::nix_reads::{self, NixReads, relative_inside};
use crate::provider::git::Checkout;
use cuenv_core::PlaceAnchor;
use cuenv_core::manifest::{Project, Runtime};
use cuenv_core::tasks::{InputPattern, Task, TaskNode};
use cuenv_events::PipelineManifest;
use cuenv_hooks::Hook;
use cuenv_task_exec::TaskIndex;
use cuenv_workspaces::PackageManager;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::BuildHasher;
use std::path::{Path, PathBuf};

/// The version of the manifest's meaning. A reader that does not know it must
/// not rely on the manifest.
pub const MANIFEST_FORMAT: u32 = 1;

/// The pipeline to describe, and where everything lies in the checkout.
pub struct PipelineReads<'reads, S> {
    /// The project whose pipeline it is.
    pub project: &'reads Project,
    /// The project's directory relative to the root of the checkout.
    pub project_root: &'reads Path,
    /// Every task the pipeline names.
    pub pipeline_tasks: &'reads [String],
    /// Where projects and the module lie in the checkout.
    pub anchors: &'reads CheckoutAnchors<'reads, S>,
    /// The root of the checkout.
    pub checkout_root: &'reads Path,
    /// The root of the CUE module.
    pub module_root: &'reads Path,
}

impl<S: BuildHasher> PipelineReads<'_, S> {
    /// Everything that can change what the pipeline runs or finds.
    #[must_use]
    pub fn manifest(&self) -> PipelineManifest {
        let mut walk = Walk {
            reads: self,
            paths: BTreeSet::new(),
            directories: BTreeSet::new(),
            always_runs: None,
            projects: HashSet::new(),
            external: HashSet::new(),
            shells: HashSet::new(),
            indexes: HashMap::new(),
        };
        walk.configuration(self.project, self.project_root);
        match TaskIndex::build(&self.project.tasks) {
            Ok(index) => {
                for name in collect_dag_tasks(self.pipeline_tasks, &index) {
                    match index.resolve(&name) {
                        Ok(entry) => walk.node(self.project_root, &name, &entry.node),
                        Err(_) => walk.always(format!("task '{name}' does not resolve")),
                    }
                }
            }
            Err(error) => walk.always(format!("the project's tasks cannot be indexed: {error}")),
        }
        walk.links();
        PipelineManifest {
            format: MANIFEST_FORMAT,
            cuenv_version: env!("CARGO_PKG_VERSION").to_string(),
            always_runs: walk.always_runs,
            paths: walk.paths.into_iter().collect(),
            cue_directories: walk.directories.into_iter().collect(),
        }
    }
}

struct Walk<'reads, S> {
    reads: &'reads PipelineReads<'reads, S>,
    paths: BTreeSet<String>,
    directories: BTreeSet<String>,
    /// The first reason why no comparison can show the pipeline unaffected.
    always_runs: Option<String>,
    /// Projects whose configuration is in the manifest.
    projects: HashSet<PathBuf>,
    /// Tasks of other projects already walked, as `#project:task`.
    external: HashSet<String>,
    /// Directories whose Nix shell is already read.
    shells: HashSet<PathBuf>,
    indexes: HashMap<String, Option<TaskIndex>>,
}

impl<S: BuildHasher> Walk<'_, S> {
    fn always(&mut self, reason: String) {
        self.always_runs.get_or_insert(reason);
    }

    /// Add what a project's configuration and its Nix runtime are read from.
    fn configuration(&mut self, project: &Project, project_root: &Path) {
        if !self.projects.insert(project_root.to_path_buf()) {
            return;
        }
        let Some(module_prefix) = self.reads.anchors.module_root else {
            self.always("the CUE module is not inside the checkout".to_string());
            return;
        };
        self.paths
            .insert(slashes(&module_prefix.join("cuenv.lock")));
        match ConfigurationSources::load(ProjectInstance {
            module_root: self.reads.module_root,
            directory: &self.reads.checkout_root.join(project_root),
            module_prefix,
        }) {
            Ok(sources) => {
                self.paths.extend(sources.filters());
                self.directories.extend(sources.directories().map(slashes));
            }
            Err(error) => self.always(error.to_string()),
        }
        self.nix_runtime(project, project_root);
        self.hooks(project, project_root);
    }

    /// Add what the `onEnter` hooks of a project read. `cuenv ci` runs the
    /// project's own hooks and the hooks of the projects above it that
    /// propagate, before the project's tasks, and the environment they
    /// produce is the tasks' environment.
    ///
    /// A hook is a command that can read anything, so, like a task, it is
    /// trusted to have declared the files it reads in its `inputs`; one that
    /// declares none cannot be shown unaffected.
    fn hooks(&mut self, project: &Project, project_root: &Path) {
        let mut hooks: Vec<(PathBuf, String, Hook)> = project
            .on_enter_hooks_map()
            .into_iter()
            .map(|(name, hook)| (project_root.to_path_buf(), name, hook))
            .collect();
        for (directory, ancestor) in self.reads.anchors.projects.values() {
            if directory != project_root && project_root.starts_with(directory) {
                hooks.extend(
                    ancestor
                        .on_enter_hooks_map()
                        .into_iter()
                        .filter(|(_, hook)| hook.propagate)
                        .map(|(name, hook)| (directory.clone(), name, hook)),
                );
            }
        }
        hooks.sort_by(|left, right| (&left.0, &left.1).cmp(&(&right.0, &right.1)));
        for (owner, name, hook) in hooks {
            self.hook(&owner, &name, &hook);
        }
    }

    fn hook(&mut self, owner: &Path, name: &str, hook: &Hook) {
        let Some(directory) = relative_inside(owner, Path::new(hook.dir.as_deref().unwrap_or(".")))
        else {
            self.always(format!("hook '{name}' runs outside the checkout"));
            return;
        };
        if runs_nix_dev_environment(hook) {
            self.flake_files(&directory);
        }
        if hook.inputs.is_empty() {
            if !runs_nix_dev_environment(hook) {
                self.always(format!("hook '{name}' declares no inputs"));
            }
            return;
        }
        for input in &hook.inputs {
            if cuenv_core::unmatchable_pattern(input).is_some() {
                self.always(format!(
                    "input '{input}' of hook '{name}' cannot be compared with changed files"
                ));
                continue;
            }
            self.paths
                .extend(input_filters(Some(&slashes(&directory)), input));
        }
    }

    /// Add the files a Nix or devenv runtime reads.
    fn nix_runtime(&mut self, project: &Project, project_root: &Path) {
        match &project.runtime {
            Some(Runtime::Nix(runtime)) => {
                if !(runtime.flake.is_empty() || runtime.flake == ".") {
                    self.always(format!(
                        "nothing says which files the flake '{}' is made of",
                        runtime.flake
                    ));
                    return;
                }
                self.flake_files(project_root);
            }
            Some(Runtime::Devenv(runtime)) => {
                match relative_inside(project_root, Path::new(&runtime.path)) {
                    Some(directory) => self.devenv_files(&directory),
                    None => self.always("the devenv shell is outside the checkout".to_string()),
                }
            }
            _ => {}
        }
    }

    /// Add the flake files of every directory from `directory` up to the root
    /// of the checkout, since a nearer flake would take over from the one in
    /// use, and what those flakes read.
    fn flake_files(&mut self, directory: &Path) {
        let directories: Vec<PathBuf> = directory.ancestors().map(Path::to_path_buf).collect();
        for ancestor in &directories {
            for file in ["flake.nix", "flake.lock"] {
                self.paths.insert(slashes(&ancestor.join(file)));
            }
        }
        if self.shells.insert(directory.to_path_buf()) {
            let reads = nix_reads::flakes(self.reads.checkout_root, &directories);
            self.shell_reads(reads);
        }
    }

    /// Add the files of a devenv shell: its configuration and what that
    /// reads.
    fn devenv_files(&mut self, directory: &Path) {
        for file in [
            "devenv.nix",
            "devenv.yaml",
            "devenv.lock",
            "devenv.local.nix",
            "devenv.local.yaml",
        ] {
            self.paths.insert(slashes(&directory.join(file)));
        }
        if self.shells.insert(directory.to_path_buf()) {
            let reads = nix_reads::devenv(self.reads.checkout_root, directory);
            self.shell_reads(reads);
        }
    }

    fn shell_reads(&mut self, reads: NixReads) {
        for path in &reads.paths {
            self.paths.extend(input_filters(None, &slashes(path)));
        }
        if let Some(reason) = reads.unknown {
            self.always(format!(
                "what the Nix shell reads cannot be listed: {reason}"
            ));
        }
    }

    /// Add what the symbolic links that the paths so far reach through point
    /// at. Git reports a change to a file where the file is, not under the
    /// links that lead to it, so a task that reads `docs/**` through a link
    /// `docs -> ../shared` reads `shared/**` too.
    ///
    /// Only links the repository tracks are followed: others are made by
    /// what runs, and only what is checked out can be read.
    fn links(&mut self) {
        if self.paths.contains("**") {
            return;
        }
        let Some(checkout) = Checkout::around(self.reads.checkout_root) else {
            return;
        };
        let links = checkout.tracked_links();
        let mut followed = BTreeSet::new();
        loop {
            let mut added = false;
            for link in &links {
                if followed.contains(link) || !self.reaches(link) {
                    continue;
                }
                followed.insert(link.clone());
                let Some(target) = self.link_target(link) else {
                    self.always(format!(
                        "the link '{}' points outside the checkout",
                        slashes(link)
                    ));
                    continue;
                };
                for filter in input_filters(None, &slashes(&target)) {
                    added |= self.paths.insert(filter);
                }
            }
            if !added {
                return;
            }
        }
    }

    /// Whether a path of the manifest is, is under, or leads through `link`.
    fn reaches(&self, link: &Path) -> bool {
        let link = slashes(link);
        self.paths.iter().any(|path| {
            let directory = path.strip_suffix("/**").unwrap_or(path);
            link == directory
                || link.starts_with(&format!("{directory}/"))
                || directory.starts_with(&format!("{link}/"))
        })
    }

    /// Where `link` points, relative to the root of the checkout; `None` when
    /// that is outside it or cannot be read.
    fn link_target(&self, link: &Path) -> Option<PathBuf> {
        let text = std::fs::read_link(self.reads.checkout_root.join(link)).ok()?;
        if text.is_absolute() {
            let root = std::fs::canonicalize(self.reads.checkout_root).ok()?;
            return text.strip_prefix(root).ok().map(Path::to_path_buf);
        }
        relative_inside(link.parent()?, &text)
    }

    /// Add what the node `name` of the project in `project_root` reads, and
    /// what the tasks of other projects it depends on read. Dependencies
    /// within the project are the caller's.
    fn node(&mut self, project_root: &Path, name: &str, node: &TaskNode) {
        self.inputs(project_root, name, node);
        for dependency in node_dependency_names(node) {
            if dependency.starts_with('#') {
                self.external(&dependency);
            }
        }
    }

    fn inputs(&mut self, project_root: &Path, name: &str, node: &TaskNode) {
        match node {
            TaskNode::Task(task) => self.task(project_root, name, task),
            TaskNode::Group(group) => {
                for (child, node) in &group.children {
                    self.inputs(project_root, &format!("{name}.{child}"), node);
                }
            }
            TaskNode::Sequence(steps) => {
                for (index, node) in steps.iter().enumerate() {
                    self.inputs(project_root, &format!("{name}[{index}]"), node);
                }
            }
        }
    }

    fn task(&mut self, project_root: &Path, name: &str, task: &Task) {
        let mut declared = false;
        for pattern in task.input_patterns() {
            declared = true;
            if cuenv_core::unmatchable_pattern(pattern.path()).is_some() {
                self.always(format!(
                    "input '{pattern}' of task '{name}' cannot be compared with changed files"
                ));
                continue;
            }
            let directory = match pattern {
                InputPattern::Project(_) => Some(project_root.to_path_buf()),
                InputPattern::Anchored { anchor, .. } => self.reads.anchors.place(anchor),
            };
            match directory {
                Some(directory) => self
                    .paths
                    .extend(input_filters(Some(&slashes(&directory)), pattern.path())),
                None => self.always(format!(
                    "input '{pattern}' of task '{name}' is not inside the checkout"
                )),
            }
        }
        self.workspace_markers(project_root, task);
        // What a task reads from another task changes with that task, which
        // it depends on.
        if !declared && task.iter_task_output_names().next().is_none() {
            self.always(format!("task '{name}' declares no inputs"));
        }
    }

    /// Add the files a task looks at to find its workspace root.
    ///
    /// A task that is not hermetic and runs a package manager, in a project of
    /// its own rather than a directory it was given, runs in the nearest
    /// directory above the project that the package manager calls a workspace
    /// root: one with a `package.json` that lists `workspaces`, a
    /// `pnpm-workspace.yaml`, a `Cargo.toml` with a `[workspace]` table, or a
    /// `deno.json` with a `workspace`. Adding such a file to a directory above
    /// the project moves where the task runs, so every directory from the
    /// project up to the root of the checkout contributes its marker file.
    fn workspace_markers(&mut self, project_root: &Path, task: &Task) {
        if task.directory.is_some()
            || task.source.is_some()
            || task.project_root.is_some()
            || task.is_hermetic()
        {
            return;
        }
        let Some(manager) = cuenv_workspaces::detect_from_command(&task.command) else {
            return;
        };
        let marker = match manager {
            PackageManager::Npm
            | PackageManager::Bun
            | PackageManager::YarnClassic
            | PackageManager::YarnModern => "package.json",
            PackageManager::Pnpm => "pnpm-workspace.yaml",
            PackageManager::Cargo => "Cargo.toml",
            PackageManager::Deno => "deno.json",
        };
        for directory in project_root.ancestors() {
            self.paths.insert(slashes(&directory.join(marker)));
        }
    }

    /// Add what a task of another project reads, and what it depends on.
    fn external(&mut self, reference: &str) {
        if !self.external.insert(reference.to_string()) {
            return;
        }
        let projects = self.reads.anchors.projects;
        let found = reference
            .strip_prefix('#')
            .and_then(|rest| rest.split_once(':'))
            .and_then(|(name, task)| {
                let (root, project) = projects.get(name)?;
                let index = self
                    .indexes
                    .entry(name.to_string())
                    .or_insert_with(|| TaskIndex::build(&project.tasks).ok())
                    .as_ref()?;
                let node = index.resolve(task).ok()?.node.clone();
                Some((name, root, project, node))
            });
        let Some((name, root, project, node)) = found else {
            self.always(format!("dependency '{reference}' does not resolve"));
            return;
        };
        self.configuration(project, root);
        self.node(root, reference, &node);
        for dependency in node_dependency_names(&node) {
            if !dependency.starts_with('#') {
                self.external(&format!("#{name}:{dependency}"));
            }
        }
    }
}

/// Whether a hook activates a Nix flake's development shell, which reads the
/// flake in its directory.
fn runs_nix_dev_environment(hook: &Hook) -> bool {
    hook.command == "nix" && hook.args.first().is_some_and(|arg| arg == "print-dev-env")
}

fn slashes(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

#[cfg(test)]
#[path = "reads_tests.rs"]
mod tests;
