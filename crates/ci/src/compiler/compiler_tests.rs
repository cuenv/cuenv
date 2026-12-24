use super::{Compiler, CompilerOptions};
use crate::ir::{BuildStage, CachePolicy, IntermediateRepresentation, PurityMode, TaskCondition};
use cuenv_core::ci::{
    ActivationCondition, CI, Contributor, ContributorTask, Pipeline, PipelineCondition,
    PipelineMode, PipelineTask, SecretRef, StringOrVec, TaskCondition as CueTaskCondition, TaskRef,
};
use cuenv_core::manifest::Project;
use cuenv_core::tasks::{Input, Task, TaskDependency, TaskGroup, TaskNode};
use std::collections::{BTreeMap, HashMap};

fn test_compiler() -> Compiler {
    Compiler::new(Project::new("test-project"))
}

fn trigger_paths_for_project(project_path: &str, inputs: &[&str]) -> Vec<String> {
    trigger_paths_in_module(None, project_path, inputs)
}

fn trigger_paths_in_module(
    module_root: Option<&std::path::Path>,
    project_path: &str,
    inputs: &[&str],
) -> Vec<String> {
    trigger_paths_of(
        Project::new("test-project"),
        TriggerCase {
            module_root,
            project_path,
            inputs,
        },
    )
}

/// Where a project sits and what its `build` task reads.
#[derive(Clone, Copy)]
struct TriggerCase<'case> {
    module_root: Option<&'case std::path::Path>,
    project_path: &'case str,
    inputs: &'case [&'case str],
}

fn trigger_paths_of(mut project: Project, case: TriggerCase<'_>) -> Vec<String> {
    let TriggerCase {
        module_root,
        project_path,
        inputs,
    } = case;
    project.tasks.insert(
        "build".to_string(),
        TaskNode::Task(Box::new(Task {
            command: "cargo".to_string(),
            args: vec!["build".to_string()],
            inputs: inputs
                .iter()
                .map(|input| Input::Path((*input).to_string()))
                .collect(),
            ..Default::default()
        })),
    );

    let pipeline = Pipeline {
        tasks: vec![PipelineTask::Simple(TaskRef::from_name("build"))],
        when: Some(PipelineCondition {
            branch: Some(StringOrVec::String("main".to_string())),
            pull_request: None,
            merge_group: None,
            workflow_run: None,
            tag: None,
            default_branch: None,
            scheduled: None,
            manual: None,
            release: None,
        }),
        ..Default::default()
    };

    project.ci = Some(CI {
        pipelines: BTreeMap::from([("default".to_string(), pipeline.clone())]),
        ..Default::default()
    });

    let options = CompilerOptions {
        pipeline_name: Some("default".to_string()),
        pipeline: Some(pipeline),
        project_path: Some(project_path.to_string()),
        module_root: module_root.map(std::path::Path::to_path_buf),
        ..Default::default()
    };

    let compiler = Compiler::with_options(project, options);
    let ir = compiler.compile().unwrap();

    ir.pipeline.trigger.expect("should have trigger").paths
}

#[test]
fn a_package_json_without_workspaces_does_not_hide_the_pnpm_workspace() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let write = |path: &str, text: &str| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write("package.json", r#"{"name": "root", "private": true}"#);
    write("pnpm-workspace.yaml", "packages:\n  - \"packages/*\"\n");
    write(
        "packages/app/package.json",
        r#"{"name": "app", "dependencies": {"lib": "workspace:*"}}"#,
    );
    write("packages/lib/package.json", r#"{"name": "lib"}"#);
    write(
        "packages/unrelated/package.json",
        r#"{"name": "unrelated"}"#,
    );

    let paths = trigger_paths_in_module(Some(root), "packages/app", &["src/**"]);
    assert!(
        paths.iter().any(|path| path.starts_with("packages/lib/")),
        "a change to a workspace dependency must start the workflow: {paths:?}"
    );
    assert!(
        !paths
            .iter()
            .any(|path| path.starts_with("packages/unrelated/")),
        "{paths:?}"
    );
}

/// Helper to create a minimal Contributor for testing
fn test_contributor(id: &str, when: Option<ActivationCondition>) -> Contributor {
    Contributor {
        id: id.to_string(),
        when,
        tasks: vec![],
        auto_associate: None,
    }
}

/// Helper to create a minimal IR for testing
fn test_ir() -> IntermediateRepresentation {
    IntermediateRepresentation {
        version: "1.5".to_string(),
        pipeline: crate::ir::PipelineMetadata {
            name: "test".to_string(),
            mode: PipelineMode::default(),
            environment: None,
            requires_onepassword: false,
            project_name: None,
            project_path: None,
            trigger: None,
            concurrency: None,
            gate: None,
            changes: None,
            pipeline_tasks: vec![],
            pipeline_task_defs: vec![],
        },
        runtimes: vec![],
        tasks: vec![],
    }
}

#[path = "compiler_tests/basic.rs"]
mod basic;
#[path = "compiler_tests/contributors.rs"]
mod contributors;
#[path = "compiler_tests/dependencies.rs"]
mod dependencies;
#[path = "compiler_tests/inline.rs"]
mod inline;
#[path = "compiler_tests/paths.rs"]
mod paths;
#[path = "compiler_tests/providers.rs"]
mod providers;
#[path = "compiler_tests/purity.rs"]
mod purity;
#[path = "compiler_tests/triggers.rs"]
mod triggers;

#[test]
fn the_flake_a_nix_runtime_resolves_starts_the_workflow() {
    use cuenv_core::manifest::{NixRuntime, Runtime};

    let mut project = Project::new("test-project");
    project.runtime = Some(Runtime::Nix(NixRuntime::default()));
    let paths = trigger_paths_of(
        project,
        TriggerCase {
            module_root: None,
            project_path: "apps/web",
            inputs: &["src/**"],
        },
    );
    for expected in [
        "flake.nix",
        "flake.lock",
        "apps/flake.nix",
        "apps/flake.lock",
        "apps/web/flake.nix",
        "apps/web/flake.lock",
    ] {
        assert!(
            paths.iter().any(|path| path == expected),
            "{expected} is missing from {paths:?}"
        );
    }

    let without = trigger_paths_for_project("apps/web", &["src/**"]);
    assert!(
        !without.iter().any(|path| path.ends_with("flake.lock")),
        "a project without a Nix runtime is not started by a flake: {without:?}"
    );
}
