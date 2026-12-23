use super::{
    CachePolicy, Compiler, CompilerOptions, Input, Project, Task, TaskDependency, TaskNode,
};

#[test]
fn test_compile_simple_task() {
    let mut project = Project::new("test-project");
    project.tasks.insert(
        "build".to_string(),
        TaskNode::Task(Box::new(Task {
            command: "cargo".to_string(),
            args: vec!["build".to_string()],
            inputs: vec![cuenv_core::tasks::Input::Path("src/**/*.rs".to_string())],
            outputs: vec!["target/debug/binary".to_string()],
            ..Default::default()
        })),
    );

    let compiler = Compiler::new(project);
    let ir = compiler.compile().unwrap();

    assert_eq!(ir.version, "1.5");
    assert_eq!(ir.pipeline.name, "test-project");
    assert_eq!(ir.tasks.len(), 1);
    assert_eq!(ir.tasks[0].id, "build");
    assert_eq!(ir.tasks[0].command, vec!["cargo", "build"]);
    assert_eq!(ir.tasks[0].inputs, vec!["src/**/*.rs"]);
}

#[test]
fn test_compile_task_with_dependencies() {
    let mut project = Project::new("test-project");

    project.tasks.insert(
        "test".to_string(),
        TaskNode::Task(Box::new(Task {
            command: "cargo".to_string(),
            args: vec!["test".to_string()],
            depends_on: vec![TaskDependency::from_name("build")],
            ..Default::default()
        })),
    );

    project.tasks.insert(
        "build".to_string(),
        TaskNode::Task(Box::new(Task {
            command: "cargo".to_string(),
            args: vec!["build".to_string()],
            ..Default::default()
        })),
    );

    let compiler = Compiler::new(project);
    let ir = compiler.compile().unwrap();

    assert_eq!(ir.tasks.len(), 2);

    let test_task = ir.tasks.iter().find(|t| t.id == "test").unwrap();
    assert_eq!(test_task.depends_on, vec!["build"]);
}

#[test]
fn expanded_task_output_still_compiles_to_an_artifact_download() {
    let mut project = Project::new("test-project");
    project.tasks.insert(
        "docs.build".to_string(),
        TaskNode::Task(Box::new(Task {
            command: "build-docs".to_string(),
            outputs: vec!["docs/dist".to_string()],
            ..Default::default()
        })),
    );
    project.tasks.insert(
        "docs.deploy".to_string(),
        TaskNode::Task(Box::new(Task {
            command: "deploy-docs".to_string(),
            inputs: vec![Input::Task(cuenv_core::tasks::TaskOutput {
                task: "docs.build".to_string(),
                map: None,
            })],
            ..Default::default()
        })),
    );
    project.expand_cross_project_references(std::path::Path::new(""));

    let compiler = Compiler::with_options(
        project,
        CompilerOptions {
            ci_mode: true,
            ..Default::default()
        },
    );
    let ir = compiler.compile().unwrap();
    let deploy = ir
        .tasks
        .iter()
        .find(|task| task.id == "docs.deploy")
        .unwrap();

    assert_eq!(deploy.artifact_downloads.len(), 1);
    assert_eq!(deploy.artifact_downloads[0].name, "docs-build-artifacts");
    assert_eq!(deploy.artifact_downloads[0].path, "docs/dist");
}

#[test]
fn hyphenated_task_output_resolves_its_artifact_download_path() {
    let mut project = Project::new("test-project");
    project.tasks.insert(
        "ci.flake-drv-paths".to_string(),
        TaskNode::Task(Box::new(Task {
            command: "list-drvs".to_string(),
            outputs: vec!["out/drv-paths".to_string()],
            ..Default::default()
        })),
    );
    project.tasks.insert(
        "ci.consume".to_string(),
        TaskNode::Task(Box::new(Task {
            command: "consume".to_string(),
            inputs: vec![Input::Task(cuenv_core::tasks::TaskOutput {
                task: "ci.flake-drv-paths".to_string(),
                map: None,
            })],
            ..Default::default()
        })),
    );
    project.expand_cross_project_references(std::path::Path::new(""));

    let compiler = Compiler::with_options(
        project,
        CompilerOptions {
            ci_mode: true,
            ..Default::default()
        },
    );
    let ir = compiler.compile().unwrap();
    let consume = ir
        .tasks
        .iter()
        .find(|task| task.id == "ci.consume")
        .unwrap();

    assert_eq!(consume.artifact_downloads.len(), 1);
    assert_eq!(consume.artifact_downloads[0].path, "out/drv-paths");
}

#[test]
fn test_compile_deployment_task() {
    let mut project = Project::new("test-project");

    project.tasks.insert(
        "deploy".to_string(),
        TaskNode::Task(Box::new(Task {
            command: "kubectl".to_string(),
            args: vec!["apply".to_string()],
            labels: vec!["deployment".to_string()],
            ..Default::default()
        })),
    );

    let compiler = Compiler::new(project);
    let ir = compiler.compile().unwrap();

    assert_eq!(ir.tasks.len(), 1);
    assert!(ir.tasks[0].deployment);
    assert_eq!(ir.tasks[0].cache_policy, CachePolicy::Disabled);
}

#[test]
fn test_compile_script_task() {
    let mut project = Project::new("test-project");

    project.tasks.insert(
        "script-task".to_string(),
        TaskNode::Task(Box::new(Task {
            script: Some("echo 'Running script'\nls -la".to_string()),
            ..Default::default()
        })),
    );

    let compiler = Compiler::new(project);
    let ir = compiler.compile().unwrap();

    assert_eq!(ir.tasks.len(), 1);
    assert!(!ir.tasks[0].shell);
    assert_eq!(
        ir.tasks[0].command,
        vec!["bash", "-c", "echo 'Running script'\nls -la"]
    );
}

#[test]
fn task_ci_direct_execution_survives_deserialization_and_compilation() {
    let task: Task = serde_json::from_value(serde_json::json!({
        "command": "nix",
        "env": {
            "CUENV_ARCH": "cuenv:passthrough:CUENV_ARCH",
            "LITERAL": "value"
        },
        "ci": {"github": {"execution": "direct"}}
    }))
    .unwrap();
    let mut project = Project::new("direct");
    project
        .tasks
        .insert("build".into(), TaskNode::Task(Box::new(task)));
    let ir = Compiler::new(project).compile().unwrap();
    assert_eq!(
        ir.tasks[0].github_execution,
        Some(cuenv_core::ci::TaskGitHubExecution::Direct)
    );
}

#[test]
fn direct_execution_rejects_env_only_cuenv_can_resolve() {
    for value in [
        serde_json::json!({"resolver": "exec", "command": "fetch-token"}),
        serde_json::json!("cuenv:passthrough:TOKEN"),
    ] {
        let task: Task = serde_json::from_value(serde_json::json!({
            "command": "nix",
            "env": {"TOKEN": value},
            "ci": {"github": {"execution": "direct"}}
        }))
        .unwrap();
        let mut project = Project::new("direct");
        project
            .tasks
            .insert("build".into(), TaskNode::Task(Box::new(task)));
        let error = Compiler::new(project).compile().unwrap_err().to_string();
        assert!(error.contains("'TOKEN'"), "{error}");
    }
}

#[test]
fn direct_execution_rejects_arguments_only_cuenv_can_list() {
    let task: Task = serde_json::from_value(serde_json::json!({
        "command": "eslint",
        "args": [cuenv_core::tasks::ChangedFilesArg { filter: vec!["**/*.ts".into()] }.to_placeholder()],
        "ci": {"github": {"execution": "direct"}}
    }))
    .unwrap();
    let mut project = Project::new("direct");
    project
        .tasks
        .insert("lint".into(), TaskNode::Task(Box::new(task)));
    let error = Compiler::new(project).compile().unwrap_err().to_string();
    assert!(error.contains("changed files"), "{error}");
}

#[test]
fn task_ci_permissions_survive_deserialization_and_compilation() {
    let task: Task = serde_json::from_value(serde_json::json!({
        "command": "publish",
        "ci": {"github": {"permissions": {"packages": "write"}}}
    }))
    .unwrap();
    let mut project = Project::new("permissions");
    project
        .tasks
        .insert("publish".into(), TaskNode::Task(Box::new(task)));
    let ir = Compiler::new(project).compile().unwrap();
    assert_eq!(
        ir.tasks[0]
            .github_permissions
            .get("packages")
            .map(String::as_str),
        Some("write")
    );
}
