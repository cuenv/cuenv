use super::{CheckoutAnchors, PipelineReads};
use crate::affected::{AffectedProjects, ChangedInputs, compute_affected_tasks};
use crate::configuration::{ConfigurationSources, ProjectInstance};
use cuenv_core::manifest::{DevenvRuntime, NixRuntime, Project, Runtime};
use cuenv_core::tasks::{Hermetic, Input, Task, TaskDependency, TaskNode};
use cuenv_events::PipelineManifest;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

fn task(inputs: &[&str], depends_on: &[&str]) -> TaskNode {
    TaskNode::Task(Box::new(Task {
        command: "true".to_string(),
        inputs: inputs
            .iter()
            .map(|path| Input::Path((*path).to_string()))
            .collect(),
        depends_on: depends_on
            .iter()
            .map(|name| TaskDependency::from_name(*name))
            .collect(),
        ..Default::default()
    }))
}

fn project(name: &str, tasks: Vec<(&str, TaskNode)>) -> Project {
    let mut project = Project {
        name: name.to_string(),
        ..Default::default()
    };
    for (name, node) in tasks {
        project.tasks.insert(name.to_string(), node);
    }
    project
}

/// A module with `apps/web`, whose tasks are given, and `libs/ui`.
struct Checkout {
    root: tempfile::TempDir,
    projects: HashMap<String, (PathBuf, Project)>,
}

impl Checkout {
    fn new(web: Project) -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        for (path, text) in [
            (
                "cue.mod/module.cue",
                "module: \"example.com/mono\"\nlanguage: version: \"v0.18.0\"\n",
            ),
            ("env.cue", "package cuenv\n"),
            ("tartan.cue", "package tartan\n"),
            (
                "apps/web/env.cue",
                "package cuenv\n\nimport \"example.com/mono/shared\"\n\nx: shared.x\n",
            ),
            ("shared/shared.cue", "package shared\n\nx: 1\n"),
            ("libs/ui/env.cue", "package cuenv\n"),
        ] {
            let path = root.path().join(path);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, text).expect("write");
        }
        let ui = project(
            "ui",
            vec![
                ("build", task(&["src/**"], &["gen"])),
                ("gen", task(&["icons"], &[])),
            ],
        );
        Self {
            root,
            projects: HashMap::from([
                ("web".to_string(), (PathBuf::from("apps/web"), web)),
                ("ui".to_string(), (PathBuf::from("libs/ui"), ui)),
            ]),
        }
    }

    fn anchors(&self) -> CheckoutAnchors<'_, std::hash::RandomState> {
        CheckoutAnchors {
            projects: &self.projects,
            module_root: Some(Path::new("")),
        }
    }

    fn manifest(&self, tasks: &[&str]) -> PipelineManifest {
        PipelineReads {
            project: &self.projects["web"].1,
            project_root: Path::new("apps/web"),
            pipeline_tasks: &names(tasks),
            anchors: &self.anchors(),
            checkout_root: self.root.path(),
            module_root: self.root.path(),
        }
        .manifest()
    }

    /// Whether `cuenv ci` selects a task of the pipeline when `file` changes.
    fn selects(&self, tasks: &[&str], file: &str) -> bool {
        let files = [PathBuf::from(file)];
        let changed_configuration: HashSet<PathBuf> = self
            .projects
            .values()
            .map(|(directory, _)| directory)
            .filter(|directory| {
                ConfigurationSources::load(ProjectInstance {
                    module_root: self.root.path(),
                    directory: &self.root.path().join(directory),
                    module_prefix: Path::new(""),
                })
                .expect("sources")
                .changed_by(&files)
            })
            .cloned()
            .collect();
        !compute_affected_tasks(
            ChangedInputs {
                files: &files,
                project_root: Path::new("apps/web"),
                anchors: &self.anchors(),
            },
            &names(tasks),
            &AffectedProjects {
                project: &self.projects["web"].1,
                all_projects: &self.projects,
                checkout_root: Some(self.root.path()),
                changed_configuration: Some(&changed_configuration),
            },
        )
        .is_empty()
    }
}

fn names(tasks: &[&str]) -> Vec<String> {
    tasks.iter().map(ToString::to_string).collect()
}

/// How a reader compares a changed file with a manifest.
fn names_file(manifest: &PipelineManifest, file: &str) -> bool {
    let under = |path: &String| match path.strip_suffix("**") {
        Some(directory) => file.starts_with(directory),
        None => path == file,
    };
    let directory = file.rsplit_once('/').map_or("", |(directory, _)| directory);
    manifest.always_runs.is_some()
        || manifest.paths.iter().any(under)
        || (Path::new(file).extension().is_some_and(|e| e == "cue")
            && manifest.cue_directories.iter().any(|d| d == directory))
}

#[test]
fn names_every_file_that_makes_the_pipeline_run_a_task() {
    let mut web = project(
        "web",
        vec![
            ("test", task(&["src/**/*.ts", "package.json"], &["lint"])),
            ("lint", task(&["biome.json"], &["#ui:build"])),
            ("other", task(&["other/**"], &[])),
        ],
    );
    web.runtime = Some(Runtime::Nix(NixRuntime::default()));
    let checkout = Checkout::new(web);
    std::fs::write(checkout.root.path().join("flake.nix"), "{}").expect("flake");
    let manifest = checkout.manifest(&["test"]);
    assert_eq!(manifest.always_runs, None);
    assert_eq!(manifest.format, 1);

    for file in [
        "apps/web/src/a/b.ts",
        "apps/web/package.json",
        "apps/web/biome.json",
        "apps/web/env.cue",
        "apps/web/new.cue",
        "apps/new.cue",
        "new.cue",
        "shared/shared.cue",
        "cue.mod/module.cue",
        "cue.mod/gen/provider/types.cue",
        "libs/ui/src/button.ts",
        "libs/ui/icons/x.svg",
        "libs/ui/env.cue",
        "flake.nix",
        "flake.lock",
    ] {
        assert!(checkout.selects(&["test"], file), "cuenv ignores {file}");
        assert!(names_file(&manifest, file), "{file}: {manifest:?}");
    }
    for file in ["cuenv.lock", "apps/web/flake.nix", "apps/web/src/readme.md"] {
        assert!(names_file(&manifest, file), "{file}: {manifest:?}");
    }
    for file in [
        "apps/web/other/x.ts",
        "apps/web/README.md",
        "apps/web/src.ts",
        "apps/api/env.cue",
        "libs/ui/README.md",
        "docs/index.md",
    ] {
        assert!(!checkout.selects(&["test"], file), "cuenv selects {file}");
        assert!(!names_file(&manifest, file), "{file}: {manifest:?}");
    }
}

#[test]
fn says_when_nothing_can_show_the_pipeline_unaffected() {
    for (node, reason) in [
        (task(&[], &[]), "declares no inputs"),
        (task(&["../x"], &[]), "cannot be compared"),
        (task(&["src"], &["missing"]), "does not resolve"),
        (task(&["src"], &["#missing:build"]), "does not resolve"),
    ] {
        let manifest = Checkout::new(project("web", vec![("test", node)])).manifest(&["test"]);
        let said = manifest.always_runs.unwrap_or_default();
        assert!(said.contains(reason), "{said}");
    }

    let mut web = project("web", vec![("test", task(&["src"], &[]))]);
    web.runtime = Some(Runtime::Nix(NixRuntime {
        flake: "./nix".to_string(),
        ..Default::default()
    }));
    let manifest = Checkout::new(web).manifest(&["test"]);
    assert!(
        manifest
            .always_runs
            .is_some_and(|said| said.contains("./nix"))
    );
}

/// `test` with `cleanup` tasks, which run after it whether it passed or not.
fn with_cleanup(inputs: &[&str], cleanup: &[&str]) -> TaskNode {
    let TaskNode::Task(mut task) = task(inputs, &[]) else {
        unreachable!("task() builds a task");
    };
    task.cleanup = cleanup
        .iter()
        .map(|name| TaskDependency::from_name(*name))
        .collect();
    TaskNode::Task(task)
}

#[test]
fn names_what_a_cleanup_task_reads() {
    let web = project(
        "web",
        vec![
            ("test", with_cleanup(&["src/**"], &["down", "#ui:build"])),
            ("down", task(&["down.cfg"], &[])),
            ("other", task(&["other/**"], &[])),
        ],
    );
    let checkout = Checkout::new(web);
    let manifest = checkout.manifest(&["test"]);
    assert_eq!(manifest.always_runs, None);
    for file in ["apps/web/down.cfg", "libs/ui/src/button.ts"] {
        assert!(checkout.selects(&["test"], file), "cuenv ignores {file}");
        assert!(names_file(&manifest, file), "{file}: {manifest:?}");
    }
    assert!(!names_file(&manifest, "apps/web/other/x"), "{manifest:?}");
}

#[test]
fn a_cleanup_that_does_not_resolve_cannot_be_shown_unaffected() {
    let web = project(
        "web",
        vec![("test", with_cleanup(&["src/**"], &["missing"]))],
    );
    let manifest = Checkout::new(web).manifest(&["test"]);
    let said = manifest.always_runs.clone().unwrap_or_default();
    assert!(said.contains("does not resolve"), "{manifest:?}");
}

fn hook(command: &str, inputs: &[&str]) -> cuenv_hooks::Hook {
    cuenv_hooks::Hook {
        order: 100,
        propagate: false,
        command: command.to_string(),
        args: Vec::new(),
        dir: None,
        inputs: inputs.iter().map(ToString::to_string).collect(),
        source: None,
    }
}

fn with_hooks(mut project: Project, hooks: Vec<(&str, cuenv_hooks::Hook)>) -> Project {
    let on_enter = hooks
        .into_iter()
        .map(|(name, hook)| (name.to_string(), hook))
        .collect();
    project.hooks = Some(cuenv_hooks::Hooks {
        on_enter: Some(on_enter),
        ..Default::default()
    });
    project
}

#[test]
fn names_what_an_on_enter_hook_reads() {
    let mut script = hook("sh", &["hook.sh", "hook.cfg"]);
    script.dir = Some("tools".to_string());
    let web = with_hooks(
        project("web", vec![("test", task(&["src/**"], &[]))]),
        vec![("script", script)],
    );
    let manifest = Checkout::new(web).manifest(&["test"]);
    assert_eq!(manifest.always_runs, None);
    for file in ["apps/web/tools/hook.sh", "apps/web/tools/hook.cfg"] {
        assert!(names_file(&manifest, file), "{file}: {manifest:?}");
    }
    assert!(!names_file(&manifest, "apps/web/hook.sh"), "{manifest:?}");
}

#[test]
fn a_hook_with_no_inputs_cannot_be_shown_unaffected() {
    let web = with_hooks(
        project("web", vec![("test", task(&["src/**"], &[]))]),
        vec![("script", hook("sh", &[]))],
    );
    let said = Checkout::new(web).manifest(&["test"]).always_runs;
    assert!(said.is_some_and(|said| said.contains("hook 'script' declares no inputs")),);
}

#[test]
fn a_hook_that_leaves_the_checkout_cannot_be_shown_unaffected() {
    let mut outside = hook("sh", &["x"]);
    outside.dir = Some("../../../..".to_string());
    let web = with_hooks(
        project("web", vec![("test", task(&["src/**"], &[]))]),
        vec![("outside", outside)],
    );
    let said = Checkout::new(web).manifest(&["test"]).always_runs;
    assert!(said.is_some_and(|said| said.contains("outside the checkout")));
}

#[test]
fn a_hook_that_activates_a_flake_reads_the_flakes_above() {
    let mut flake = hook("nix", &[]);
    flake.args = vec!["print-dev-env".to_string()];
    let web = with_hooks(
        project("web", vec![("test", task(&["src/**"], &[]))]),
        vec![("nix", flake)],
    );
    let manifest = Checkout::new(web).manifest(&["test"]);
    assert_eq!(manifest.always_runs, None);
    for file in ["apps/web/flake.nix", "apps/flake.lock", "flake.nix"] {
        assert!(names_file(&manifest, file), "{file}: {manifest:?}");
    }
}

#[test]
fn only_the_hooks_that_propagate_reach_the_projects_below() {
    let web = project("web", vec![("test", task(&["src/**"], &[]))]);
    let mut checkout = Checkout::new(web);
    let mut propagating = hook("sh", &["propagated.cfg"]);
    propagating.propagate = true;
    let root = with_hooks(
        project("root", Vec::new()),
        vec![
            ("propagating", propagating),
            ("local", hook("sh", &["local.cfg"])),
        ],
    );
    checkout
        .projects
        .insert("root".to_string(), (PathBuf::new(), root));
    let manifest = checkout.manifest(&["test"]);
    assert!(names_file(&manifest, "propagated.cfg"), "{manifest:?}");
    assert!(!names_file(&manifest, "local.cfg"), "{manifest:?}");
}

/// Track a symbolic link in the repository at the root of `checkout`, as a
/// commit would, with the link on disk too.
#[cfg(unix)]
fn track_links(checkout: &Checkout, links: &[(&str, &str)]) {
    let root = checkout.root.path();
    let repository = gix::init(root).expect("repository");
    let mut editor = repository
        .edit_tree(repository.empty_tree().id)
        .expect("editor");
    for (link, target) in links {
        let path = root.join(link);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::os::unix::fs::symlink(target, &path).expect("symlink");
        let blob = repository.write_blob(target.as_bytes()).expect("blob");
        editor
            .upsert(*link, gix::object::tree::EntryKind::Link, blob)
            .expect("upsert");
    }
    let tree = editor.write().expect("tree");
    repository
        .index_from_tree(&tree)
        .expect("index")
        .write(
            gix::index::write::Options::default(),
            gix_fs::SharedPermissions::default(),
        )
        .expect("write index");
}

#[cfg(unix)]
#[test]
fn names_what_a_link_it_reads_through_points_at() {
    let web = project(
        "web",
        vec![
            ("test", task(&["docs/**"], &[])),
            ("deep", task(&["guide/page.md"], &[])),
            ("other", task(&["src/**"], &[])),
        ],
    );
    let checkout = Checkout::new(web);
    track_links(
        &checkout,
        &[
            ("apps/web/docs", "../../manuals"),
            ("manuals/guide", "../handbook/chapters"),
            ("apps/web/guide", "../../manuals/guide"),
            ("apps/web/unread", "../../unrelated"),
        ],
    );
    let manifest = checkout.manifest(&["test"]);
    assert_eq!(manifest.always_runs, None, "{manifest:?}");
    // The link, and what it points at, and what a link there points at.
    for file in [
        "apps/web/docs/a.md",
        "manuals/a.md",
        "manuals/guide/a.md",
        "handbook/chapters/a.md",
    ] {
        assert!(names_file(&manifest, file), "{file}: {manifest:?}");
    }
    // Links nothing reads through stay out.
    assert!(!names_file(&manifest, "unrelated/a.md"), "{manifest:?}");

    let manifest = checkout.manifest(&["deep"]);
    for file in ["manuals/guide/page.md", "handbook/chapters/page.md"] {
        assert!(names_file(&manifest, file), "{file}: {manifest:?}");
    }
    assert!(!names_file(&manifest, "manuals/other.md"), "{manifest:?}");

    let manifest = checkout.manifest(&["other"]);
    assert!(!names_file(&manifest, "manuals/a.md"), "{manifest:?}");
}

#[cfg(unix)]
#[test]
fn a_link_that_leaves_the_checkout_cannot_be_shown_unaffected() {
    let web = project("web", vec![("test", task(&["docs/**"], &[]))]);
    let checkout = Checkout::new(web);
    track_links(&checkout, &[("apps/web/docs", "../../../../elsewhere")]);
    let said = checkout.manifest(&["test"]).always_runs.unwrap_or_default();
    assert!(said.contains("points outside the checkout"), "{said}");
}

fn nix_project(runtime: Runtime) -> Project {
    let mut web = project("web", vec![("test", task(&["src/**"], &[]))]);
    web.runtime = Some(runtime);
    web
}

fn write(checkout: &Checkout, files: &[(&str, &str)]) {
    for (path, text) in files {
        let path = checkout.root.path().join(path);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, text).expect("write");
    }
}

#[test]
fn names_the_files_a_flake_imports() {
    let checkout = Checkout::new(nix_project(Runtime::Nix(NixRuntime::default())));
    write(
        &checkout,
        &[
            (
                "flake.nix",
                "{ outputs = _: { shell = import ./nix/shell.nix; }; }",
            ),
            ("nix/shell.nix", "{ rust = ./toolchain.toml; }"),
            ("nix/unrelated.nix", "{ }"),
        ],
    );
    let manifest = checkout.manifest(&["test"]);
    assert_eq!(manifest.always_runs, None, "{manifest:?}");
    for file in [
        "flake.nix",
        "flake.lock",
        "nix/shell.nix",
        "nix/toolchain.toml",
    ] {
        assert!(names_file(&manifest, file), "{file}: {manifest:?}");
    }
    assert!(!names_file(&manifest, "nix/unrelated.nix"), "{manifest:?}");
    assert!(!names_file(&manifest, "docs/index.md"), "{manifest:?}");
}

#[test]
fn a_flake_that_reads_its_own_directory_reads_everything() {
    let checkout = Checkout::new(nix_project(Runtime::Nix(NixRuntime::default())));
    write(&checkout, &[("flake.nix", "{ src = ./.; }")]);
    let manifest = checkout.manifest(&["test"]);
    assert!(names_file(&manifest, "docs/index.md"), "{manifest:?}");
}

#[test]
fn a_flake_that_cannot_be_listed_cannot_be_shown_unaffected() {
    let checkout = Checkout::new(nix_project(Runtime::Nix(NixRuntime::default())));
    write(
        &checkout,
        &[("flake.nix", r#"{ inputs.local.url = "path:../sibling"; }"#)],
    );
    let said = checkout.manifest(&["test"]).always_runs.unwrap_or_default();
    assert!(said.contains("cannot be listed"), "{said}");
}

#[test]
fn names_the_files_of_a_devenv_shell() {
    let checkout = Checkout::new(nix_project(Runtime::Devenv(DevenvRuntime {
        path: "shell".to_string(),
    })));
    write(
        &checkout,
        &[
            (
                "apps/web/shell/devenv.nix",
                "{ imports = [ ../tools/extra.nix ]; }",
            ),
            ("apps/web/tools/extra.nix", "{ }"),
        ],
    );
    let manifest = checkout.manifest(&["test"]);
    assert_eq!(manifest.always_runs, None, "{manifest:?}");
    for file in [
        "apps/web/shell/devenv.nix",
        "apps/web/shell/devenv.yaml",
        "apps/web/shell/devenv.lock",
        "apps/web/shell/devenv.local.nix",
        "apps/web/tools/extra.nix",
    ] {
        assert!(names_file(&manifest, file), "{file}: {manifest:?}");
    }
    assert!(!names_file(&manifest, "apps/web/README.md"), "{manifest:?}");
}

/// A task that runs `command`, in the real project directory unless it is
/// hermetic.
fn running(command: &str, hermetic: Hermetic) -> TaskNode {
    let TaskNode::Task(mut task) = task(&["src/**"], &[]) else {
        unreachable!("task() builds a task");
    };
    task.command = command.to_string();
    task.hermetic = hermetic;
    TaskNode::Task(task)
}

#[test]
fn names_the_workspace_files_a_package_manager_task_looks_for() {
    for (command, markers) in [
        (
            "npm",
            vec!["apps/web/package.json", "apps/package.json", "package.json"],
        ),
        (
            "bun",
            vec!["apps/web/package.json", "apps/package.json", "package.json"],
        ),
        (
            "pnpm",
            vec![
                "apps/web/pnpm-workspace.yaml",
                "apps/pnpm-workspace.yaml",
                "pnpm-workspace.yaml",
            ],
        ),
        (
            "cargo",
            vec!["apps/web/Cargo.toml", "apps/Cargo.toml", "Cargo.toml"],
        ),
        (
            "deno",
            vec!["apps/web/deno.json", "apps/deno.json", "deno.json"],
        ),
    ] {
        let checkout = Checkout::new(project(
            "web",
            vec![("install", running(command, Hermetic::Enabled(false)))],
        ));
        let manifest = checkout.manifest(&["install"]);
        for marker in markers {
            assert!(
                names_file(&manifest, marker),
                "{command}: {marker}: {manifest:?}"
            );
        }
    }
}

#[test]
fn a_task_that_does_not_look_for_a_workspace_reads_no_workspace_files() {
    for node in [
        running("npm", Hermetic::Enabled(true)),
        running("echo", Hermetic::Enabled(false)),
    ] {
        let checkout = Checkout::new(project("web", vec![("install", node)]));
        let manifest = checkout.manifest(&["install"]);
        assert!(!names_file(&manifest, "package.json"), "{manifest:?}");
    }
}
