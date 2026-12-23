use super::{
    ActivationCondition, BuildStage, Compiler, CompilerOptions, ContributorTask, CueTaskCondition,
    HashMap, Pipeline, PipelineTask, Project, SecretRef, Task, TaskCondition, TaskNode, TaskRef,
};
#[test]
fn test_contributor_no_condition_always_active() {
    let project = Project::new("test");
    let compiler = Compiler::new(project);
    let ir = super::test_ir();

    // No `when` condition = always active
    let contributor = super::test_contributor("test", None);
    assert!(compiler.cue_contributor_is_active(&contributor, &ir));
}

#[test]
fn test_contributor_always_true_active() {
    let project = Project::new("test");
    let compiler = Compiler::new(project);
    let ir = super::test_ir();

    let contributor = super::test_contributor(
        "test",
        Some(ActivationCondition {
            always: Some(true),
            ..Default::default()
        }),
    );
    assert!(compiler.cue_contributor_is_active(&contributor, &ir));
}

#[test]
fn test_contributor_always_false_inactive() {
    use cuenv_core::manifest::{NixRuntime, Runtime};

    let mut project = Project::new("test");
    project.runtime = Some(Runtime::Nix(NixRuntime::default()));
    let compiler = Compiler::new(project);
    let ir = super::test_ir();

    // always: false explicitly disables the contributor
    let contributor = super::test_contributor(
        "test",
        Some(ActivationCondition {
            always: Some(false),
            runtime_type: vec!["nix".to_string()],
            ..Default::default()
        }),
    );
    assert!(!compiler.cue_contributor_is_active(&contributor, &ir));
}

#[test]
fn always_true_still_requires_other_conditions() {
    use cuenv_core::manifest::{NixRuntime, Runtime};

    let contributor = super::test_contributor(
        "nix",
        Some(ActivationCondition {
            always: Some(true),
            runtime_type: vec!["nix".to_string()],
            ..Default::default()
        }),
    );
    let ir = super::test_ir();
    assert!(
        !Compiler::new(Project::new("without-nix")).cue_contributor_is_active(&contributor, &ir)
    );

    let mut project = Project::new("with-nix");
    project.runtime = Some(Runtime::Nix(NixRuntime::default()));
    assert!(Compiler::new(project).cue_contributor_is_active(&contributor, &ir));
}

#[test]
fn service_conditions_check_presence_and_primary_commands() {
    use cuenv_core::manifest::{Command, Entrypoint, Script, Service};

    let ir = super::test_ir();
    let empty = Compiler::new(Project::new("empty"));
    for (presence, expected) in [(Some(true), false), (Some(false), true), (None, true)] {
        let contributor = super::test_contributor(
            "service",
            Some(ActivationCondition {
                has_service: presence,
                ..Default::default()
            }),
        );
        assert_eq!(empty.cue_contributor_is_active(&contributor, &ir), expected);
    }

    let mut project = Project::new("with-service");
    project.services.insert(
        "database".to_string(),
        Service {
            entrypoint: Entrypoint::Command(Command {
                command: "env MODE=dev redis-server --port 1234".to_string(),
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    project.services.insert(
        "script".to_string(),
        Service {
            entrypoint: Entrypoint::Script(Script {
                script: "redis-server".to_string(),
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    let compiler = Compiler::new(project);
    for (presence, commands, expected) in [
        (Some(true), vec!["redis-server"], true),
        (Some(true), vec!["postgres", "redis-server"], true),
        (Some(true), vec!["postgres"], false),
        (Some(false), vec![], false),
    ] {
        let contributor = super::test_contributor(
            "service",
            Some(ActivationCondition {
                has_service: presence,
                service_command: commands.into_iter().map(str::to_string).collect(),
                ..Default::default()
            }),
        );
        assert_eq!(
            compiler.cue_contributor_is_active(&contributor, &ir),
            expected
        );
    }

    let mut script_only = Project::new("script-only");
    script_only.services.insert(
        "script".to_string(),
        Service {
            entrypoint: Entrypoint::Script(Script {
                script: "redis-server".to_string(),
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    let contributor = super::test_contributor(
        "service",
        Some(ActivationCondition {
            has_service: Some(true),
            service_command: vec!["redis-server".to_string()],
            ..Default::default()
        }),
    );
    assert!(!Compiler::new(script_only).cue_contributor_is_active(&contributor, &ir));
}

#[test]
fn test_contributor_runtime_type_matches_nix() {
    use cuenv_core::manifest::{NixRuntime, Runtime};

    let mut project = Project::new("test");
    project.runtime = Some(Runtime::Nix(NixRuntime::default()));

    let compiler = Compiler::new(project);
    let ir = super::test_ir();

    let contributor = super::test_contributor(
        "nix",
        Some(ActivationCondition {
            runtime_type: vec!["nix".to_string()],
            ..Default::default()
        }),
    );
    assert!(compiler.cue_contributor_is_active(&contributor, &ir));
}

#[test]
fn test_contributor_runtime_type_no_match() {
    use cuenv_core::manifest::{NixRuntime, Runtime};

    let mut project = Project::new("test");
    project.runtime = Some(Runtime::Nix(NixRuntime::default()));

    let compiler = Compiler::new(project);
    let ir = super::test_ir();

    // Project has Nix runtime, but condition requires "devenv"
    let contributor = super::test_contributor(
        "devenv-only",
        Some(ActivationCondition {
            runtime_type: vec!["devenv".to_string()],
            ..Default::default()
        }),
    );
    assert!(!compiler.cue_contributor_is_active(&contributor, &ir));
}

#[test]
fn test_contributor_runtime_type_no_runtime_set() {
    let project = Project::new("test");
    let compiler = Compiler::new(project);
    let ir = super::test_ir();

    // No runtime set but condition requires runtime type
    let contributor = super::test_contributor(
        "needs-nix",
        Some(ActivationCondition {
            runtime_type: vec!["nix".to_string()],
            ..Default::default()
        }),
    );
    assert!(!compiler.cue_contributor_is_active(&contributor, &ir));
}

#[test]
fn task_labels_match_any_label_on_a_selected_pipeline_task() {
    for (labels, expected) in [
        (vec!["test"], true),
        (vec!["coverage"], true),
        (vec!["lint"], false),
        (vec![], false),
    ] {
        let mut project = Project::new("test");
        project.tasks.insert(
            "selected".to_string(),
            TaskNode::Task(Box::new(Task {
                command: "echo".to_string(),
                labels: labels.into_iter().map(str::to_string).collect(),
                ..Default::default()
            })),
        );
        project.tasks.insert(
            "unselected".to_string(),
            TaskNode::Task(Box::new(Task {
                command: "echo".to_string(),
                labels: vec!["coverage".to_string()],
                ..Default::default()
            })),
        );
        let pipeline = Pipeline {
            tasks: vec![PipelineTask::Simple(TaskRef::from_name("selected"))],
            ..Default::default()
        };
        let compiler = Compiler::with_options(
            project,
            CompilerOptions {
                pipeline: Some(pipeline),
                ..Default::default()
            },
        );
        let contributor = super::test_contributor(
            "coverage",
            Some(ActivationCondition {
                task_labels: vec!["test".to_string(), "coverage".to_string()],
                ..Default::default()
            }),
        );
        let ir = compiler.compile().unwrap();
        assert_eq!(
            compiler.cue_contributor_is_active(&contributor, &ir),
            expected
        );
    }
}

#[test]
fn task_conditions_follow_selected_groups_sequences_and_dependencies() {
    use cuenv_core::tasks::{TaskDependency, TaskGroup};

    let task = |command: &str, args: &[&str], labels: &[&str]| {
        TaskNode::Task(Box::new(Task {
            command: command.to_string(),
            args: args.iter().map(|arg| (*arg).to_string()).collect(),
            labels: labels.iter().map(|label| (*label).to_string()).collect(),
            ..Default::default()
        }))
    };
    let group = |children: HashMap<String, TaskNode>| {
        TaskNode::Group(TaskGroup {
            type_: "group".to_string(),
            depends_on: vec![],
            max_concurrency: None,
            description: None,
            children,
        })
    };
    let mut selected = Task {
        command: "cargo".to_string(),
        args: vec!["test".to_string()],
        labels: vec!["test".to_string()],
        ..Default::default()
    };
    selected
        .depends_on
        .push(TaskDependency::from_name("prepare"));
    let mut project = Project::new("test");
    project.tasks.insert(
        "group".to_string(),
        group(HashMap::from([(
            "nested".to_string(),
            group(HashMap::from([(
                "check".to_string(),
                TaskNode::Task(Box::new(selected)),
            )])),
        )])),
    );
    project.tasks.insert(
        "sequence".to_string(),
        TaskNode::Sequence(vec![task("gh", &["models"], &["integration"])]),
    );
    project.tasks.insert(
        "prepare".to_string(),
        task("coverage-tool", &[], &["coverage"]),
    );
    project.tasks.insert(
        "unrelated".to_string(),
        task("unrelated-tool", &[], &["unrelated"]),
    );

    for (entry, commands, labels, expected) in [
        ("group", vec!["cargo", "test"], vec!["test"], true),
        ("group", vec!["coverage-tool"], vec!["coverage"], true),
        ("sequence", vec!["gh", "models"], vec!["integration"], true),
        ("group", vec!["unrelated-tool"], vec![], false),
        ("group", vec![], vec!["unrelated"], false),
    ] {
        let compiler = Compiler::with_options(
            project.clone(),
            CompilerOptions {
                pipeline: Some(Pipeline {
                    tasks: vec![PipelineTask::Simple(TaskRef::from_name(entry))],
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
        let ir = compiler.compile().unwrap();
        let contributor = super::test_contributor(
            "conditional",
            Some(ActivationCondition {
                task_command: commands.into_iter().map(str::to_string).collect(),
                task_labels: labels.into_iter().map(str::to_string).collect(),
                ..Default::default()
            }),
        );
        assert_eq!(
            compiler.cue_contributor_is_active(&contributor, &ir),
            expected
        );
    }
}

#[test]
fn test_contributor_cuenv_source_matches() {
    use cuenv_core::ci::CI;
    use cuenv_manifest::config::{CIConfig, CuenvConfig, CuenvSource};
    use std::collections::BTreeMap;

    let mut project = Project::new("test");
    project.config = Some(cuenv_manifest::config::Config::default());
    project.ci = Some(CI {
        pipelines: BTreeMap::new(),
        ..Default::default()
    });
    // Set cuenv source to "git"
    if let Some(ref mut config) = project.config {
        config.ci = Some(CIConfig {
            cuenv: Some(CuenvConfig {
                source: CuenvSource::Git,
                ..Default::default()
            }),
        });
    }

    let compiler = Compiler::new(project);
    let ir = super::test_ir();

    let contributor = super::test_contributor(
        "cuenv-git",
        Some(ActivationCondition {
            cuenv_source: vec!["git".to_string()],
            ..Default::default()
        }),
    );
    assert!(compiler.cue_contributor_is_active(&contributor, &ir));
}

fn cuenv_version_script_for_config(configured_version: Option<&str>) -> Vec<String> {
    use cuenv_manifest::config::{CIConfig, Config, CuenvConfig};

    let mut project = Project::new("test");
    if let Some(version) = configured_version {
        project.config = Some(Config {
            ci: Some(CIConfig {
                cuenv: Some(CuenvConfig {
                    version: version.to_string(),
                    ..Default::default()
                }),
            }),
            ..Default::default()
        });
    }

    let contributor_task = ContributorTask {
        ci: None,
        id: "cuenv.setup".to_string(),
        label: None,
        description: None,
        command: None,
        args: vec![],
        script: Some("echo ${CUENV_VERSION}".to_string()),
        shell: true,
        env: HashMap::default(),
        secrets: HashMap::default(),
        inputs: vec![],
        outputs: vec![],
        hermetic: false,
        depends_on: vec![],
        priority: 10,
        condition: None,
        provider: None,
    };

    Compiler::new(project)
        .contributor_task_to_ir(&contributor_task, "cuenv")
        .command
}

#[test]
fn test_cuenv_contributor_version_defaults_to_active_binary() {
    assert_eq!(
        cuenv_version_script_for_config(None),
        vec![format!("echo {}", cuenv_core::VERSION)]
    );
}

#[test]
fn test_cuenv_contributor_version_self_uses_active_binary() {
    assert_eq!(
        cuenv_version_script_for_config(Some("self")),
        vec![format!("echo {}", cuenv_core::VERSION)]
    );
}

#[test]
fn test_cuenv_contributor_version_preserves_latest() {
    assert_eq!(
        cuenv_version_script_for_config(Some("latest")),
        vec!["echo latest".to_string()]
    );
}

#[test]
fn test_cuenv_contributor_version_preserves_explicit_version() {
    assert_eq!(
        cuenv_version_script_for_config(Some("0.51.2")),
        vec!["echo 0.51.2".to_string()]
    );
}

#[test]
fn test_contributor_multiple_conditions_and_logic() {
    use cuenv_core::manifest::{NixRuntime, Runtime};

    let mut project = Project::new("test");
    project.runtime = Some(Runtime::Nix(NixRuntime::default()));

    let compiler = Compiler::new(project);
    let ir = super::test_ir();

    // Condition requires nix runtime AND devenv source (which doesn't match)
    let contributor = super::test_contributor(
        "multi-condition",
        Some(ActivationCondition {
            runtime_type: vec!["nix".to_string()],
            cuenv_source: vec!["nix".to_string()], // default is "release", not "nix"
            ..Default::default()
        }),
    );
    // Runtime matches but cuenv_source doesn't (default is "release")
    assert!(!compiler.cue_contributor_is_active(&contributor, &ir));
}

// =========================================================================
// Contributor Task Conversion Tests
// =========================================================================

#[test]
fn test_contributor_task_to_ir_command() {
    let contributor_task = ContributorTask {
        ci: None,
        id: "test-task".to_string(),
        label: Some("Test Task".to_string()),
        description: None,
        command: Some("echo".to_string()),
        args: vec!["hello".to_string()],
        script: None,
        shell: false,
        env: HashMap::default(),
        secrets: HashMap::default(),
        inputs: vec![],
        outputs: vec![],
        hermetic: false,
        depends_on: vec![],
        priority: 10,
        condition: None,
        provider: None,
    };

    let ir_task = super::test_compiler().contributor_task_to_ir(&contributor_task, "github");

    assert_eq!(ir_task.id, "cuenv:contributor:test-task");
    // Commands are wrapped with cuenv exec for tool activation
    assert_eq!(
        ir_task.command,
        vec!["cuenv", "exec", "--", "echo", "hello"]
    );
    assert!(!ir_task.shell);
    assert_eq!(ir_task.priority, Some(10));
    assert_eq!(ir_task.phase, Some(BuildStage::Setup)); // priority 10 = Setup
}

#[test]
fn test_contributor_task_to_ir_script() {
    let contributor_task = ContributorTask {
        ci: None,
        id: "script-task".to_string(),
        label: None,
        description: None,
        command: None,
        args: vec![],
        script: Some("echo line1\necho line2".to_string()),
        shell: true,
        env: HashMap::default(),
        secrets: HashMap::default(),
        inputs: vec![],
        outputs: vec![],
        hermetic: false,
        depends_on: vec!["other".to_string()],
        priority: 5,
        condition: None,
        provider: None,
    };

    let ir_task = super::test_compiler().contributor_task_to_ir(&contributor_task, "github");

    assert_eq!(ir_task.id, "cuenv:contributor:script-task");
    assert_eq!(ir_task.command, vec!["echo line1\necho line2"]);
    assert!(ir_task.shell);
    assert_eq!(ir_task.depends_on, vec!["cuenv:contributor:other"]);
    assert_eq!(ir_task.priority, Some(5));
    assert_eq!(ir_task.phase, Some(BuildStage::Bootstrap)); // priority 5 = Bootstrap
}

#[test]
fn test_contributor_task_to_ir_github_action() {
    use cuenv_core::ci::{GitHubActionConfig, TaskProviderConfig};

    let mut inputs = std::collections::BTreeMap::new();
    inputs.insert(
        "extra_nix_config".to_string(),
        serde_json::Value::String("accept-flake-config = true".to_string()),
    );

    let contributor_task = ContributorTask {
        ci: Some(
            serde_json::from_value(serde_json::json!({"github": {
                "permissions": {"id-token": "write"}, "tasks": ["publish.cue"]
            }}))
            .unwrap(),
        ),
        id: "nix.install".to_string(),
        label: Some("Install Nix".to_string()),
        description: None,
        command: None,
        args: vec![],
        script: None,
        shell: false,
        env: HashMap::default(),
        secrets: HashMap::default(),
        inputs: vec![],
        outputs: vec![],
        hermetic: false,
        depends_on: vec![],
        priority: 0,
        condition: None,
        provider: Some(TaskProviderConfig {
            github: Some(GitHubActionConfig {
                uses: "cachix/install-nix-action@v31".to_string(),
                inputs,
                if_condition: Some("runner.os == 'Linux'".to_string()),
            }),
        }),
    };

    let ir_task = super::test_compiler().contributor_task_to_ir(&contributor_task, "nix");

    assert_eq!(
        ir_task
            .github_permissions
            .get("id-token")
            .map(String::as_str),
        Some("write")
    );
    assert_eq!(ir_task.github_task_filter, vec!["publish.cue"]);
    assert_eq!(ir_task.id, "cuenv:contributor:nix.install");
    assert_eq!(ir_task.command, [] as [String; 0]); // No command, uses action
    assert!(ir_task.provider_hints.is_some());
    assert_eq!(ir_task.phase, Some(BuildStage::Bootstrap)); // priority 0 = Bootstrap

    // Verify the GitHub action is in provider_hints
    let hints = ir_task.provider_hints.as_ref().unwrap();
    let github_action = hints.get("github_action").unwrap();
    assert_eq!(
        github_action.get("uses").and_then(|v| v.as_str()),
        Some("cachix/install-nix-action@v31")
    );
    assert_eq!(
        github_action.get("if").and_then(|v| v.as_str()),
        Some("runner.os == 'Linux'")
    );
}

#[test]
fn test_contributor_task_to_ir_secrets() {
    use cuenv_core::ci::SecretRefConfig;

    let mut secrets = std::collections::HashMap::new();
    secrets.insert(
        "SIMPLE_SECRET".to_string(),
        SecretRef::Simple("SECRET_NAME".to_string()),
    );
    secrets.insert(
        "DETAILED_SECRET".to_string(),
        SecretRef::Detailed(SecretRefConfig {
            source: "DETAILED_SOURCE".to_string(),
            cache_key: true,
        }),
    );

    let contributor_task = ContributorTask {
        ci: None,
        id: "secrets-task".to_string(),
        label: None,
        description: None,
        command: Some("echo".to_string()),
        args: vec!["test".to_string()],
        script: None,
        shell: false,
        env: HashMap::default(),
        secrets,
        inputs: vec![],
        outputs: vec![],
        hermetic: false,
        depends_on: vec![],
        priority: 10,
        condition: None,
        provider: None,
    };

    let ir_task = super::test_compiler().contributor_task_to_ir(&contributor_task, "github");

    assert_eq!(ir_task.secrets.len(), 2);
    assert_eq!(ir_task.phase, Some(BuildStage::Setup));

    // Check simple secret conversion
    let simple = ir_task.secrets.get("SIMPLE_SECRET").unwrap();
    assert_eq!(simple.source, "SECRET_NAME");
    assert!(!simple.cache_key);

    // Check detailed secret conversion
    let detailed = ir_task.secrets.get("DETAILED_SECRET").unwrap();
    assert_eq!(detailed.source, "DETAILED_SOURCE");
    assert!(detailed.cache_key);
}

#[test]
fn test_contributor_task_to_ir_env_vars() {
    let mut env = std::collections::HashMap::new();
    env.insert("VAR1".to_string(), "value1".to_string());
    env.insert("VAR2".to_string(), "value2".to_string());

    let contributor_task = ContributorTask {
        ci: None,
        id: "env-task".to_string(),
        label: None,
        description: None,
        command: Some("printenv".to_string()),
        args: vec![],
        script: None,
        shell: false,
        env,
        secrets: HashMap::default(),
        inputs: vec![],
        outputs: vec![],
        hermetic: false,
        depends_on: vec![],
        priority: 10,
        condition: None,
        provider: None,
    };

    let ir_task = super::test_compiler().contributor_task_to_ir(&contributor_task, "github");

    assert_eq!(ir_task.env.len(), 2);
    assert_eq!(ir_task.env.get("VAR1"), Some(&"value1".to_string()));
    assert_eq!(ir_task.env.get("VAR2"), Some(&"value2".to_string()));
    assert_eq!(ir_task.phase, Some(BuildStage::Setup));
}

#[test]
fn test_contributor_task_to_ir_command_with_args() {
    let contributor_task = ContributorTask {
        ci: None,
        id: "bun.workspace.install".to_string(),
        label: Some("Install Bun Dependencies".to_string()),
        description: None,
        command: Some("bun".to_string()),
        args: vec!["install".to_string(), "--frozen-lockfile".to_string()],
        script: None,
        shell: false,
        env: HashMap::default(),
        secrets: HashMap::default(),
        inputs: vec!["package.json".to_string(), "bun.lock".to_string()],
        outputs: vec![],
        hermetic: false,
        depends_on: vec![],
        priority: 10,
        condition: None,
        provider: None,
    };

    let ir_task = super::test_compiler().contributor_task_to_ir(&contributor_task, "bun.workspace");

    assert_eq!(ir_task.id, "cuenv:contributor:bun.workspace.install");
    // Commands are wrapped with cuenv exec for tool activation
    assert_eq!(
        ir_task.command,
        vec!["cuenv", "exec", "--", "bun", "install", "--frozen-lockfile"]
    );
    assert!(!ir_task.shell);
    assert_eq!(ir_task.phase, Some(BuildStage::Setup));
    assert_eq!(ir_task.inputs, vec!["package.json", "bun.lock"]);
}

#[test]
fn test_contributor_task_to_ir_cuenv_contributor_not_wrapped() {
    // Tasks from the cuenv contributor should NOT be wrapped with cuenv exec
    // because they are setting up cuenv itself
    let contributor_task = ContributorTask {
        ci: None,
        id: "cuenv.setup".to_string(),
        label: Some("Setup cuenv".to_string()),
        description: None,
        command: Some("brew".to_string()),
        args: vec!["install".to_string(), "cuenv/cuenv/cuenv".to_string()],
        script: None,
        shell: false,
        env: HashMap::default(),
        secrets: HashMap::default(),
        inputs: vec![],
        outputs: vec![],
        hermetic: false,
        depends_on: vec![],
        priority: 10,
        condition: None,
        provider: None,
    };

    let ir_task = super::test_compiler().contributor_task_to_ir(&contributor_task, "cuenv");

    assert_eq!(ir_task.id, "cuenv:contributor:cuenv.setup");
    // Should NOT be wrapped - cuenv contributor tasks set up cuenv itself
    assert_eq!(
        ir_task.command,
        vec!["brew", "install", "cuenv/cuenv/cuenv"]
    );
}

#[test]
fn test_contributor_task_to_ir_cuenv_command_with_args_not_wrapped() {
    let contributor_task = ContributorTask {
        ci: None,
        id: "1password.setup".to_string(),
        label: Some("Setup 1Password".to_string()),
        description: None,
        command: Some("cuenv".to_string()),
        args: vec![
            "secrets".to_string(),
            "setup".to_string(),
            "onepassword".to_string(),
        ],
        script: None,
        shell: false,
        env: HashMap::default(),
        secrets: HashMap::default(),
        inputs: vec![],
        outputs: vec![],
        hermetic: false,
        depends_on: vec!["cuenv.setup".to_string()],
        priority: 20,
        condition: None,
        provider: None,
    };

    let ir_task = super::test_compiler().contributor_task_to_ir(&contributor_task, "1password");

    assert_eq!(ir_task.id, "cuenv:contributor:1password.setup");
    assert_eq!(
        ir_task.command,
        vec!["cuenv", "secrets", "setup", "onepassword"]
    );
    assert_eq!(ir_task.phase, Some(BuildStage::Setup));
}

#[test]
fn test_contributor_task_to_ir_bootstrap_not_wrapped() {
    // Bootstrap phase tasks (priority < 10) should NOT be wrapped with cuenv exec
    // because they run before cuenv is built
    let contributor_task = ContributorTask {
        ci: None,
        id: "setup.rust".to_string(),
        label: Some("Setup Rust".to_string()),
        description: None,
        command: Some("rustup".to_string()),
        args: vec!["default".to_string(), "stable".to_string()],
        script: None,
        shell: false,
        env: HashMap::default(),
        secrets: HashMap::default(),
        inputs: vec![],
        outputs: vec![],
        hermetic: false,
        depends_on: vec![],
        priority: 6, // Bootstrap phase
        condition: None,
        provider: None,
    };

    let ir_task = super::test_compiler().contributor_task_to_ir(&contributor_task, "rust");

    assert_eq!(ir_task.id, "cuenv:contributor:setup.rust");
    // Should NOT be wrapped - bootstrap tasks run before cuenv.setup
    assert_eq!(ir_task.command, vec!["rustup", "default", "stable"]);
    assert_eq!(ir_task.phase, Some(BuildStage::Bootstrap));
}

#[test]
fn test_derive_stage_from_priority_bootstrap() {
    // Priority 0-9 = Bootstrap
    assert_eq!(
        Compiler::derive_stage_from_priority(0, None),
        BuildStage::Bootstrap
    );
    assert_eq!(
        Compiler::derive_stage_from_priority(5, None),
        BuildStage::Bootstrap
    );
    assert_eq!(
        Compiler::derive_stage_from_priority(9, None),
        BuildStage::Bootstrap
    );
}

/// Lower runs earlier, so a negative priority is bootstrap rather than a
/// success step after the pipeline (issue 383).
#[test]
fn a_negative_priority_is_bootstrap() {
    assert_eq!(
        Compiler::derive_stage_from_priority(-1, None),
        BuildStage::Bootstrap
    );
    assert_eq!(
        Compiler::derive_stage_from_priority(i32::MIN, None),
        BuildStage::Bootstrap
    );
}

#[test]
fn test_derive_stage_from_priority_setup() {
    // Priority 10-49 = Setup
    assert_eq!(
        Compiler::derive_stage_from_priority(10, None),
        BuildStage::Setup
    );
    assert_eq!(
        Compiler::derive_stage_from_priority(25, None),
        BuildStage::Setup
    );
    assert_eq!(
        Compiler::derive_stage_from_priority(49, None),
        BuildStage::Setup
    );
}

#[test]
fn test_derive_stage_from_priority_success() {
    // Priority 50+ = Success
    assert_eq!(
        Compiler::derive_stage_from_priority(50, None),
        BuildStage::Success
    );
    assert_eq!(
        Compiler::derive_stage_from_priority(100, None),
        BuildStage::Success
    );
}

#[test]
fn test_derive_stage_from_priority_failure_condition() {
    // on_failure condition = Failure regardless of priority
    assert_eq!(
        Compiler::derive_stage_from_priority(0, Some(CueTaskCondition::OnFailure)),
        BuildStage::Failure
    );
    assert_eq!(
        Compiler::derive_stage_from_priority(50, Some(CueTaskCondition::OnFailure)),
        BuildStage::Failure
    );
}

// Tests for cue_task_condition_to_ir
#[test]
fn test_cue_task_condition_to_ir_on_success() {
    let result = Compiler::cue_task_condition_to_ir(CueTaskCondition::OnSuccess);
    assert_eq!(result, TaskCondition::OnSuccess);
}

#[test]
fn test_cue_task_condition_to_ir_on_failure() {
    let result = Compiler::cue_task_condition_to_ir(CueTaskCondition::OnFailure);
    assert_eq!(result, TaskCondition::OnFailure);
}

#[test]
fn test_cue_task_condition_to_ir_always() {
    let result = Compiler::cue_task_condition_to_ir(CueTaskCondition::Always);
    assert_eq!(result, TaskCondition::Always);
}

fn secrets_provider_condition() -> ActivationCondition {
    ActivationCondition {
        secrets_provider: vec!["onepassword".to_string()],
        ..Default::default()
    }
}

/// A project with a `deploy` task that pulls `env`, and the IR of its
/// pipeline.
fn project_pulling(env: serde_json::Value) -> (Project, crate::ir::IntermediateRepresentation) {
    let mut project = Project::new("test");
    project.tasks.insert(
        "deploy".to_string(),
        TaskNode::Task(Box::new(Task {
            command: "true".to_string(),
            env: serde_json::from_value(env).unwrap(),
            ..Default::default()
        })),
    );
    let mut ir = super::test_ir();
    ir.tasks = Compiler::new(project.clone()).compile().unwrap().tasks;
    (project, ir)
}

#[test]
fn test_contributor_secrets_provider_uses_the_env_a_task_pulls() {
    let (project, ir) = project_pulling(serde_json::json!({"TOKEN": "op://vault/item/field"}));
    let compiler = Compiler::new(project);
    let contributor = super::test_contributor("1password", Some(secrets_provider_condition()));
    assert!(compiler.cue_contributor_is_active(&contributor, &ir));

    let (project, ir) = project_pulling(serde_json::json!({"TOKEN": "plain"}));
    assert!(!Compiler::new(project).cue_contributor_is_active(&contributor, &ir));
}

#[test]
fn test_contributor_secrets_provider_counts_scoped_arms_only_for_the_pipeline() {
    let (mut project, ir) = project_pulling(serde_json::json!({
        "TOKEN": {
            "cuenvScopedVar": true,
            "production": {"resolver": "onepassword", "ref": "op://vault/item/field"},
        },
    }));
    project
        .environments
        .insert("production".to_string(), serde_json::json!({}));
    let compiler = Compiler::new(project);
    let contributor = super::test_contributor("1password", Some(secrets_provider_condition()));
    // A pull request pipeline names no environment, so it never needs the
    // production secret.
    assert!(!compiler.cue_contributor_is_active(&contributor, &ir));

    let mut production = ir.clone();
    production.pipeline.environment = Some("production".to_string());
    assert!(compiler.cue_contributor_is_active(&contributor, &production));

    let mut staging = ir;
    staging.pipeline.environment = Some("staging".to_string());
    assert!(!compiler.cue_contributor_is_active(&contributor, &staging));
}

fn infrastructure_compiler(project: Project) -> Compiler {
    Compiler::with_options(
        project,
        CompilerOptions {
            infrastructure: true,
            ..Default::default()
        },
    )
}

#[test]
fn test_contributor_secrets_provider_uses_infrastructure_secrets() {
    let mut project = Project::new("test");
    project.infrastructure = Some(serde_json::json!({
        "state": {"d1": {"token": {"resolver": "onepassword", "ref": "op://vault/item/field"}}},
    }));
    let compiler = infrastructure_compiler(project);
    let contributor = super::test_contributor("1password", Some(secrets_provider_condition()));
    assert!(compiler.cue_contributor_is_active(&contributor, &super::test_ir()));

    let mut project = Project::new("test");
    project.infrastructure = Some(serde_json::json!({
        "state": {"turso": {"url": "http://127.0.0.1:8080", "token": "plain"}},
    }));
    let compiler = infrastructure_compiler(project);
    assert!(!compiler.cue_contributor_is_active(&contributor, &super::test_ir()));
}

#[test]
fn test_contributor_secrets_provider_ignores_infrastructure_secrets_in_project_pipelines() {
    // An infrastructure.cue beside the project's env.cue: the project's own
    // pipelines never resolve its state credentials, so need no login.
    let mut project = Project::new("test");
    project.infrastructure = Some(serde_json::json!({
        "state": {"d1": {"token": {"resolver": "onepassword", "ref": "op://vault/item/field"}}},
    }));
    let compiler = Compiler::new(project);
    let contributor = super::test_contributor("1password", Some(secrets_provider_condition()));
    assert!(!compiler.cue_contributor_is_active(&contributor, &super::test_ir()));
}

#[test]
fn test_contributor_secrets_provider_ignores_contexts_that_never_serve_tasks() {
    let (mut project, ir) = project_pulling(serde_json::json!({
        "TOKEN": {
            "cuenvScopedVar": true,
            "plan": {"resolver": "onepassword", "ref": "op://vault/item/field"},
        },
    }));
    project.contexts.insert(
        "plan".to_string(),
        cuenv_core::context::When(serde_json::Map::from_iter([(
            "infrastructure".to_string(),
            serde_json::Value::String("plan".to_string()),
        )])),
    );
    let contributor = super::test_contributor("1password", Some(secrets_provider_condition()));
    // A project pipeline runs tasks, which the plan context never serves.
    assert!(!Compiler::new(project).cue_contributor_is_active(&contributor, &ir));
}

#[test]
fn test_contributor_secrets_provider_uses_resource_argument_secrets() {
    let mut project = Project::new("test");
    project.infrastructure = Some(serde_json::json!({
        "state": {"turso": {"url": "http://127.0.0.1:8080", "token": "plain"}},
        "resources": {"ci_token": {
            "type": "infisical_secret",
            "configuration": {
                "name": "CLOUDFLARE_API_TOKEN",
                "value": {"resolver": "onepassword", "ref": "op://vault/item/field"},
            },
        }},
    }));
    let compiler = infrastructure_compiler(project);
    let contributor = super::test_contributor("1password", Some(secrets_provider_condition()));
    assert!(compiler.cue_contributor_is_active(&contributor, &super::test_ir()));
}

fn project_pulling_scoped_values() -> Project {
    let mut project = Project::new("test");
    let task: Task = serde_json::from_value(serde_json::json!({
        "command": "deploy",
        "env": {
            "API_URL": {
                "cuenvScopedVar": true,
                "default": "http://localhost",
                "production": "https://api.example.com",
            },
            "TOKEN": {
                "cuenvScopedVar": true,
                "production": {"resolver": "onepassword", "ref": "op://vault/item/field"},
            },
        },
    }))
    .unwrap();
    project
        .tasks
        .insert("deploy".to_string(), TaskNode::Task(Box::new(task)));
    project
}

fn compile_for_environment(
    project: Project,
    environment: Option<&str>,
) -> crate::ir::IntermediateRepresentation {
    let options = CompilerOptions {
        pipeline: Some(cuenv_core::ci::Pipeline {
            environment: environment.map(str::to_string),
            ..Default::default()
        }),
        ..Default::default()
    };
    Compiler::with_options(project, options).compile().unwrap()
}

#[test]
fn test_scoped_task_env_is_lowered_for_the_pipeline_environment() {
    let local = compile_for_environment(project_pulling_scoped_values(), None);
    assert_eq!(
        local.tasks[0].env.get("API_URL").map(String::as_str),
        Some("http://localhost")
    );
    // A secret has no value to write into a workflow.
    assert!(!local.tasks[0].env.contains_key("TOKEN"));

    let production = compile_for_environment(project_pulling_scoped_values(), Some("production"));
    assert_eq!(
        production.tasks[0].env.get("API_URL").map(String::as_str),
        Some("https://api.example.com")
    );
}

#[test]
fn test_contributor_secrets_provider_counts_a_pulled_scoped_secret_for_its_environment() {
    let contributor = super::test_contributor("1password", Some(secrets_provider_condition()));
    let compiler = Compiler::new(project_pulling_scoped_values());

    let mut production = super::test_ir();
    production.tasks = compile_for_environment(project_pulling_scoped_values(), None).tasks;
    production.pipeline.environment = Some("production".to_string());
    assert!(compiler.cue_contributor_is_active(&contributor, &production));

    // The secret is the production key of the value: staging never reads it.
    let mut staging = production.clone();
    staging.pipeline.environment = Some("staging".to_string());
    assert!(!compiler.cue_contributor_is_active(&contributor, &staging));
}

fn context_when(fact: &str, value: serde_json::Value) -> cuenv_core::context::When {
    cuenv_core::context::When(serde_json::Map::from_iter([(fact.to_string(), value)]))
}

#[test]
fn test_a_pull_request_job_needs_no_login_for_an_apply_only_secret() {
    // `apply` is a context of infrastructure applies: a task never sees it, so
    // a pull request job has no reason to log in to 1Password for it.
    let (mut project, ir) = project_pulling(serde_json::json!({
        "TOKEN": {
            "cuenvScopedVar": true,
            "default": "read-only",
            "apply": {"resolver": "onepassword", "ref": "op://vault/item/field"},
        },
    }));
    project.contexts.insert(
        "apply".to_string(),
        context_when("infrastructure", serde_json::json!("apply")),
    );
    let contributor = super::test_contributor("1password", Some(secrets_provider_condition()));
    assert!(!Compiler::new(project).cue_contributor_is_active(&contributor, &ir));
}

fn project_with_scoped_infrastructure_token() -> Project {
    let mut project = Project::new("test");
    project.contexts.insert(
        "workload".to_string(),
        context_when("infrastructure", serde_json::Value::Null),
    );
    project.contexts.insert(
        "apply".to_string(),
        context_when("infrastructure", serde_json::json!("apply")),
    );
    project.infrastructure = Some(serde_json::json!({
        "env": {
            "TOKEN": {
                "cuenvScopedVar": true,
                "workload": {"resolver": "onepassword", "ref": "op://vault/workload/token"},
                "default": "plain",
            },
        },
    }));
    project
}

#[test]
fn test_infrastructure_workflows_skip_a_secret_only_a_context_that_cannot_apply_holds() {
    // `workload` needs `infrastructure: null`, which an infrastructure action
    // never has, so the workflow cannot receive that arm.
    let contributor = super::test_contributor("1password", Some(secrets_provider_condition()));
    let compiler = infrastructure_compiler(project_with_scoped_infrastructure_token());
    assert!(!compiler.cue_contributor_is_active(&contributor, &super::test_ir()));
}

#[test]
fn test_infrastructure_workflows_log_in_for_a_context_they_can_have() {
    let contributor = super::test_contributor("1password", Some(secrets_provider_condition()));
    let mut project = project_with_scoped_infrastructure_token();
    project.infrastructure = Some(serde_json::json!({
        "env": {
            "TOKEN": {
                "cuenvScopedVar": true,
                "apply": {"resolver": "onepassword", "ref": "op://vault/apply/token"},
            },
        },
    }));
    let compiler = infrastructure_compiler(project);
    assert!(compiler.cue_contributor_is_active(&contributor, &super::test_ir()));
}

#[test]
fn test_a_job_needs_a_login_only_for_the_tasks_its_pipeline_runs() {
    let mut project = Project::new("test");
    for (name, env) in [
        ("lint", serde_json::json!({"MODE": "strict"})),
        (
            "publish",
            serde_json::json!({"TOKEN": "op://vault/item/field"}),
        ),
    ] {
        project.tasks.insert(
            name.to_string(),
            TaskNode::Task(Box::new(Task {
                command: "true".to_string(),
                env: serde_json::from_value(env).unwrap(),
                ..Default::default()
            })),
        );
    }
    let contributor = super::test_contributor("1password", Some(secrets_provider_condition()));
    let pipeline_running = |task: &str| {
        let compiler = Compiler::with_options(
            project.clone(),
            CompilerOptions {
                pipeline: Some(cuenv_core::ci::Pipeline::default()),
                ..Default::default()
            },
        );
        let mut ir = super::test_ir();
        ir.tasks = Compiler::new(project.clone()).compile().unwrap().tasks;
        ir.pipeline.pipeline_tasks = vec![task.to_string()];
        compiler.cue_contributor_is_active(&contributor, &ir)
    };
    // The IR holds every task of the project, but a pipeline that runs only
    // `lint` never resolves the token `publish` pulls.
    assert!(!pipeline_running("lint"));
    assert!(pipeline_running("publish"));
}

#[test]
fn test_a_task_written_inline_in_the_pipeline_counts_for_the_login() {
    // `schema.#Task & {...}` in a pipeline's `tasks` is not a task of the
    // project, but the job runs it and resolves what it pulls.
    let inline = |env: serde_json::Value| {
        PipelineTask::Node(TaskNode::Task(Box::new(Task {
            command: "deploy".to_string(),
            description: Some("deploy".to_string()),
            env: serde_json::from_value(env).unwrap(),
            ..Default::default()
        })))
    };
    let contributor = super::test_contributor("1password", Some(secrets_provider_condition()));
    let active = |env: serde_json::Value| {
        let options = CompilerOptions {
            pipeline: Some(Pipeline {
                tasks: vec![inline(env)],
                ..Default::default()
            }),
            ..Default::default()
        };
        let compiler = Compiler::with_options(Project::new("test"), options);
        let ir = compiler.compile().unwrap();
        compiler.cue_contributor_is_active(&contributor, &ir)
    };
    assert!(active(
        serde_json::json!({"TOKEN": "op://vault/item/field"})
    ));
    assert!(!active(serde_json::json!({"TOKEN": "plain"})));
}
