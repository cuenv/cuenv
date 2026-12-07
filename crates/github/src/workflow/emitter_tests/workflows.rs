use super::{BuildStage, Emitter, GitHubActionsEmitter, ResourceRequirements, TaskPhase};
#[test]
fn test_simple_workflow() {
    let emitter = GitHubActionsEmitter::new()
        .without_nix()
        .without_cuenv_build();
    let ir = super::make_ir(vec![super::make_task("build", &["cargo", "build"])]);

    let yaml = emitter.emit(&ir).unwrap();

    assert!(yaml.contains("name: test-pipeline"));
    assert!(yaml.contains("jobs:"));
    assert!(yaml.contains("build:"));
    assert!(yaml.contains("cuenv task build"));
}

#[test]
fn test_workflow_with_nix() {
    let emitter = GitHubActionsEmitter::new().with_nix();

    // Build provider_hints for GitHub Actions (matching NixContributor)
    let provider_hints = serde_json::json!({
        "github_action": {
            "uses": "cachix/install-nix-action@v31",
            "inputs": {
                "extra_nix_config": "accept-flake-config = true"
            }
        }
    });

    // Create phase tasks that would be contributed by NixContributor
    let mut bootstrap_task = super::make_phase_task(
        "install-nix",
        &["curl ... | sh"],
        TaskPhase::new(BuildStage::Bootstrap, 0),
    );
    bootstrap_task.label = Some("Install Nix".to_string());
    bootstrap_task.contributor = Some("nix".to_string());
    bootstrap_task.provider_hints = Some(provider_hints);

    let mut setup_task = super::make_phase_task(
        "setup-cuenv",
        &["nix build .#cuenv"],
        TaskPhase::new(BuildStage::Setup, 10),
    );
    setup_task.label = Some("Setup cuenv".to_string());
    setup_task.contributor = Some("cuenv".to_string());
    setup_task.depends_on = vec!["install-nix".to_string()];

    let ir = super::make_ir(vec![
        bootstrap_task,
        setup_task,
        super::make_task("build", &["cargo", "build"]),
    ]);

    let yaml = emitter.emit(&ir).unwrap();

    assert!(yaml.contains("cachix/install-nix-action"));
    assert!(yaml.contains("nix build .#cuenv"));
}

#[test]
fn test_workflow_with_cachix() {
    let emitter = GitHubActionsEmitter::new()
        .with_nix()
        .with_cachix("my-cache");

    // Build provider_hints for GitHub Actions (matching NixContributor)
    let nix_provider_hints = serde_json::json!({
        "github_action": {
            "uses": "cachix/install-nix-action@v31",
            "inputs": {
                "extra_nix_config": "accept-flake-config = true"
            }
        }
    });

    // Create phase tasks for Cachix
    let mut bootstrap_task = super::make_phase_task(
        "install-nix",
        &["curl ... | sh"],
        TaskPhase::new(BuildStage::Bootstrap, 0),
    );
    bootstrap_task.label = Some("Install Nix".to_string());
    bootstrap_task.contributor = Some("nix".to_string());
    bootstrap_task.provider_hints = Some(nix_provider_hints);

    let mut cachix_task =
        super::make_phase_task("setup-cachix", &[], TaskPhase::new(BuildStage::Setup, 5));
    cachix_task.label = Some("Setup Cachix (my-cache)".to_string());
    cachix_task.contributor = Some("cachix".to_string());
    cachix_task.depends_on = vec!["install-nix".to_string()];
    cachix_task.provider_hints = Some(serde_json::json!({
        "github_action": {
            "uses": "cachix/cachix-action@v17",
            "inputs": {
                "name": "my-cache",
                "authToken": "${CACHIX_AUTH_TOKEN}"
            }
        }
    }));

    let ir = super::make_ir(vec![
        bootstrap_task,
        cachix_task,
        super::make_task("build", &["cargo", "build"]),
    ]);

    let yaml = emitter.emit(&ir).unwrap();

    assert!(yaml.contains("cachix/cachix-action@v17"));
    assert!(yaml.contains("name: my-cache"));
    assert!(yaml.contains("${{ secrets.CACHIX_AUTH_TOKEN }}"));
    assert!(yaml.contains("Setup Cachix (my-cache)"));
}

#[test]
fn test_workflow_with_dependencies() {
    let emitter = GitHubActionsEmitter::new()
        .without_nix()
        .without_cuenv_build();
    let mut test_task = super::make_task("test", &["cargo", "test"]);
    test_task.depends_on = vec!["build".to_string()];

    let ir = super::make_ir(vec![
        super::make_task("build", &["cargo", "build"]),
        test_task,
    ]);

    let yaml = emitter.emit(&ir).unwrap();

    assert!(yaml.contains("needs:"));
    assert!(yaml.contains("- build"));
}

#[test]
fn test_workflow_with_manual_approval() {
    let emitter = GitHubActionsEmitter::new()
        .without_nix()
        .without_cuenv_build()
        .with_approval_environment("staging");
    let mut deploy_task = super::make_task("deploy", &["./deploy.sh"]);
    deploy_task.manual_approval = true;

    let ir = super::make_ir(vec![deploy_task]);

    let yaml = emitter.emit(&ir).unwrap();

    assert!(yaml.contains("environment: staging"));
}

#[test]
fn test_workflow_with_concurrency_group() {
    let emitter = GitHubActionsEmitter::new()
        .without_nix()
        .without_cuenv_build();
    let mut deploy_task = super::make_task("deploy", &["./deploy.sh"]);
    deploy_task.concurrency_group = Some("production".to_string());

    let ir = super::make_ir(vec![deploy_task]);

    let yaml = emitter.emit(&ir).unwrap();

    assert!(yaml.contains("concurrency:"));
    assert!(yaml.contains("group: production"));
}

#[test]
fn test_workflow_with_custom_runner() {
    let emitter = GitHubActionsEmitter::new()
        .without_nix()
        .without_cuenv_build()
        .with_runner("self-hosted");
    let ir = super::make_ir(vec![super::make_task("build", &["cargo", "build"])]);

    let yaml = emitter.emit(&ir).unwrap();

    assert!(yaml.contains("runs-on: self-hosted"));
}

#[test]
fn test_workflow_with_resource_tags() {
    let emitter = GitHubActionsEmitter::new()
        .without_nix()
        .without_cuenv_build();
    let mut task = super::make_task("build", &["cargo", "build"]);
    task.resources = Some(ResourceRequirements {
        cpu: None,
        memory: None,
        tags: vec!["blacksmith-8vcpu-ubuntu-2404".to_string()],
    });

    let ir = super::make_ir(vec![task]);

    let yaml = emitter.emit(&ir).unwrap();

    assert!(yaml.contains("runs-on: blacksmith-8vcpu-ubuntu-2404"));
}

#[test]
fn test_emit_workflows() {
    let emitter = GitHubActionsEmitter::new()
        .without_nix()
        .without_cuenv_build();
    let ir = super::make_ir(vec![super::make_task("build", &["cargo", "build"])]);

    let workflows = emitter.emit_workflows(&ir).unwrap();

    assert_eq!(workflows.len(), 1);
    assert!(workflows.contains_key("test-pipeline.yml"));
}

#[test]
fn test_sanitize_filename() {
    assert_eq!(
        super::super::sanitize_filename("CI Pipeline"),
        "ci-pipeline"
    );
    assert_eq!(super::super::sanitize_filename("release/v1"), "releasev1");
    assert_eq!(
        super::super::sanitize_filename("test_workflow"),
        "test_workflow"
    );
}

#[test]
fn test_sanitize_job_id() {
    assert_eq!(super::super::sanitize_job_id("build.test"), "build-test");
    assert_eq!(super::super::sanitize_job_id("deploy prod"), "deploy-prod");
}

#[test]
fn test_validation_invalid_id() {
    let emitter = GitHubActionsEmitter::new();
    let ir = super::make_ir(vec![super::make_task("invalid task", &["echo"])]);

    let result = emitter.validate(&ir);
    assert!(result.is_err());
}

#[test]
fn test_validation_missing_dependency() {
    let emitter = GitHubActionsEmitter::new();
    let mut task = super::make_task("test", &["cargo", "test"]);
    task.depends_on = vec!["nonexistent".to_string()];

    let ir = super::make_ir(vec![task]);

    let result = emitter.validate(&ir);
    assert!(result.is_err());
}

#[test]
fn test_format_name() {
    let emitter = GitHubActionsEmitter::new();
    assert_eq!(emitter.format_name(), "github");
    assert_eq!(emitter.file_extension(), "yml");
}

#[test]
fn test_generation_header() {
    let emitter = GitHubActionsEmitter::new()
        .without_nix()
        .without_cuenv_build();
    let ir = super::make_ir(vec![super::make_task("build", &["cargo", "build"])]);

    let yaml = emitter.emit(&ir).unwrap();

    assert!(yaml.starts_with("# Generated by cuenv"));
    assert!(yaml.contains("cuenv sync ci"));
}

#[test]
fn permissions_are_scoped_to_jobs_in_both_modes() {
    let mut emitter = GitHubActionsEmitter::new()
        .without_nix()
        .without_cuenv_build();
    emitter
        .configured_permissions
        .insert("id-token".into(), "write".into());
    emitter
        .configured_permissions
        .insert("checks".into(), "none".into());
    let mut deploy = super::make_task("deploy", &["deploy"]);
    deploy.deployment = true;
    let ir = super::make_ir(vec![super::make_task("check", &["cargo", "check"]), deploy]);
    for (yaml, expected_checks) in [
        (emitter.emit_expanded(&ir).unwrap(), None),
        (emitter.emit_thin(&ir).unwrap(), Some("none")),
    ] {
        let workflow: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
        assert!(workflow.get("permissions").is_none());
        for job in workflow["jobs"].as_mapping().unwrap().values() {
            assert_eq!(job["permissions"]["id-token"].as_str(), None);
            assert_eq!(job["permissions"]["checks"].as_str(), expected_checks);
        }
        if let Some(check) = workflow["jobs"].get("check") {
            assert_eq!(check["permissions"]["contents"].as_str(), Some("read"));
            assert_eq!(
                workflow["jobs"]["deploy"]["permissions"]["contents"].as_str(),
                Some("write")
            );
        }
    }
}

#[test]
fn test_remote_cache_separates_ro_pr_and_protected_rw_credentials() {
    use cuenv_core::manifest::{CacheAuth, CacheProtocol, RemoteCache, RemoteCacheCi};

    let remote_cache = RemoteCache {
        endpoint: "https://cache.example.com".to_string(),
        protocol: CacheProtocol::Http,
        instance: "ci".to_string(),
        upload: true,
        auth: Some(CacheAuth {
            bearer_token_env: Some("CUENV_CACHE_TOKEN".to_string()),
            header: None,
            credential_helper: None,
        }),
        tls: None,
        ci: Some(RemoteCacheCi {
            read_secret: Some("CACHE_RO_TOKEN".to_string()),
            write_secret: Some("CACHE_RW_TOKEN".to_string()),
            write_environment: Some("cache-write".to_string()),
            write_queue: None,
            isolated_cache_dir: true,
            ..Default::default()
        }),
    };

    let emitter = GitHubActionsEmitter::new()
        .without_nix()
        .without_cuenv_build()
        .with_remote_cache(remote_cache);

    // 1. Protected push-only workflow gets write environment + RW secret + trusted cache dir.
    let mut protected_ir = super::make_ir(vec![super::make_task("build", &["cargo", "build"])]);
    protected_ir.pipeline.trigger = Some(cuenv_ci::ir::TriggerCondition {
        branches: vec!["main".to_string()],
        pull_request: Some(false),
        ..Default::default()
    });
    let protected_yaml = emitter.emit_thin(&protected_ir).unwrap();
    assert!(protected_yaml.contains("environment: cache-write"));
    assert!(protected_yaml.contains("secrets.CACHE_RW_TOKEN"));
    assert!(!protected_yaml.contains("secrets.CACHE_RO_TOKEN"));
    assert!(protected_yaml.contains("CUENV_REMOTE_CACHE_UPLOAD: 'true'"));
    assert!(protected_yaml.contains("cuenv-cache/trusted"));

    protected_ir.pipeline.environment = Some("deploy".to_string());
    let conflict_yaml = emitter.emit_thin(&protected_ir).unwrap();
    assert!(conflict_yaml.contains("environment: deploy"));
    assert!(!conflict_yaml.contains("secrets.CACHE_RW_TOKEN"));
    assert!(conflict_yaml.contains("secrets.CACHE_RO_TOKEN"));
    assert!(conflict_yaml.contains("CUENV_REMOTE_CACHE_UPLOAD: 'false'"));

    protected_ir.pipeline.environment = None;
    if let Some(trigger) = &mut protected_ir.pipeline.trigger {
        trigger.manual = Some(cuenv_ci::ir::ManualTriggerConfig {
            enabled: true,
            ..Default::default()
        });
    }
    let manual_yaml = emitter.emit_thin(&protected_ir).unwrap();
    assert!(!manual_yaml.contains("secrets.CACHE_RW_TOKEN"));
    assert!(manual_yaml.contains("secrets.CACHE_RO_TOKEN"));

    // 2. Pull-request workflow gets only RO secret, no write environment, and untrusted cache dir.
    let mut pr_ir = super::make_ir(vec![super::make_task("build", &["cargo", "build"])]);
    pr_ir.pipeline.trigger = Some(cuenv_ci::ir::TriggerCondition {
        branches: vec!["main".to_string()],
        pull_request: Some(true),
        ..Default::default()
    });
    let pr_yaml = emitter.emit_thin(&pr_ir).unwrap();
    assert!(!pr_yaml.contains("environment: cache-write"));
    assert!(!pr_yaml.contains("secrets.CACHE_RW_TOKEN"));
    assert!(pr_yaml.contains("secrets.CACHE_RO_TOKEN"));
    assert!(pr_yaml.contains("CUENV_REMOTE_CACHE_UPLOAD: 'false'"));
    assert!(pr_yaml.contains("cuenv-cache/untrusted"));
}

#[test]
fn test_remote_cache_ambient_mode_preserves_env_and_gates_uploads() {
    use cuenv_core::manifest::{
        CacheAuth, CacheProtocol, RemoteCache, RemoteCacheCi, RemoteCacheCiAuthMode,
    };

    let remote_cache = RemoteCache {
        endpoint: "grpcs://cache.namespace.so:443".to_string(),
        protocol: CacheProtocol::Grpc,
        instance: String::new(),
        upload: true,
        auth: Some(CacheAuth {
            bearer_token_env: None,
            header: None,
            credential_helper: Some("bazel-credential-nsc".to_string()),
        }),
        tls: None,
        ci: Some(RemoteCacheCi {
            auth_mode: RemoteCacheCiAuthMode::Ambient,
            isolated_cache_dir: true,
            ..Default::default()
        }),
    };

    let emitter = GitHubActionsEmitter::new()
        .without_nix()
        .without_cuenv_build()
        .with_remote_cache(remote_cache);

    // Protected push workflow with an existing `environment: production` keeps
    // its environment, does NOT overwrite CUENV_REMOTE_CACHE or inject static
    // secrets, enables upload, and isolates CUENV_CACHE_DIR to trusted.
    let mut protected_ir = super::make_ir(vec![super::make_task("build", &["cargo", "build"])]);
    protected_ir.pipeline.environment = Some("production".to_string());
    protected_ir.pipeline.trigger = Some(cuenv_ci::ir::TriggerCondition {
        branches: vec!["main".to_string()],
        pull_request: Some(false),
        ..Default::default()
    });
    let protected_yaml = emitter.emit_thin(&protected_ir).unwrap();
    assert!(protected_yaml.contains("environment: production"));
    assert!(!protected_yaml.contains("CUENV_REMOTE_CACHE:"));
    assert!(!protected_yaml.contains("secrets.CACHE_"));
    assert!(protected_yaml.contains("CUENV_REMOTE_CACHE_UPLOAD: 'true'"));
    assert!(protected_yaml.contains("cuenv-cache/trusted"));

    // Pull-request workflow disables upload and isolates CUENV_CACHE_DIR to untrusted.
    let mut pr_ir = super::make_ir(vec![super::make_task("build", &["cargo", "build"])]);
    pr_ir.pipeline.trigger = Some(cuenv_ci::ir::TriggerCondition {
        branches: vec!["main".to_string()],
        pull_request: Some(true),
        ..Default::default()
    });
    let pr_yaml = emitter.emit_thin(&pr_ir).unwrap();
    assert!(!pr_yaml.contains("CUENV_REMOTE_CACHE:"));
    assert!(pr_yaml.contains("CUENV_REMOTE_CACHE_UPLOAD: 'false'"));
    assert!(pr_yaml.contains("cuenv-cache/untrusted"));
}

#[test]
fn test_remote_cache_ambient_mode_gates_manual_and_scheduled_triggers_dynamically() {
    use cuenv_core::manifest::{
        CacheAuth, CacheProtocol, RemoteCache, RemoteCacheCi, RemoteCacheCiAuthMode,
    };

    let make_emitter = |upload| {
        GitHubActionsEmitter::new()
            .without_nix()
            .without_cuenv_build()
            .with_remote_cache(RemoteCache {
                endpoint: "grpcs://cache.namespace.so:443".to_string(),
                protocol: CacheProtocol::Grpc,
                instance: String::new(),
                upload,
                auth: Some(CacheAuth {
                    bearer_token_env: None,
                    header: None,
                    credential_helper: Some("bazel-credential-nsc".to_string()),
                }),
                tls: None,
                ci: Some(RemoteCacheCi {
                    auth_mode: RemoteCacheCiAuthMode::Ambient,
                    isolated_cache_dir: true,
                    ..Default::default()
                }),
            })
    };

    let emitter = make_emitter(true);

    // Default-branch push + workflow_dispatch gates upload & cache dir dynamically.
    let mut main_manual_ir = super::make_ir(vec![super::make_task("build", &["cargo", "build"])]);
    main_manual_ir.pipeline.trigger = Some(cuenv_ci::ir::TriggerCondition {
        branches: vec!["main".to_string()],
        pull_request: Some(false),
        manual: Some(cuenv_ci::ir::ManualTriggerConfig {
            enabled: true,
            ..Default::default()
        }),
        ..Default::default()
    });
    let main_manual_yaml = emitter.emit_thin(&main_manual_ir).unwrap();
    assert!(main_manual_yaml.contains(
        "CUENV_REMOTE_CACHE_UPLOAD: ${{ github.event_name == 'push' && github.ref == 'refs/heads/main' }}"
    ));
    assert!(main_manual_yaml.contains(
        "CUENV_CACHE_DIR: ${{ runner.temp }}/cuenv-cache/${{ (github.event_name == 'push' && github.ref == 'refs/heads/main') && 'trusted' || 'untrusted' }}"
    ));

    // Multiple literal branches join with || inside parentheses.
    let mut multi_branch_ir = super::make_ir(vec![super::make_task("build", &["cargo", "build"])]);
    multi_branch_ir.pipeline.trigger = Some(cuenv_ci::ir::TriggerCondition {
        branches: vec!["main".to_string(), "release".to_string()],
        manual: Some(cuenv_ci::ir::ManualTriggerConfig {
            enabled: true,
            ..Default::default()
        }),
        ..Default::default()
    });
    let multi_branch_yaml = emitter.emit_thin(&multi_branch_ir).unwrap();
    assert!(multi_branch_yaml.contains(
        "CUENV_REMOTE_CACHE_UPLOAD: ${{ github.event_name == 'push' && (github.ref == 'refs/heads/main' || github.ref == 'refs/heads/release') }}"
    ));

    // Glob branch patterns fall back to ref_type matching.
    let mut glob_branch_ir = super::make_ir(vec![super::make_task("build", &["cargo", "build"])]);
    glob_branch_ir.pipeline.trigger = Some(cuenv_ci::ir::TriggerCondition {
        branches: vec!["release/*".to_string()],
        scheduled: vec!["0 2 * * *".to_string()],
        ..Default::default()
    });
    let glob_branch_yaml = emitter.emit_thin(&glob_branch_ir).unwrap();
    assert!(glob_branch_yaml.contains(
        "CUENV_REMOTE_CACHE_UPLOAD: ${{ github.event_name == 'push' && github.ref_type == 'branch' }}"
    ));

    // Combined tag + release triggers with manual dispatch emit both event clauses.
    let mut release_ir = super::make_ir(vec![super::make_task("build", &["cargo", "build"])]);
    release_ir.pipeline.trigger = Some(cuenv_ci::ir::TriggerCondition {
        tags: vec!["v*".to_string()],
        release: vec!["published".to_string()],
        manual: Some(cuenv_ci::ir::ManualTriggerConfig {
            enabled: true,
            ..Default::default()
        }),
        ..Default::default()
    });
    let release_yaml = emitter.emit_thin(&release_ir).unwrap();
    assert!(release_yaml.contains(
        "CUENV_REMOTE_CACHE_UPLOAD: ${{ (github.event_name == 'push' && github.ref_type == 'tag') || github.event_name == 'release' }}"
    ));

    // Patterns with single quotes fail closed to disabled.
    let mut unsafe_ir = super::make_ir(vec![super::make_task("build", &["cargo", "build"])]);
    unsafe_ir.pipeline.trigger = Some(cuenv_ci::ir::TriggerCondition {
        branches: vec!["main' || true".to_string()],
        manual: Some(cuenv_ci::ir::ManualTriggerConfig {
            enabled: true,
            ..Default::default()
        }),
        ..Default::default()
    });
    let unsafe_yaml = emitter.emit_thin(&unsafe_ir).unwrap();
    assert!(unsafe_yaml.contains("CUENV_REMOTE_CACHE_UPLOAD: 'false'"));
    assert!(unsafe_yaml.contains("cuenv-cache/untrusted"));

    // upload: false stays statically disabled even on protected + manual workflows.
    let readonly_emitter = make_emitter(false);
    let readonly_yaml = readonly_emitter.emit_thin(&main_manual_ir).unwrap();
    assert!(readonly_yaml.contains("CUENV_REMOTE_CACHE_UPLOAD: 'false'"));
    assert!(readonly_yaml.contains("cuenv-cache/untrusted"));
}

#[test]
fn workflow_run_name_is_emitted_when_configured_and_omitted_by_default() {
    let ir = super::make_ir(vec![super::make_task("build", &["cargo", "build"])]);

    let default_emitter = GitHubActionsEmitter::new()
        .without_nix()
        .without_cuenv_build();
    let default_doc: serde_yaml::Value =
        serde_yaml::from_str(&default_emitter.emit_expanded(&ir).unwrap()).unwrap();
    assert!(default_doc.get("run-name").is_none());

    let config = crate::config::GitHubConfig {
        run_name: Some("Deploy main @ ${{ github.sha }}".to_string()),
        ..Default::default()
    };
    let emitter = GitHubActionsEmitter::from_config(&config)
        .without_nix()
        .without_cuenv_build();
    for yaml in [
        emitter.emit_thin(&ir).unwrap(),
        emitter.emit_expanded(&ir).unwrap(),
    ] {
        let doc: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(
            doc["run-name"].as_str(),
            Some("Deploy main @ ${{ github.sha }}")
        );
    }
}

#[test]
fn thin_job_if_skips_the_pipeline_when_configured_and_is_omitted_by_default() {
    let ir = super::make_ir(vec![super::make_task("deploy", &["deploy"])]);

    let default_emitter = GitHubActionsEmitter::new()
        .without_nix()
        .without_cuenv_build();
    let default_doc: serde_yaml::Value =
        serde_yaml::from_str(&default_emitter.emit_thin(&ir).unwrap()).unwrap();
    let default_jobs = default_doc["jobs"].as_mapping().unwrap();
    assert!(default_jobs.values().all(|job| job.get("if").is_none()));

    let condition = "github.event.pull_request.head.repo.full_name == github.repository";
    let config = crate::config::GitHubConfig {
        if_condition: Some(condition.to_string()),
        ..Default::default()
    };
    let emitter = GitHubActionsEmitter::from_config(&config)
        .without_nix()
        .without_cuenv_build();
    let doc: serde_yaml::Value = serde_yaml::from_str(&emitter.emit_thin(&ir).unwrap()).unwrap();
    let jobs = doc["jobs"].as_mapping().unwrap();
    assert_eq!(jobs.len(), 1);
    assert!(
        jobs.values()
            .all(|job| job["if"].as_str() == Some(condition))
    );
}

#[test]
fn workflow_concurrency_supports_bool_expression_and_per_event_map() {
    use cuenv_core::ci::{CancelInProgressByEvent, CancelInProgressConfig, PipelineConcurrency};

    let emitter = GitHubActionsEmitter::new()
        .without_nix()
        .without_cuenv_build();

    // 1. Static false with default group
    let mut ir_false = super::make_ir(vec![super::make_task("deploy", &["deploy"])]);
    ir_false.pipeline.concurrency = Some(PipelineConcurrency {
        group: None,
        cancel_in_progress: Some(CancelInProgressConfig::Bool(false)),
    });
    for yaml in [
        emitter.emit_thin(&ir_false).unwrap(),
        emitter.emit_expanded(&ir_false).unwrap(),
    ] {
        let doc: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(
            doc["concurrency"]["group"].as_str(),
            Some(GitHubActionsEmitter::DEFAULT_CONCURRENCY_GROUP)
        );
        assert_eq!(
            doc["concurrency"]["cancel-in-progress"].as_bool(),
            Some(false)
        );
    }

    // 2. Expression strings for both group and cancel-in-progress
    let mut ir_expr = super::make_ir(vec![super::make_task("check", &["check"])]);
    ir_expr.pipeline.concurrency = Some(PipelineConcurrency {
        group: Some(
            "pr-title-${{ github.event_name == 'pull_request' && format('pr-{0}', github.event.pull_request.number) || github.run_id }}"
                .to_string(),
        ),
        cancel_in_progress: Some(CancelInProgressConfig::Expression(
            "${{ github.event_name == 'pull_request' }}".to_string(),
        )),
    });
    let expr_doc: serde_yaml::Value =
        serde_yaml::from_str(&emitter.emit_expanded(&ir_expr).unwrap()).unwrap();
    assert_eq!(
        expr_doc["concurrency"]["cancel-in-progress"].as_str(),
        Some("${{ github.event_name == 'pull_request' }}")
    );
    assert!(
        expr_doc["concurrency"]["group"]
            .as_str()
            .unwrap()
            .starts_with("pr-title-")
    );

    // 3. Per-event map rendered as an expression
    let mut ir_events = super::make_ir(vec![super::make_task("check", &["check"])]);
    ir_events.pipeline.concurrency = Some(PipelineConcurrency {
        group: None,
        cancel_in_progress: Some(CancelInProgressConfig::ByEvent(CancelInProgressByEvent {
            pull_request: Some(true),
            push: Some(false),
            ..Default::default()
        })),
    });
    let events_doc: serde_yaml::Value =
        serde_yaml::from_str(&emitter.emit_expanded(&ir_events).unwrap()).unwrap();
    assert_eq!(
        events_doc["concurrency"]["cancel-in-progress"].as_str(),
        Some("${{ github.event_name == 'pull_request' }}")
    );

    // 4. Per-event map with all false simplifies to boolean false
    let mut ir_none = super::make_ir(vec![super::make_task("release", &["release"])]);
    ir_none.pipeline.concurrency = Some(PipelineConcurrency {
        group: Some("release-${{ github.ref }}".to_string()),
        cancel_in_progress: Some(CancelInProgressConfig::ByEvent(CancelInProgressByEvent {
            pull_request: Some(false),
            push: Some(false),
            ..Default::default()
        })),
    });
    let none_doc: serde_yaml::Value =
        serde_yaml::from_str(&emitter.emit_expanded(&ir_none).unwrap()).unwrap();
    assert_eq!(
        none_doc["concurrency"]["cancel-in-progress"].as_bool(),
        Some(false)
    );
}

#[test]
fn pipeline_gate_and_changes_emit_and_verify_truth_table() {
    use cuenv_core::ci::{PipelineChangeLane, PipelineChanges, PipelineGate, TaskGitHubJobConfig};
    use std::collections::BTreeMap;

    let emitter = GitHubActionsEmitter::new()
        .without_nix()
        .without_cuenv_build();

    let rust_task = super::make_task("check.rust", &["cargo", "check"]);
    let web_task = super::make_task("check.web", &["bun", "test"]);
    let mut always_task = super::make_task("pr-title", &["scripts/pr-title.sh"]);
    always_task.github_job = Some(TaskGitHubJobConfig {
        if_condition: Some("github.event_name == 'pull_request'".to_string()),
        ..Default::default()
    });

    let mut ir = super::make_ir(vec![rust_task, web_task, always_task]);
    ir.pipeline.changes = Some(PipelineChanges {
        job: Some("changes".to_string()),
        lanes: BTreeMap::from([
            (
                "rust".to_string(),
                PipelineChangeLane {
                    tasks: vec!["check.rust".to_string()],
                },
            ),
            (
                "web".to_string(),
                PipelineChangeLane {
                    tasks: vec!["check.web".to_string(), "pr-title".to_string()],
                },
            ),
        ]),
        script: None,
        runner: None,
    });
    ir.pipeline.gate = Some(PipelineGate {
        name: "ci-ok".to_string(),
        required: vec!["changes".to_string()],
        runner: None,
        timeout_minutes: Some(5),
    });

    // 1. Expanded workflow: changes job + lane ifs + custom if preserved + gate job.
    let expanded_yaml = emitter.emit_expanded(&ir).expect("emit expanded workflow");
    let doc: serde_yaml::Value = serde_yaml::from_str(&expanded_yaml).expect("parse expanded yaml");

    let changes_job = &doc["jobs"]["changes"];
    assert_eq!(
        changes_job["outputs"]["rust"].as_str(),
        Some("${{ steps.detect.outputs.rust }}")
    );
    assert_eq!(
        changes_job["outputs"]["web"].as_str(),
        Some("${{ steps.detect.outputs.web }}")
    );
    let detect_step = &changes_job["steps"][1];
    assert_eq!(detect_step["id"].as_str(), Some("detect"));
    let detect_run = detect_step["run"].as_str().expect("detect run script");
    assert!(detect_run.contains(
        "cuenv ci --pipeline 'test-pipeline' --dry-run --plan-format lines --output \"$plan\""
    ));
    // The provider supplies the base, and nothing may reference a flag `cuenv ci` lacks.
    assert!(!detect_run.contains("--affected"));

    assert_eq!(
        doc["jobs"]["check-rust"]["if"].as_str(),
        Some("needs.changes.outputs.rust == 'true'")
    );
    assert_eq!(
        doc["jobs"]["check-web"]["if"].as_str(),
        Some("needs.changes.outputs.web == 'true'")
    );
    // Explicit task `if` overrides automatic lane `if`.
    assert_eq!(
        doc["jobs"]["pr-title"]["if"].as_str(),
        Some("github.event_name == 'pull_request'")
    );

    let gate_job = &doc["jobs"]["ci-ok"];
    assert_eq!(gate_job["name"].as_str(), Some("ci-ok"));
    assert_eq!(gate_job["if"].as_str(), Some("always()"));
    assert_eq!(
        gate_job["permissions"]
            .as_mapping()
            .map(serde_yaml::Mapping::len),
        Some(0)
    );
    let gate_needs: Vec<&str> = gate_job["needs"]
        .as_sequence()
        .expect("gate needs")
        .iter()
        .filter_map(serde_yaml::Value::as_str)
        .collect();
    assert_eq!(
        gate_needs,
        vec!["changes", "check-rust", "check-web", "pr-title"]
    );

    // Execute the generated dependency-free POSIX sh gate script against the pass/skip/fail/cancel truth table.
    let gate_script = gate_job["steps"][0]["run"]
        .as_str()
        .expect("gate run script");
    let cases = [
        // (changes[req], check-rust, check-web, pr-title, expected_pass)
        ("success", "success", "success", "success", true),
        ("success", "skipped", "skipped", "skipped", true),
        ("skipped", "success", "success", "success", false),
        ("failure", "success", "success", "success", false),
        ("cancelled", "success", "success", "success", false),
        ("success", "failure", "skipped", "success", false),
        ("success", "skipped", "cancelled", "success", false),
    ];
    for (r0, r1, r2, r3, expected_pass) in cases {
        let status = std::process::Command::new("sh")
            .arg("-c")
            .arg(gate_script)
            .env("NEED_RESULT_0", r0)
            .env("NEED_RESULT_1", r1)
            .env("NEED_RESULT_2", r2)
            .env("NEED_RESULT_3", r3)
            .status()
            .expect("run POSIX sh gate script");
        assert_eq!(
            status.success(),
            expected_pass,
            "gate truth table mismatch for ({r0}, {r1}, {r2}, {r3})"
        );
    }

    // 2. Thin workflow also emits the gate job needing the main thin job.
    let mut thin_ir = ir.clone();
    thin_ir.pipeline.changes = None;
    if let Some(gate) = thin_ir.pipeline.gate.as_mut() {
        gate.required.clear();
    }
    let thin_yaml = emitter.emit_thin(&thin_ir).expect("emit thin workflow");
    let thin_doc: serde_yaml::Value = serde_yaml::from_str(&thin_yaml).expect("parse thin yaml");
    assert_eq!(thin_doc["jobs"]["ci-ok"]["if"].as_str(), Some("always()"));
    assert_eq!(
        thin_doc["jobs"]["ci-ok"]["needs"][0].as_str(),
        Some("test-pipeline")
    );

    // 3. Custom detection script hook replaces the default detection step.
    let mut custom_ir = ir;
    if let Some(changes) = custom_ir.pipeline.changes.as_mut() {
        changes.script = Some("./scripts/detect-lanes.sh".to_string());
    }
    let custom_yaml = emitter
        .emit_expanded(&custom_ir)
        .expect("emit custom changes script");
    let custom_doc: serde_yaml::Value =
        serde_yaml::from_str(&custom_yaml).expect("parse custom yaml");
    assert_eq!(
        custom_doc["jobs"]["changes"]["steps"][1]["run"].as_str(),
        Some("./scripts/detect-lanes.sh")
    );
}

#[test]
fn change_lane_does_not_capture_other_tasks_sharing_its_job_id_prefix() {
    use cuenv_core::ci::{PipelineChangeLane, PipelineChanges};
    use std::collections::BTreeMap;

    let emitter = GitHubActionsEmitter::new()
        .without_nix()
        .without_cuenv_build();

    let mut ir = super::make_ir(vec![
        super::make_task("check", &["cargo", "check"]),
        super::make_task("check-web", &["bun", "test"]),
    ]);
    ir.pipeline.changes = Some(PipelineChanges {
        job: None,
        lanes: BTreeMap::from([(
            "rust".to_string(),
            PipelineChangeLane {
                tasks: vec!["check".to_string()],
            },
        )]),
        script: None,
        runner: None,
    });

    let yaml = emitter.emit_expanded(&ir).expect("emit expanded workflow");
    let doc: serde_yaml::Value = serde_yaml::from_str(&yaml).expect("parse yaml");

    assert_eq!(
        doc["jobs"]["check"]["if"].as_str(),
        Some("needs.changes.outputs.rust == 'true'")
    );
    assert!(doc["jobs"]["check-web"]["if"].is_null());
    assert!(doc["jobs"]["check-web"]["needs"].is_null());
}

#[test]
fn job_concurrency_default_group_is_namespaced_by_workflow() {
    use cuenv_core::ci::{CancelInProgressConfig, PipelineConcurrency, TaskGitHubJobConfig};

    let emitter = GitHubActionsEmitter::new()
        .without_nix()
        .without_cuenv_build();

    let mut task = super::make_task("deploy", &["deploy"]);
    task.github_job = Some(TaskGitHubJobConfig {
        concurrency: Some(PipelineConcurrency {
            group: None,
            cancel_in_progress: Some(CancelInProgressConfig::Bool(true)),
        }),
        ..Default::default()
    });

    let yaml = emitter
        .emit_expanded(&super::make_ir(vec![task]))
        .expect("emit expanded workflow");
    let doc: serde_yaml::Value = serde_yaml::from_str(&yaml).expect("parse yaml");

    assert_eq!(
        doc["jobs"]["deploy"]["concurrency"]["group"].as_str(),
        Some("${{ github.workflow }}-deploy-${{ github.ref }}")
    );
}

/// Run the generated default detection step with a stub `cuenv` that plans the
/// given task names, and return the lane outputs it wrote.
fn run_detection_step(
    detect_run: &str,
    planned_tasks: Option<&[&str]>,
) -> std::collections::BTreeMap<String, String> {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir().expect("temp dir");
    let stub = dir.path().join("cuenv");
    let body = match planned_tasks {
        // Honour `--output <file>` like `cuenv ci --dry-run --plan-format lines`.
        Some(tasks) => {
            let lines = tasks.join("\n") + if tasks.is_empty() { "" } else { "\n" };
            format!(
                "#!/bin/sh\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = --output ]; then out=\"$2\"; fi\n  shift\ndone\nprintf '%s' '{lines}' > \"$out\"\n"
            )
        }
        None => "#!/bin/sh\necho 'unexpected argument' >&2\nexit 2\n".to_string(),
    };
    std::fs::write(&stub, body).expect("write stub");
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).expect("chmod stub");

    let github_output = dir.path().join("github_output");
    std::fs::write(&github_output, "").expect("create output file");
    let path = format!(
        "{}:{}",
        dir.path().display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(detect_run)
        .env("PATH", path)
        .env("RUNNER_TEMP", dir.path())
        .env("GITHUB_OUTPUT", &github_output)
        .status()
        .expect("run detection step");
    assert!(status.success(), "detection step must succeed");

    std::fs::read_to_string(&github_output)
        .expect("read outputs")
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(lane, value)| (lane.to_string(), value.to_string()))
        .collect()
}

fn detection_ir() -> cuenv_ci::ir::IntermediateRepresentation {
    use cuenv_core::ci::{PipelineChangeLane, PipelineChanges};
    use std::collections::BTreeMap;

    let mut ir = super::make_ir(vec![
        super::make_task("test", &["cargo", "test"]),
        super::make_task("test-integration", &["cargo", "test"]),
        super::make_task("lint", &["cargo", "clippy"]),
    ]);
    let lane = |tasks: &[&str]| PipelineChangeLane {
        tasks: tasks.iter().map(|task| (*task).to_string()).collect(),
    };
    ir.pipeline.changes = Some(PipelineChanges {
        job: None,
        lanes: BTreeMap::from([
            ("unit".to_string(), lane(&["test"])),
            ("integration".to_string(), lane(&["test-integration"])),
            ("style".to_string(), lane(&["lint", "test"])),
        ]),
        script: None,
        runner: None,
    });
    ir
}

fn detection_script(ir: &cuenv_ci::ir::IntermediateRepresentation) -> String {
    let emitter = GitHubActionsEmitter::new()
        .without_nix()
        .without_cuenv_build();
    let yaml = emitter.emit_expanded(ir).expect("emit expanded workflow");
    let doc: serde_yaml::Value = serde_yaml::from_str(&yaml).expect("parse yaml");
    doc["jobs"]["changes"]["steps"]
        .as_sequence()
        .and_then(|steps| {
            steps
                .iter()
                .find(|step| step["id"].as_str() == Some("detect"))
        })
        .and_then(|step| step["run"].as_str())
        .expect("detect step script")
        .to_string()
}

#[test]
fn change_detection_matches_whole_task_names_when_executed() {
    let script = detection_script(&detection_ir());

    // Only `test-integration` is affected: `test` must not match it as a substring.
    let outputs = run_detection_step(&script, Some(&["test-integration"]));
    assert_eq!(outputs["unit"], "false");
    assert_eq!(outputs["integration"], "true");
    assert_eq!(outputs["style"], "false");

    // A lane is true when any of its tasks is affected.
    let outputs = run_detection_step(&script, Some(&["test", "unrelated"]));
    assert_eq!(outputs["unit"], "true");
    assert_eq!(outputs["integration"], "false");
    assert_eq!(outputs["style"], "true");

    // Nothing affected.
    let outputs = run_detection_step(&script, Some(&[]));
    assert!(outputs.values().all(|value| value == "false"));
}

#[test]
fn change_detection_runs_every_lane_when_cuenv_cannot_plan() {
    let script = detection_script(&detection_ir());
    let outputs = run_detection_step(&script, None);
    assert_eq!(outputs.len(), 3);
    assert!(outputs.values().all(|value| value == "true"));
}

#[test]
fn change_lane_naming_an_unknown_task_is_rejected() {
    let mut ir = detection_ir();
    if let Some(changes) = ir.pipeline.changes.as_mut() {
        changes
            .lanes
            .get_mut("unit")
            .expect("unit lane")
            .tasks
            .push("tset".to_string());
    }
    let emitter = GitHubActionsEmitter::new()
        .without_nix()
        .without_cuenv_build();
    let err = emitter.emit_expanded(&ir).expect_err("unknown lane task");
    assert!(err.to_string().contains("lane 'unit'"), "{err}");
    assert!(err.to_string().contains("'tset'"), "{err}");
}

#[test]
fn change_lane_with_an_invalid_name_or_no_tasks_is_rejected() {
    use cuenv_core::ci::PipelineChangeLane;

    let emitter = GitHubActionsEmitter::new()
        .without_nix()
        .without_cuenv_build();

    let mut bad_name = detection_ir();
    if let Some(changes) = bad_name.pipeline.changes.as_mut() {
        changes.lanes.insert(
            "x\"; rm -rf /; \"".to_string(),
            PipelineChangeLane {
                tasks: vec!["test".to_string()],
            },
        );
    }
    assert!(emitter.emit_expanded(&bad_name).is_err());

    let mut empty = detection_ir();
    if let Some(changes) = empty.pipeline.changes.as_mut() {
        changes
            .lanes
            .insert("none".to_string(), PipelineChangeLane { tasks: vec![] });
    }
    assert!(emitter.emit_expanded(&empty).is_err());
}

#[test]
fn gate_naming_an_unknown_or_colliding_job_is_rejected() {
    use cuenv_core::ci::PipelineGate;

    let emitter = GitHubActionsEmitter::new()
        .without_nix()
        .without_cuenv_build();
    let gate = |name: &str, required: &[&str]| PipelineGate {
        name: name.to_string(),
        required: required.iter().map(|id| (*id).to_string()).collect(),
        runner: None,
        timeout_minutes: None,
    };

    let mut unknown = super::make_ir(vec![super::make_task("test", &["cargo", "test"])]);
    unknown.pipeline.gate = Some(gate("ci-ok", &["tset"]));
    let err = emitter
        .emit_expanded(&unknown)
        .expect_err("unknown required job");
    assert!(err.to_string().contains("'tset'"), "{err}");

    let mut collision = super::make_ir(vec![super::make_task("ci-ok", &["cargo", "test"])]);
    collision.pipeline.gate = Some(gate("ci-ok", &[]));
    assert!(emitter.emit_expanded(&collision).is_err());

    let mut thin_changes = detection_ir();
    thin_changes.pipeline.gate = None;
    assert!(emitter.emit_thin(&thin_changes).is_err());
}

#[test]
fn workflow_name_and_file_are_configurable_and_default_to_the_generated_name() {
    let mut ir = super::make_ir(vec![super::make_task("build", &["cargo", "build"])]);
    ir.pipeline.project_name = Some("intar".to_string());
    ir.pipeline.name = "pr-title".to_string();

    let default_emitter = GitHubActionsEmitter::new()
        .without_nix()
        .without_cuenv_build();
    let (default_file, default_yaml) = default_emitter.emit_thin_workflow(&ir).unwrap();
    assert_eq!(default_file, "intar-pr-title.yml");
    let default_doc: serde_yaml::Value = serde_yaml::from_str(&default_yaml).unwrap();
    assert_eq!(default_doc["name"].as_str(), Some("intar-pr-title"));

    let config = crate::config::GitHubConfig {
        name: Some("PR title".to_string()),
        file: Some("pr-title.yml".to_string()),
        ..Default::default()
    };
    let emitter = GitHubActionsEmitter::from_config(&config)
        .without_nix()
        .without_cuenv_build();

    let (file, yaml) = emitter.emit_thin_workflow(&ir).unwrap();
    assert_eq!(file, "pr-title.yml");
    let doc: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
    assert_eq!(doc["name"].as_str(), Some("PR title"));

    let expanded = emitter.emit_workflows(&ir).unwrap();
    assert_eq!(expanded.keys().collect::<Vec<_>>(), ["pr-title.yml"]);
    let doc: serde_yaml::Value = serde_yaml::from_str(&expanded["pr-title.yml"]).unwrap();
    assert_eq!(doc["name"].as_str(), Some("PR title"));
    // The workflow's own path filter follows the configured file.
    assert!(!expanded["pr-title.yml"].contains("intar-pr-title.yml"));

    // A name alone leaves the file name as generated.
    let name_only = crate::config::GitHubConfig {
        name: Some("CI".to_string()),
        ..Default::default()
    };
    let (file, _) = GitHubActionsEmitter::from_config(&name_only)
        .without_nix()
        .without_cuenv_build()
        .emit_thin_workflow(&ir)
        .unwrap();
    assert_eq!(file, "intar-pr-title.yml");
}

fn github_token_env_count(yaml: &str) -> usize {
    yaml.matches("secrets.GITHUB_TOKEN").count()
}

#[test]
fn github_token_is_passed_by_default_and_can_be_withheld_per_pipeline_and_task() {
    let ir = super::make_ir(vec![super::make_task("build", &["cargo", "build"])]);

    let default_emitter = GitHubActionsEmitter::new()
        .without_nix()
        .without_cuenv_build();
    assert!(github_token_env_count(&default_emitter.emit_thin(&ir).unwrap()) > 0);
    assert!(github_token_env_count(&default_emitter.emit_expanded(&ir).unwrap()) > 0);

    let config = crate::config::GitHubConfig {
        token: Some(false),
        ..Default::default()
    };
    let withheld = GitHubActionsEmitter::from_config(&config)
        .without_nix()
        .without_cuenv_build();
    assert_eq!(github_token_env_count(&withheld.emit_thin(&ir).unwrap()), 0);
    let expanded = withheld.emit_expanded(&ir).unwrap();
    assert_eq!(github_token_env_count(&expanded), 0);
    // The rest of the GitHub context is still there.
    assert!(expanded.contains("GITHUB_ACTOR"));

    // A task can withhold it from a pipeline that passes it.
    let mut task_ir = super::make_ir(vec![super::make_task("build", &["cargo", "build"])]);
    task_ir.tasks[0].github_job = Some(cuenv_core::ci::TaskGitHubJobConfig {
        token: Some(false),
        ..Default::default()
    });
    assert_eq!(
        github_token_env_count(&default_emitter.emit_expanded(&task_ir).unwrap()),
        0
    );

    // And pass it to a pipeline that withholds it.
    task_ir.tasks[0].github_job = Some(cuenv_core::ci::TaskGitHubJobConfig {
        token: Some(true),
        ..Default::default()
    });
    assert!(github_token_env_count(&withheld.emit_expanded(&task_ir).unwrap()) > 0);

    // A token the project sets itself is never removed.
    let mut own = super::make_task("build", &["cargo", "build"]);
    own.env.insert(
        "GITHUB_TOKEN".to_string(),
        "${{ secrets.DEPLOY_TOKEN }}".to_string(),
    );
    let own_ir = super::make_ir(vec![own]);
    assert!(
        withheld
            .emit_expanded(&own_ir)
            .unwrap()
            .contains("secrets.DEPLOY_TOKEN")
    );
}

#[test]
fn job_name_overrides_the_display_name_but_not_the_job_id() {
    let mut ir = super::make_ir(vec![super::make_task("web-ui", &["bun", "test"])]);
    ir.tasks[0].github_job = Some(cuenv_core::ci::TaskGitHubJobConfig {
        job_name: Some("Chromium smoke ${{ matrix.tag }}".to_string()),
        ..Default::default()
    });
    let emitter = GitHubActionsEmitter::new()
        .without_nix()
        .without_cuenv_build();
    let doc: serde_yaml::Value =
        serde_yaml::from_str(&emitter.emit_expanded(&ir).unwrap()).unwrap();
    let job = &doc["jobs"]["web-ui"];
    assert_eq!(
        job["name"].as_str(),
        Some("Chromium smoke ${{ matrix.tag }}")
    );
}
