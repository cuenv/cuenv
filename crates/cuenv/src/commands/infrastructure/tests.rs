use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use cuenv_infrastructure::state::{
    LegacyMigrationAccess, LegacyMigrationCopy, LegacyMigrationDeleteRequest,
    LegacyMigrationRecordRequest, LegacyMigrationSnapshotRead, LegacyMigrationSource,
    LegacyMigrationWriterRequest, MigrationMutation,
};
use cuenv_infrastructure::{
    ChangedRecord, ConditionalPut, InfrastructureError, LastWriter, LockInformation, LockRequest,
    ManagedResource, MemoryStateStore, ProjectInstance, RecordVersion, RecoverOverrides,
    ResourceAddress, StateLock, StateStore, TenantKey, UnrecordedStore,
};
use cuenv_manifest::environment::EnvValue;
use cuenv_manifest::manifest::{Infrastructure, InfrastructurePolicyAction, InfrastructureState};
use tokio::sync::mpsc;

use super::action::CueDiagnostics;
use super::confirm::{AnswerFuture, Answers};
use super::dispatch::{CommandContext, EngineInputs, StoreScope};
use super::evaluation::{self, EnvironmentSelection, NameCheck, Needs, TargetRequest, TopLevel};
use super::guard::{GuardRequest, SelectionFacts, Siblings};
use super::interrupts::{Interrupts, SignalSource};
use super::invocation::Invocation;

use super::output::{Finish, Output};

use super::{
    ConfirmationPolicy, FenceRelease, Identity, InfrastructureAction, InfrastructureOptions,
    LockListing, MigrateRequest, MigrationDirection, MigrationMaintenance,
    MigrationPhysicalIdentities, MigrationScope, SeparateState, SourceUpgrade, StateAction,
    UnlockScope,
};
use crate::cli::{
    CliError, EXIT_CANCELLED, EXIT_CLI, EXIT_EVAL, EXIT_INFRASTRUCTURE, EXIT_INTERRUPTED,
    EXIT_LOCKED, EXIT_OK, LockStatus, OutputFormat,
};

/// Recovery that overwrites a stored record that changed (`--force`).
fn overwrite_changed() -> RecoverOverrides {
    RecoverOverrides {
        changed_record: ChangedRecord::Overwrite,
        ..RecoverOverrides::default()
    }
}

const MODULE: &str = "module: \"example.com/infrastructure\"\nlanguage: version: \"v0.14.1\"\n";

const INFRASTRUCTURE: &str = "infrastructure: {\n\
     \tstate: turso: url: \"http://127.0.0.1:8080\"\n\
     \tproviders: random: {source: \"hashicorp/random\", version: \"3.7.2\"}\n\
     \tresources: pet: {type: \"random_pet\", configuration: length: 2}\n\
     }\n";

#[test]
fn state_only_actions_resolve_no_project_variables() {
    let environment = HashMap::from([
        (
            "TURSO_AUTH_TOKEN".to_string(),
            EnvValue::String("backend-token".to_string()),
        ),
        (
            "AWS_PROFILE".to_string(),
            EnvValue::String("platform-dev".to_string()),
        ),
    ]);
    // The state token comes from `infrastructure.state`, never from the
    // project's variables.
    let state_environment = super::resolve::environment_variables_for_action(
        &InfrastructureAction::State(StateAction::List),
        &environment,
    );
    assert!(state_environment.is_empty(), "{state_environment:?}");

    let provider_environment =
        super::resolve::environment_variables_for_action(&InfrastructureAction::Plan, &environment);
    assert_eq!(provider_environment, environment);
}

/// A D1 state block with the given database and token.
fn d1_infrastructure(database_id: &str, token: &serde_json::Value) -> Infrastructure {
    serde_json::from_value(serde_json::json!({"state": {"d1": {
        "accountId": "0123456789abcdef0123456789abcdef",
        "databaseId": database_id,
        "token": token,
    }}}))
    .unwrap()
}

/// The scope tests connect a store for.
fn store_scope() -> StoreScope<'static> {
    static INSTANCE: std::sync::LazyLock<ProjectInstance> =
        std::sync::LazyLock::new(|| ProjectInstance::try_new("app", "cuenv").unwrap());
    static TENANT: std::sync::LazyLock<TenantKey> = std::sync::LazyLock::new(|| {
        TenantKey::try_new("example.com/infrastructure", "app").unwrap()
    });
    StoreScope {
        instance: &INSTANCE,
        tenant: &TENANT,
    }
}

#[tokio::test]
async fn d1_state_is_validated_before_any_secret_and_needs_its_token() {
    let unset =
        serde_json::json!({"cuenvPassthrough": true, "name": "CUENV_TEST_D1_TOKEN_NEVER_SET"});
    let infrastructure = d1_infrastructure("0b2c3d4e-5f60-4718-8293-a4b5c6d7e8f9", &unset);
    super::run::validate_state_url(&infrastructure).unwrap();
    let invalid = super::run::validate_state_url(&d1_infrastructure("my-database", &unset))
        .unwrap_err()
        .to_string();
    assert!(invalid.contains("D1 database identifier"), "{invalid}");

    // Unlike Turso (a local `sqld` may need none), D1 refuses to connect
    // without a token; a passthrough to an unset variable names it.
    let credential = super::resolve::resolve_state_token(
        InfrastructurePolicyAction::StateList,
        &infrastructure.state,
    )
    .await
    .unwrap();
    let Err(missing) = super::dispatch::connect(&infrastructure.state, credential, &store_scope())
    else {
        panic!("connected to D1 without a token");
    };
    let missing = missing.to_string();
    assert!(
        missing.contains(
            "`infrastructure.state.d1.token` reads CUENV_TEST_D1_TOKEN_NEVER_SET, which is not set"
        ),
        "{missing}"
    );
}

#[tokio::test]
async fn a_state_token_is_resolved_like_an_environment_variable() {
    let infrastructure = d1_infrastructure(
        "0b2c3d4e-5f60-4718-8293-a4b5c6d7e8f9",
        &serde_json::json!(["resolved-", "d1-token"]),
    );
    let credential = super::resolve::resolve_state_token(
        InfrastructurePolicyAction::StateList,
        &infrastructure.state,
    )
    .await
    .unwrap();
    assert_eq!(
        credential.values[0].value.as_deref(),
        Some("resolved-d1-token")
    );
    let store =
        super::dispatch::connect(&infrastructure.state, credential, &store_scope()).unwrap();
    assert!(store.recovery_identity().is_some());

    // Turso without a token connects (with a warning) for a local `sqld`.
    let turso: Infrastructure = serde_json::from_value(serde_json::json!({
        "state": {"turso": {"url": "http://127.0.0.1:8080"}},
    }))
    .unwrap();
    let credential =
        super::resolve::resolve_state_token(InfrastructurePolicyAction::StateList, &turso.state)
            .await
            .unwrap();
    assert_eq!(credential.values[0].value, None);
    assert!(
        credential.values[0]
            .absence
            .contains("`infrastructure.state.turso.token`"),
        "{}",
        credential.values[0].absence
    );
    super::dispatch::connect(&turso.state, credential, &store_scope()).unwrap();
}

#[tokio::test]
async fn s3_state_is_validated_first_and_needs_both_keys() {
    let s3 = |extra: serde_json::Value| -> Infrastructure {
        let mut state = serde_json::json!({
            "bucket": "acme-state",
            "region": "auto",
            "endpoint": "https://0123456789abcdef0123456789abcdef.r2.cloudflarestorage.com",
            "accessKeyId": "access-key-id",
            "secretAccessKey": {"cuenvPassthrough": true, "name": "CUENV_TEST_S3_SECRET_NEVER_SET"},
        });
        state
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        serde_json::from_value(serde_json::json!({"state": {"s3": state}})).unwrap()
    };
    let infrastructure = s3(serde_json::json!({}));
    super::run::validate_state_url(&infrastructure).unwrap();
    for (extra, expected) in [
        (
            serde_json::json!({"endpoint": "http://minio.internal:9000"}),
            "loopback",
        ),
        (
            serde_json::json!({"bucket": "a.b", "addressing": "virtual-hosted"}),
            "path addressing",
        ),
        (
            serde_json::json!({"minWriteInterval": "1 second"}),
            "minWriteInterval",
        ),
        (serde_json::json!({"root": "Upper"}), "root"),
    ] {
        let error = super::run::validate_state_url(&s3(extra.clone()))
            .unwrap_err()
            .to_string();
        assert!(error.contains(expected), "{extra}: {error}");
    }

    let credential = super::resolve::resolve_state_token(
        InfrastructurePolicyAction::StateList,
        &infrastructure.state,
    )
    .await
    .unwrap();
    let Err(missing) = super::dispatch::connect(&infrastructure.state, credential, &store_scope())
    else {
        panic!("connected to S3 without a secret access key");
    };
    let missing = missing.to_string();
    assert!(
        missing.contains(
            "`infrastructure.state.s3.secretAccessKey` reads CUENV_TEST_S3_SECRET_NEVER_SET"
        ),
        "{missing}"
    );

    let complete =
        s3(serde_json::json!({"secretAccessKey": "secret", "minWriteInterval": "250ms"}));
    let credential =
        super::resolve::resolve_state_token(InfrastructurePolicyAction::StateList, &complete.state)
            .await
            .unwrap();
    let store = super::dispatch::connect(&complete.state, credential, &store_scope()).unwrap();
    assert!(store.recovery_identity().is_some());
    assert_eq!(
        store.location(&store_scope().tenant.clone()).as_deref(),
        Some("s3://acme-state/example.com/infrastructure/_cuenv/app/_default/state.json")
    );
    assert!(store.object_features().is_some());
}

#[test]
fn import_uses_the_provider_configuration_and_import_policy() {
    let action = InfrastructureAction::Import {
        address: "cloudflare_record.www".to_string(),
        identifier: "provider-secret-id".to_string(),
        identity: Identity::Detect,
    };
    assert_eq!(action.policy_name(), InfrastructurePolicyAction::Import);
    assert!(action.uses_provider_environment());
    assert_eq!(action.name_check(), NameCheck::WholeModule);
    assert_eq!(action.needs(), Needs::Configuration);
    assert_eq!(action.confirmation(), ConfirmationPolicy::AssumeYes);
    assert_eq!(action.trace_name(), "import");
}

fn write(root: &Path, relative: &str, contents: &str) {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
}

fn module_directory() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("cuenv-infrastructure-")
        .tempdir()
        .unwrap()
}

/// Write the module and the target project `app` (package `cuenv`) into
/// `root`, at `project` relative to it.
fn write_target(root: &Path, project: &str) {
    write(root, "cue.mod/module.cue", MODULE);
    write(
        root,
        &format!("{project}/env.cue"),
        &format!("package cuenv\n\nname: \"app\"\n{INFRASTRUCTURE}"),
    );
}

/// A module with the target project `app` in `app/` (package `cuenv`).
fn module_with_target() -> tempfile::TempDir {
    let directory = module_directory();
    write_target(directory.path(), "app");
    directory
}

fn evaluate_at(project: &Path, name_check: NameCheck) -> Result<evaluation::Target, CliError> {
    evaluate_at_environment(project, name_check, None)
}

fn evaluate_at_environment(
    project: &Path,
    name_check: NameCheck,
    environment: Option<&str>,
) -> Result<evaluation::Target, CliError> {
    evaluation::evaluate(TargetRequest {
        path: project.to_str().unwrap(),
        package: "cuenv",
        name_check,
        needs: Needs::Configuration,
        environment,
        diagnostics: CueDiagnostics::default(),
    })
}

fn evaluate(root: &Path, name_check: NameCheck) -> Result<evaluation::Target, CliError> {
    evaluate_at(&root.join("app"), name_check)
}

#[test]
fn a_unique_project_evaluates() {
    let module = module_with_target();
    write(
        module.path(),
        "other/env.cue",
        "package cuenv\n\nname: \"other\"\n",
    );
    let target = evaluate(module.path(), NameCheck::WholeModule).unwrap();
    assert_eq!(
        target.tenant,
        TenantKey::try_new("example.com/infrastructure", "app").unwrap()
    );
    assert_eq!(target.instance.as_str(), "app:cuenv");
    assert_eq!(target.infrastructure.resources.len(), 1);
    assert_eq!(target.environment, None);
}

#[test]
fn contexts_survive_freezing_the_configuration() {
    let module = module_directory();
    write(module.path(), "cue.mod/module.cue", MODULE);
    write(
        module.path(),
        "app/env.cue",
        &format!(
            "package cuenv\n\nname: \"app\"\ncontexts: {{\n  plan: infrastructure: \"plan\"\n  apply: infrastructure: \"apply|import\"\n}}\n{INFRASTRUCTURE}"
        ),
    );
    let target = evaluate(module.path(), NameCheck::WholeModule).unwrap();
    assert_eq!(
        serde_json::to_value(&target.contexts).unwrap(),
        serde_json::json!({
            "plan": {"infrastructure": "plan"},
            "apply": {"infrastructure": "apply|import"},
        })
    );
}

#[test]
fn named_environment_selects_only_its_complete_configuration_and_overlay() {
    let module = module_directory();
    write(module.path(), "cue.mod/module.cue", MODULE);
    write(
        module.path(),
        "app/env.cue",
        r#"package cuenv
name: "app"
env: {
  BASE: "base"
  environment: {
    dev: {BASE: "development", ONLY: "dev"}
    prod: {UNUSED: _}
  }
}

infrastructure: {
  state: turso: url: "http://127.0.0.1:8080"
  providers: legacy: {source: "hashicorp/legacy", version: "1.0.0"}
  resources: old: {type: "legacy_old"}
  environments: {
    dev: {
      providers: random: {source: "hashicorp/random", version: "3.7.2"}
      resources: pet: {type: "random_pet", configuration: length: 2}
    }
    prod: {
      providers: random: {source: "hashicorp/random", version: "3.7.2"}
    }
  }
}
"#,
    );
    let target = evaluate_at_environment(
        &module.path().join("app"),
        NameCheck::TargetOnly,
        Some("dev"),
    )
    .unwrap();
    assert_eq!(target.environment.as_deref(), Some("dev"));
    assert_eq!(target.infrastructure.providers.len(), 1);
    assert!(target.infrastructure.providers.contains_key("random"));
    assert!(target.infrastructure.resources.contains_key("pet"));
    assert!(!target.infrastructure.resources.contains_key("old"));
    assert!(target.infrastructure.environments.is_empty());
    assert_eq!(
        target
            .project_environment
            .as_ref()
            .unwrap()
            .for_environment("dev")["BASE"]
            .to_string_value(),
        "development"
    );
    assert!(
        !target
            .project_environment
            .as_ref()
            .unwrap()
            .environment
            .as_ref()
            .unwrap()
            .contains_key("prod")
    );
    assert_eq!(
        target.tenant,
        TenantKey::with_environment("example.com/infrastructure", "app", "dev").unwrap()
    );
}

#[tokio::test]
async fn provider_configuration_preflight_runs_before_secret_resolution_and_state_access() {
    let module = module_directory();
    write(module.path(), "cue.mod/module.cue", MODULE);
    write(
        module.path(),
        "app/env.cue",
        r#"package cuenv
name: "app"
env: {
  SECRET_TOKEN: {resolver: "exec", command: "cuenv-secret-resolver-must-not-run"}
}
infrastructure: {
  state: turso: url: "http://127.0.0.1:1"
  providers: random: {source: "hashicorp/random", version: "~> 3.7"}
  resources: pet: {type: "random_pet", configuration: length: 2}
}
"#,
    );

    let harness = Harness::new(OutputFormat::Text, Script::Line(""));
    let options = InfrastructureOptions {
        path: module.path().join("app").to_string_lossy().into_owned(),
        package: "cuenv".into(),
        environment: None,
        action: InfrastructureAction::Plan,
        output: OutputFormat::Text,
        diagnostics: CueDiagnostics::default(),
    };
    let error = super::run::run(&options, &harness.output, &harness.interrupts)
        .await
        .unwrap_err();

    assert!(
        error.to_string().contains("invalid provider version"),
        "expected provider configuration error before secret resolution or backend access, got: {error}"
    );
}

#[test]
fn named_environment_match_is_case_sensitive_and_missing_name_fails_closed() {
    let module = module_directory();
    write(module.path(), "cue.mod/module.cue", MODULE);
    write(
        module.path(),
        "app/env.cue",
        r#"package cuenv
name: "app"
infrastructure: {
  state: turso: url: "http://127.0.0.1:8080"
  environments: Dev: {
    providers: random: {source: "hashicorp/random", version: "3.7.2"}
  }
}
"#,
    );
    let project = module.path().join("app");
    assert!(evaluate_at_environment(&project, NameCheck::TargetOnly, Some("Dev")).is_ok());
    let error = evaluate_at_environment(&project, NameCheck::TargetOnly, Some("dev")).unwrap_err();
    assert_eq!(crate::cli::exit_code_for(&error), EXIT_CLI);
    assert!(
        error
            .to_string()
            .contains("no infrastructure environment named 'dev'"),
        "{error}"
    );
}

#[test]
fn no_selector_keeps_legacy_configuration_without_deserializing_named_entries() {
    let module = module_directory();
    write(module.path(), "cue.mod/module.cue", MODULE);
    write(
        module.path(),
        "app/env.cue",
        r#"package cuenv
name: "app"
infrastructure: {
  state: turso: url: "http://127.0.0.1:8080"
  providers: random: {source: "hashicorp/random", version: "3.7.2"}
  resources: pet: {type: "random_pet", configuration: length: 2}
  environments: prod: {
    providers: random: {source: "hashicorp/random", version: "3.7.2"}
  }
}
"#,
    );
    let target = evaluate(module.path(), NameCheck::TargetOnly).unwrap();
    assert_eq!(target.environment, None);
    assert!(target.infrastructure.providers.contains_key("random"));
    assert!(target.infrastructure.resources.contains_key("pet"));
    assert!(target.infrastructure.environments.is_empty());
    assert_eq!(
        target.tenant,
        TenantKey::try_new("example.com/infrastructure", "app").unwrap()
    );
}

#[test]
fn selected_named_environment_must_be_concrete() {
    let module = module_directory();
    write(module.path(), "cue.mod/module.cue", MODULE);
    write(
        module.path(),
        "app/env.cue",
        r#"package cuenv
name: "app"
infrastructure: {
  state: turso: url: "http://127.0.0.1:8080"
  environments: dev: {
    providers: random: {source: "hashicorp/random", version: _}
  }
}
"#,
    );
    let error = evaluate_at_environment(
        &module.path().join("app"),
        NameCheck::TargetOnly,
        Some("dev"),
    )
    .unwrap_err();
    assert_eq!(crate::cli::exit_code_for(&error), EXIT_EVAL, "{error}");
}

#[test]
fn an_unselected_environment_must_be_concrete_too() {
    // Plain `cue export` must accept the project, so every environment is
    // complete whichever one a run selects.
    let module = module_directory();
    write(module.path(), "cue.mod/module.cue", MODULE);
    write(
        module.path(),
        "app/env.cue",
        r#"package cuenv
name: "app"
infrastructure: {
  state: turso: url: "http://127.0.0.1:8080"
  providers: random: {source: "hashicorp/random", version: "3.7.2"}
  environments: prod: providers: random: {source: "hashicorp/random", version: _}
}
"#,
    );
    let error = evaluate(module.path(), NameCheck::TargetOnly).unwrap_err();
    assert_eq!(crate::cli::exit_code_for(&error), EXIT_EVAL, "{error}");
}

#[test]
fn selected_top_level_must_be_concrete_without_exposing_values() {
    let module = module_directory();
    write(module.path(), "cue.mod/module.cue", MODULE);
    write(
        module.path(),
        "app/env.cue",
        r#"package cuenv
name: "app"
infrastructure: {
  state: turso: url: "http://127.0.0.1:8080"
  providers: random: {
    source: "hashicorp/random"
    version: _
    configuration: token: "synthetic-sensitive-value"
  }
}
"#,
    );
    let error = evaluate(module.path(), NameCheck::TargetOnly).unwrap_err();
    assert_eq!(crate::cli::exit_code_for(&error), EXIT_EVAL, "{error}");
    assert!(!error.to_string().contains("synthetic-sensitive-value"));
}

#[test]
fn selected_projection_rejects_unknown_infrastructure_fields() {
    let module = module_directory();
    write(module.path(), "cue.mod/module.cue", MODULE);
    write(
        module.path(),
        "app/env.cue",
        r#"package cuenv
name: "app"
infrastructure: {
  state: turso: url: "http://127.0.0.1:8080"
  resource: typo: {type: "random_pet"}
  environments: {
    dev: {providers: random: {source: "hashicorp/random", version: "3.7.2"}}
    prod: {providers: random: {source: "hashicorp/random", version: "3.7.2"}}
  }
}
"#,
    );
    let error = evaluate_at_environment(
        &module.path().join("app"),
        NameCheck::TargetOnly,
        Some("dev"),
    )
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("invalid `infrastructure` configuration"),
        "{error}"
    );
    assert!(!error.to_string().contains("resource`"));
    let error = evaluate(module.path(), NameCheck::TargetOnly).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("invalid `infrastructure` configuration"),
        "{error}"
    );
    assert!(!error.to_string().contains("resource`"));
}

#[test]
fn a_duplicate_name_in_another_package_is_refused() {
    let module = module_with_target();
    write(
        module.path(),
        "elsewhere/project.cue",
        &format!("package deployment\n\nname: \"app\"\n{INFRASTRUCTURE}"),
    );
    let error = evaluate(module.path(), NameCheck::WholeModule).unwrap_err();
    assert_eq!(crate::cli::exit_code_for(&error), EXIT_CLI);
    assert!(
        error.to_string().contains("elsewhere:deployment"),
        "{error}"
    );
}

#[test]
fn a_same_named_instance_without_infrastructure_shares_no_state() {
    let module = module_with_target();
    write(
        module.path(),
        "elsewhere/project.cue",
        "package deployment\n\nname: \"app\"\n",
    );
    assert!(evaluate(module.path(), NameCheck::WholeModule).is_ok());
}

#[test]
fn a_project_without_infrastructure_is_named_as_such() {
    let directory = module_directory();
    let root = directory.path();
    write(root, "cue.mod/module.cue", MODULE);
    write(root, "app/env.cue", "package cuenv\n\nname: \"app\"\n");
    let error = evaluate(root, NameCheck::TargetOnly).unwrap_err();
    assert_eq!(crate::cli::exit_code_for(&error), EXIT_CLI);
    assert!(
        error
            .to_string()
            .contains("project 'app' has no `infrastructure` block"),
        "{error}"
    );
}

#[test]
fn a_child_directory_inheriting_the_project_is_a_duplicate() {
    let module = module_with_target();
    write(module.path(), "app/child/env.cue", "package cuenv\n");
    let error = evaluate(module.path(), NameCheck::WholeModule).unwrap_err();
    assert!(error.to_string().contains("app/child:cuenv"), "{error}");
    // The child cannot set a name of its own in the same package; the help
    // must not suggest it.
    let help = error.help().unwrap();
    assert!(help.contains("different CUE package"), "{help}");
}

/// The project infrastructure with S3 state.
const S3_INFRASTRUCTURE: &str = "infrastructure: {\n\
     \tstate: s3: {bucket: \"state\", region: \"us-east-1\", endpoint: \"http://127.0.0.1:9000\", accessKeyId: \"a\", secretAccessKey: \"b\"}\n\
     \tproviders: random: {source: \"hashicorp/random\", version: \"3.7.2\"}\n\
     \tresources: pet: {type: \"random_pet\", configuration: length: 2}\n\
     }\n";

/// A module whose target project `app` keeps its state in S3.
fn module_with_s3_target() -> tempfile::TempDir {
    let directory = module_directory();
    write(directory.path(), "cue.mod/module.cue", MODULE);
    write(
        directory.path(),
        "app/env.cue",
        &format!("package cuenv\n\nname: \"app\"\n{S3_INFRASTRUCTURE}"),
    );
    directory
}

#[test]
fn project_names_are_unique_in_the_package_without_regard_to_case() {
    for module in [module_with_target(), module_with_s3_target()] {
        // Any project, with or without infrastructure.
        write(
            module.path(),
            "other/env.cue",
            "package cuenv\n\nname: \"App\"\n",
        );
        let error = evaluate(module.path(), NameCheck::WholeModule).unwrap_err();
        assert_eq!(crate::cli::exit_code_for(&error), EXIT_CLI, "{error:?}");
        let message = error.to_string();
        assert!(message.contains("must be unique"), "{message}");
        assert!(message.contains("'app', 'other'"), "{message}");
    }
}

#[test]
fn s3_state_scopes_projects_to_the_evaluated_package() {
    let module = module_with_s3_target();
    // Another package is not a project of this one, even with the same
    // name and an infrastructure block: its state has its own key.
    write(
        module.path(),
        "elsewhere/project.cue",
        &format!("package deployment\n\nname: \"app\"\n{S3_INFRASTRUCTURE}"),
    );
    // A child directory inheriting the project's name is the same project.
    write(module.path(), "app/child/env.cue", "package cuenv\n");
    let target = evaluate(module.path(), NameCheck::WholeModule).unwrap();
    assert_eq!(target.instance.as_str(), "app:cuenv");
}

#[test]
fn repairs_refuse_a_project_copy_the_loader_skips() {
    let directory = module_directory();
    write_target(directory.path(), "app");
    write_target(directory.path(), "_old/app");
    let copy = directory.path().join("_old/app");
    let error = evaluate_at(&copy, NameCheck::TargetNotSkipped).unwrap_err();
    assert!(error.to_string().contains("copy of the project"), "{error}");
    assert!(error.help().unwrap().contains("'_old' starts with '_'"));
    assert!(evaluate_at(&copy, NameCheck::TargetOnly).is_ok());
    assert!(evaluate(directory.path(), NameCheck::TargetNotSkipped).is_ok());
}

#[test]
fn an_instance_that_fails_to_evaluate_fails_closed() {
    let module = module_with_target();
    write(
        module.path(),
        "broken/env.cue",
        "package cuenv\n\nname: \"broken\"\nvalue: missingReference\n",
    );
    let error = evaluate(module.path(), NameCheck::WholeModule).unwrap_err();
    assert_eq!(crate::cli::exit_code_for(&error), EXIT_EVAL);
    let message = error.to_string();
    assert!(
        message.contains("these CUE instances could not be evaluated: broken (package cuenv)"),
        "{message}"
    );
    assert!(!message.contains("broken:cuenv"), "{message}");
    assert!(!message.contains("missingReference"), "{message}");
    assert!(!message.contains("CUE parsing failed"), "{message}");
    assert!(!message.contains("instanceFailures"), "{message}");
}

#[test]
fn a_project_the_loader_skips_fails_closed_and_says_why() {
    let directory = module_directory();
    write_target(directory.path(), "deploy/_staging/app");
    write(
        directory.path(),
        "other/env.cue",
        "package cuenv\n\nname: \"other\"\n",
    );
    let project = directory.path().join("deploy/_staging/app");

    let error = evaluate_at(&project, NameCheck::WholeModule).unwrap_err();
    assert_eq!(crate::cli::exit_code_for(&error), EXIT_CLI, "{error:?}");
    assert!(
        error
            .to_string()
            .contains("does not include this project's instance deploy/_staging/app:cuenv"),
        "{error}"
    );
    let help = error.help().unwrap();
    assert!(help.contains("'deploy/_staging' starts with '_'"), "{help}");
    assert!(!help.contains("listed above"), "{help}");

    // Inspecting and repairing state still works from there.
    assert!(evaluate_at(&project, NameCheck::TargetOnly).is_ok());
}

#[test]
fn a_skipped_project_that_is_the_only_instance_says_why() {
    let directory = module_directory();
    write_target(directory.path(), ".hidden/app");
    let error = evaluate_at(
        &directory.path().join(".hidden/app"),
        NameCheck::WholeModule,
    )
    .unwrap_err();
    let help = error.help().unwrap();
    assert!(help.contains("'.hidden' starts with '.'"), "{help}");
    assert!(!help.contains("listed above"), "{help}");
}

#[test]
fn a_module_root_named_with_a_dot_is_checked() {
    let directory = tempfile::Builder::new()
        .prefix(".cuenv-infrastructure-")
        .tempdir()
        .unwrap();
    write_target(directory.path(), "app");
    assert!(evaluate(directory.path(), NameCheck::WholeModule).is_ok());
}

#[test]
fn a_broken_sibling_does_not_block_state_commands() {
    let module = module_with_target();
    write(
        module.path(),
        "broken/env.cue",
        "package cuenv\n\nname: \"app\"\nvalue: missingReference\n",
    );
    assert!(evaluate(module.path(), NameCheck::TargetOnly).is_ok());
}

#[test]
fn the_infrastructure_block_must_be_concrete_only_for_this_command() {
    let directory = module_directory();
    let root = directory.path();
    write(root, "cue.mod/module.cue", MODULE);
    write(
        root,
        "app/env.cue",
        "package cuenv\n\nname: \"app\"\ninfrastructure: {\n\
         \tstate: turso: url: \"http://127.0.0.1:8080\"\n\
         \tresources: pet: {type: \"random_pet\", configuration: length: int}\n\
         }\n",
    );
    let error = evaluate(root, NameCheck::TargetOnly).unwrap_err();
    assert!(error.to_string().contains("infrastructure"), "{error}");

    // Other commands evaluate the same instance without the requirement.
    let executor = crate::commands::CommandExecutor::new("cuenv".to_string());
    assert!(executor.module(&root.join("app")).is_ok());
}

// ---------------------------------------------------------------------
// Commands against a store, with injected signals and answers.
// ---------------------------------------------------------------------

impl SignalSource for mpsc::UnboundedReceiver<()> {
    async fn next(&mut self) -> bool {
        self.recv().await.is_some()
    }
}

/// A memory store counting migrations and lock acquisitions.
#[derive(Debug, Default)]
struct CountingStore {
    inner: MemoryStateStore,
    migrations: AtomicUsize,
    acquisitions: AtomicUsize,
    fail_unlock: AtomicBool,
    fail_dev_addresses: AtomicBool,
    fail_dev_lock: AtomicBool,
}

#[async_trait]
impl StateStore for CountingStore {
    fn legacy_migration_source(&self) -> Option<LegacyMigrationSource> {
        self.inner.legacy_migration_source()
    }

    async fn read_legacy_migration_snapshot(
        &self,
        access: &LegacyMigrationAccess<'_>,
    ) -> cuenv_infrastructure::Result<LegacyMigrationSnapshotRead> {
        self.inner.read_legacy_migration_snapshot(access).await
    }

    async fn check_legacy_migration_copy(
        &self,
        request: &LegacyMigrationCopy<'_>,
    ) -> cuenv_infrastructure::Result<MigrationMutation> {
        self.inner.check_legacy_migration_copy(request).await
    }

    async fn replace_legacy_migration_record(
        &self,
        request: &LegacyMigrationRecordRequest<'_>,
    ) -> cuenv_infrastructure::Result<MigrationMutation> {
        self.inner.replace_legacy_migration_record(request).await
    }

    async fn delete_legacy_migration_record(
        &self,
        request: &LegacyMigrationDeleteRequest<'_>,
    ) -> cuenv_infrastructure::Result<MigrationMutation> {
        self.inner.delete_legacy_migration_record(request).await
    }

    async fn set_legacy_migration_writer(
        &self,
        request: &LegacyMigrationWriterRequest<'_>,
    ) -> cuenv_infrastructure::Result<MigrationMutation> {
        self.inner.set_legacy_migration_writer(request).await
    }

    async fn migrate(&self) -> cuenv_infrastructure::Result<()> {
        self.migrations.fetch_add(1, Ordering::SeqCst);
        self.inner.migrate().await
    }

    async fn list(&self, tenant: &TenantKey) -> cuenv_infrastructure::Result<Vec<ManagedResource>> {
        self.inner.list(tenant).await
    }

    async fn put(
        &self,
        tenant: &TenantKey,
        lock: &StateLock,
        resource: &ManagedResource,
    ) -> cuenv_infrastructure::Result<()> {
        self.inner.put(tenant, lock, resource).await
    }

    async fn put_if_unchanged(
        &self,
        tenant: &TenantKey,
        lock: &StateLock,
        put: &ConditionalPut<'_>,
    ) -> cuenv_infrastructure::Result<()> {
        self.inner.put_if_unchanged(tenant, lock, put).await
    }

    async fn delete(
        &self,
        tenant: &TenantKey,
        lock: &StateLock,
        address: &ResourceAddress,
    ) -> cuenv_infrastructure::Result<()> {
        self.inner.delete(tenant, lock, address).await
    }

    async fn acquire_lock(
        &self,
        tenant: &TenantKey,
        request: &LockRequest<'_>,
    ) -> cuenv_infrastructure::Result<StateLock> {
        self.acquisitions.fetch_add(1, Ordering::SeqCst);
        self.inner.acquire_lock(tenant, request).await
    }

    async fn unlock(
        &self,
        tenant: &TenantKey,
        lock: &StateLock,
    ) -> cuenv_infrastructure::Result<bool> {
        if self.fail_unlock.load(Ordering::SeqCst) {
            return Err(InfrastructureError::state("source unlock unavailable"));
        }
        self.inner.unlock(tenant, lock).await
    }

    async fn current_lock(
        &self,
        tenant: &TenantKey,
    ) -> cuenv_infrastructure::Result<Option<LockInformation>> {
        if tenant.environment() == Some("dev") && self.fail_dev_lock.load(Ordering::SeqCst) {
            return Err(InfrastructureError::state("sibling lock unavailable"));
        }
        self.inner.current_lock(tenant).await
    }

    async fn force_unlock(
        &self,
        tenant: &TenantKey,
        lock_identifier: &str,
    ) -> cuenv_infrastructure::Result<bool> {
        self.inner.force_unlock(tenant, lock_identifier).await
    }

    async fn locks(&self) -> cuenv_infrastructure::Result<Vec<cuenv_infrastructure::TenantLock>> {
        self.inner.locks().await
    }

    async fn addresses(
        &self,
        tenant: &TenantKey,
    ) -> cuenv_infrastructure::Result<Vec<ResourceAddress>> {
        if tenant.environment() == Some("dev") && self.fail_dev_addresses.load(Ordering::SeqCst) {
            return Err(InfrastructureError::state("sibling state unavailable"));
        }
        self.inner.addresses(tenant).await
    }

    async fn last_writer(
        &self,
        tenant: &TenantKey,
    ) -> cuenv_infrastructure::Result<Option<LastWriter>> {
        self.inner.last_writer(tenant).await
    }

    async fn environments(
        &self,
        module_path: &str,
        project: &str,
    ) -> cuenv_infrastructure::Result<Vec<Option<String>>> {
        self.inner.environments(module_path, project).await
    }
}

/// What the scripted prompt does when asked.
#[derive(Debug, Clone)]
enum Script {
    /// Answer with this line.
    Line(&'static str),
    /// Standard input ends.
    EndOfInput,
    /// An interrupt arrives while the prompt waits.
    Interrupt(mpsc::UnboundedSender<()>),
    /// Nobody answers; the prompt waits until it times out.
    Silent,
}

/// Answers from a script, recording the tenant's lock when asked.
struct ScriptedAnswers {
    script: Script,
    store: Arc<dyn StateStore>,
    tenant: TenantKey,
    locks_while_asked: Mutex<Vec<Option<LockInformation>>>,
}

impl ScriptedAnswers {
    /// The tenant's lock each time the prompt was shown.
    fn locks_while_asked(&self) -> Vec<Option<LockInformation>> {
        self.locks_while_asked.lock().unwrap().clone()
    }
}

impl Answers for ScriptedAnswers {
    fn is_interactive(&self) -> bool {
        true
    }

    fn timeout(&self) -> std::time::Duration {
        match self.script {
            Script::Silent => std::time::Duration::from_millis(50),
            _ => super::confirm::PROMPT_TIMEOUT,
        }
    }

    fn read(&self) -> AnswerFuture<'_> {
        Box::pin(async move {
            let lock = self.store.current_lock(&self.tenant).await.unwrap();
            self.locks_while_asked.lock().unwrap().push(lock);
            match &self.script {
                Script::Line(line) => Ok(Some((*line).to_string())),
                Script::EndOfInput => Ok(None),
                Script::Interrupt(signals) => {
                    signals.send(()).unwrap();
                    std::future::pending().await
                }
                Script::Silent => std::future::pending().await,
            }
        })
    }
}

/// Everything a command runs with, over a counting memory store.
struct Harness {
    counting: Arc<CountingStore>,
    store: Arc<dyn StateStore>,
    tenant: TenantKey,
    instance: ProjectInstance,
    siblings: Siblings,
    invocation: Invocation,
    output: Output,
    interrupts: Interrupts,
    answers: ScriptedAnswers,
    directory: tempfile::TempDir,
    /// Kept so the signal source stays open.
    _signals: mpsc::UnboundedSender<()>,
}

impl Harness {
    fn new(format: OutputFormat, script: Script) -> Self {
        let counting = Arc::new(CountingStore::default());
        let store: Arc<dyn StateStore> = counting.clone();
        Self::over(format, script, (counting, store))
    }

    /// A harness over `store` instead of the counting memory store (whose
    /// counters then stay at zero).
    fn with_store(format: OutputFormat, script: Script, store: Arc<dyn StateStore>) -> Self {
        Self::over(format, script, (Arc::new(CountingStore::default()), store))
    }

    fn over(
        format: OutputFormat,
        script: Script,
        (counting, store): (Arc<CountingStore>, Arc<dyn StateStore>),
    ) -> Self {
        let tenant = TenantKey::try_new("example.com/infrastructure", "app").unwrap();
        let output = Output::new(format);
        let (signals, receiver) = mpsc::unbounded_channel();
        let interrupts = Interrupts::watch(receiver, &output, Invocation::default());
        let script = match script {
            // The harness's own source, so the interrupt reaches the watcher.
            Script::Interrupt(_) => Script::Interrupt(signals.clone()),
            other => other,
        };
        Self {
            counting,
            store: Arc::clone(&store),
            tenant: tenant.clone(),
            instance: ProjectInstance::try_new("app", "cuenv").unwrap(),
            siblings: Siblings {
                unselected_tenant: tenant.clone(),
                declared_environments: Vec::new(),
                selected: None,
                top_level: TopLevel::default(),
            },
            invocation: Invocation::default(),
            output,
            interrupts,
            answers: ScriptedAnswers {
                script,
                store,
                tenant,
                locks_while_asked: Mutex::new(Vec::new()),
            },
            directory: module_directory(),
            _signals: signals,
        }
    }

    fn context(&self) -> CommandContext<'_> {
        CommandContext {
            store: &self.store,
            tenant: &self.tenant,
            instance: &self.instance,
            siblings: &self.siblings,
            invocation: &self.invocation,
            output: &self.output,
            interrupts: &self.interrupts,
            answers: &self.answers,
        }
    }

    /// Engine inputs for an `infrastructure` block without providers or
    /// resources, saving unrecorded changes in the harness's directory.
    fn inputs(&self) -> EngineInputs {
        EngineInputs {
            configuration_evaluator: None,
            locked_providers: std::collections::BTreeMap::new(),
            infrastructure: serde_json::from_value(serde_json::json!({
                "state": {"turso": {"url": "http://127.0.0.1:1"}}
            }))
            .unwrap(),
            project_directory: self.directory.path().to_path_buf(),
            unrecorded_directory: Some(self.directory.path().join("unrecorded")),
            provider_environment_variables: std::collections::BTreeMap::default(),
            withheld_environment_variables: Vec::new(),
            secrets: super::resolve::configuration_secrets(&InfrastructureAction::Plan),
        }
    }

    async fn run(&self, action: InfrastructureAction) -> Result<(), CliError> {
        super::dispatch::dispatch(&action, &self.context(), self.inputs()).await
    }

    fn migrations(&self) -> usize {
        self.counting.migrations.load(Ordering::SeqCst)
    }

    fn acquisitions(&self) -> usize {
        self.counting.acquisitions.load(Ordering::SeqCst)
    }

    async fn current_lock(&self) -> Option<LockInformation> {
        self.store.current_lock(&self.tenant).await.unwrap()
    }

    /// The JSON result the command left for the end of the run.
    fn result(&self) -> serde_json::Value {
        match self.output.finish() {
            Finish::Report(Some(payload)) => payload,
            other => panic!("expected a result, got {other:?}"),
        }
    }

    /// Store records as another run would have left them, written from
    /// `writer` when one is given.
    async fn seed(&self, resources: &[&str], writer: Option<&ProjectInstance>) {
        let lock = StateLock::generate();
        self.store
            .acquire_lock(
                &self.tenant,
                &LockRequest {
                    lock: &lock,
                    holder: "seed",
                    instance: writer,
                },
            )
            .await
            .unwrap();
        for address in resources {
            self.store
                .put(&self.tenant, &lock, &managed(address))
                .await
                .unwrap();
        }
        self.store.unlock(&self.tenant, &lock).await.unwrap();
    }

    /// The instance that last wrote the tenant's state.
    async fn last_writer(&self) -> Option<ProjectInstance> {
        self.store
            .last_writer(&self.tenant)
            .await
            .unwrap()
            .map(|writer| writer.instance)
    }
}

fn managed(address: &str) -> ManagedResource {
    let (resource_type, name) = address.split_once('.').unwrap();
    ManagedResource {
        sensitive_attributes: Vec::new(),
        address: ResourceAddress::new(resource_type, name),
        provider: "random".to_string(),
        provider_source: "registry.terraform.io/hashicorp/random".to_string(),
        schema_version: 0,
        state: serde_json::json!({"id": "x"}),
        private: Vec::new(),
        dependencies: Vec::new(),
        tainted: false,
        identity: None,
        serial: 0,
        generation: uuid::Uuid::nil(),
    }
}

fn lock_of(error: &CliError) -> Option<&LockStatus> {
    match error {
        CliError::Infrastructure { lock, .. } => lock.as_ref(),
        _ => None,
    }
}

#[tokio::test]
async fn reads_never_create_or_upgrade_tables_and_take_no_lock() {
    let harness = Harness::new(OutputFormat::Json, Script::Line("yes"));
    for action in [
        InfrastructureAction::Plan,
        InfrastructureAction::State(StateAction::List),
        InfrastructureAction::Unlock {
            lock_identifier: None,
            scope: UnlockScope::default(),
            fence: FenceRelease::Refuse,
        },
        InfrastructureAction::State(StateAction::Recover {
            overrides: RecoverOverrides::default(),
        }),
    ] {
        harness.run(action.clone()).await.unwrap();
        assert_eq!(harness.migrations(), 0, "{action:?}");
        assert_eq!(harness.acquisitions(), 0, "{action:?}");
    }
    // The last result: nothing to recover, without a lock.
    assert_eq!(harness.result()["recovered"], serde_json::json!([]));

    // Naming a lock when none is held is an error (it matched nothing), and
    // still reads only.
    let error = harness
        .run(InfrastructureAction::Unlock {
            lock_identifier: Some("stale".to_string()),
            scope: UnlockScope::default(),
            fence: FenceRelease::Refuse,
        })
        .await
        .unwrap_err();
    assert_eq!(crate::cli::exit_code_for(&error), EXIT_CLI);
    assert_eq!(harness.migrations(), 0);
    assert_eq!(harness.acquisitions(), 0);
}

#[tokio::test]
async fn writes_upgrade_the_tables_first_and_release_the_lock() {
    let harness = Harness::new(OutputFormat::Json, Script::Line("yes"));
    harness
        .seed(&["random_pet.pet", "random_integer.port"], None)
        .await;
    let seeding = harness.acquisitions();
    harness
        .run(InfrastructureAction::State(StateAction::Remove {
            address: "random_pet.pet".to_string(),
        }))
        .await
        .unwrap();
    assert_eq!(harness.migrations(), 1);
    assert_eq!(harness.acquisitions(), seeding + 1);
    let remaining: Vec<String> = harness
        .store
        .list(&harness.tenant)
        .await
        .unwrap()
        .iter()
        .map(|resource| resource.address.to_string())
        .collect();
    assert_eq!(remaining, vec!["random_integer.port".to_string()]);
    assert!(harness.current_lock().await.is_none());

    let error = harness
        .run(InfrastructureAction::State(StateAction::Remove {
            address: "random_pet.missing".to_string(),
        }))
        .await
        .unwrap_err();
    assert_eq!(crate::cli::exit_code_for(&error), EXIT_CLI);
    assert!(error.to_string().contains("random_pet.missing"), "{error}");
    assert!(harness.current_lock().await.is_none());
}

#[tokio::test]
async fn apply_records_the_last_writer_under_its_lock() {
    let harness = Harness::new(OutputFormat::Json, Script::Line("yes"));
    harness
        .run(InfrastructureAction::Apply {
            confirmation: ConfirmationPolicy::AssumeYes,
            expected_plan: None,
            separate_state: SeparateState::Refuse,
            identity: Identity::Detect,
        })
        .await
        .unwrap();
    assert_eq!(harness.last_writer().await, Some(harness.instance.clone()));
    assert!(harness.current_lock().await.is_none());
    let result = harness.result();
    assert_eq!(result["operation"], "apply");
    assert!(result["applied"].is_null());
}

#[tokio::test]
async fn apply_requires_the_reviewed_plan_digest_it_was_given() {
    let harness = Harness::new(OutputFormat::Json, Script::Line("yes"));
    harness.run(InfrastructureAction::Plan).await.unwrap();
    let reviewed = harness.result()["reviewedPlanDigest"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(reviewed.starts_with("sha256:"), "{reviewed}");

    let other = format!("sha256:{}", "0".repeat(64));
    let error = harness
        .run(InfrastructureAction::Apply {
            confirmation: ConfirmationPolicy::AssumeYes,
            expected_plan: Some(other.clone()),
            separate_state: SeparateState::Refuse,
            identity: Identity::Detect,
        })
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains(&reviewed), "{error}");
    assert!(error.contains(&other), "{error}");
    assert!(error.contains("nothing was applied"), "{error}");
    assert!(harness.current_lock().await.is_none());

    let error = harness
        .run(InfrastructureAction::Apply {
            confirmation: ConfirmationPolicy::AssumeYes,
            expected_plan: Some("abc".to_string()),
            separate_state: SeparateState::Refuse,
            identity: Identity::Detect,
        })
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("64 lowercase hexadecimal"), "{error}");

    harness
        .run(InfrastructureAction::Apply {
            confirmation: ConfirmationPolicy::AssumeYes,
            expected_plan: Some(reviewed),
            separate_state: SeparateState::Refuse,
            identity: Identity::Detect,
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn nothing_to_apply_asks_nothing() {
    let harness = Harness::new(OutputFormat::Text, Script::Line("no"));
    harness
        .run(InfrastructureAction::Apply {
            confirmation: ConfirmationPolicy::Prompt,
            expected_plan: None,
            separate_state: SeparateState::Refuse,
            identity: Identity::Detect,
        })
        .await
        .unwrap();
    assert_eq!(
        harness.answers.locks_while_asked(),
        [] as [Option<cuenv_infrastructure::LockInformation>; 0]
    );
}

#[tokio::test]
async fn an_interrupted_no_work_apply_reports_failure_and_releases_the_lock() {
    use cuenv_infrastructure::{InfrastructureEngine, PlanMode};

    for mode in [PlanMode::Apply, PlanMode::Destroy] {
        let harness = Harness::new(OutputFormat::Json, Script::Line("yes"));
        let context = &harness.context();
        let mut engine =
            InfrastructureEngine::new(super::dispatch::engine_setup(context, harness.inputs()));
        let planning = &mut engine;
        let error = super::lock::under_lock(
            context,
            super::output::operation_name(mode),
            |lock| async move {
                let plan = planning.plan(mode).await.unwrap();
                assert!(!plan.has_work());
                // Request cancellation after planning, so this exercises the
                // no-work application path rather than lock or planning checks.
                context.interrupts.cancellation().stop();
                super::apply::apply_plan(super::apply::Application {
                    engine: planning,
                    plan: &plan,
                    lock: &lock,
                    mode,
                    output: context.output,
                    invocation: context.invocation,
                    interrupts: context.interrupts,
                })
                .await
            },
        )
        .await
        .unwrap_err();
        engine.shutdown().await;

        assert_eq!(
            crate::cli::exit_code_for(&error),
            EXIT_INTERRUPTED,
            "{mode:?}"
        );
        assert_eq!(
            crate::cli::error_code_for(&error),
            "infrastructure_interrupted"
        );
        assert!(lock_of(&error).unwrap().released);
        assert_eq!(harness.acquisitions(), 1);
        assert!(harness.current_lock().await.is_none());
        assert_eq!(
            harness.store.list(&harness.tenant).await.unwrap(),
            [] as [ManagedResource; 0]
        );
        assert_eq!(
            harness.answers.locks_while_asked(),
            [] as [Option<cuenv_infrastructure::LockInformation>; 0]
        );
        assert!(matches!(harness.output.finish(), Finish::Report(None)));
    }
}

#[tokio::test]
async fn a_moved_project_keeps_its_state_and_becomes_its_last_writer() {
    let harness = Harness::new(OutputFormat::Json, Script::Line("yes"));
    let other = ProjectInstance::try_new("_staging/app", "cuenv").unwrap();
    harness.seed(&[], Some(&other)).await;

    // Planning reads only: the last writer stays.
    harness.run(InfrastructureAction::Plan).await.unwrap();
    assert_eq!(harness.last_writer().await, Some(other.clone()));
    for action in [
        InfrastructureAction::Apply {
            confirmation: ConfirmationPolicy::AssumeYes,
            expected_plan: None,
            separate_state: SeparateState::Refuse,
            identity: Identity::Detect,
        },
        InfrastructureAction::Destroy {
            confirmation: ConfirmationPolicy::AssumeYes,
            identity: Identity::Detect,
        },
    ] {
        harness.run(action.clone()).await.unwrap();
        assert!(harness.current_lock().await.is_none(), "{action:?}");
        assert_eq!(
            harness.last_writer().await,
            Some(harness.instance.clone()),
            "{action:?}"
        );
    }
}

#[tokio::test]
async fn state_adopt_is_retired_and_changes_nothing() {
    let harness = Harness::new(OutputFormat::Json, Script::Line("yes"));
    let other = ProjectInstance::try_new("_staging/app", "cuenv").unwrap();
    harness.seed(&["random_pet.pet"], Some(&other)).await;
    let acquisitions = harness.acquisitions();
    harness
        .run(InfrastructureAction::State(StateAction::Adopt))
        .await
        .unwrap();
    let result = harness.result();
    assert_eq!(result["changed"], false);
    assert_eq!(harness.acquisitions(), acquisitions, "no lock is taken");
    assert_eq!(harness.last_writer().await, Some(other));
}

#[tokio::test]
async fn state_remove_and_recover_work_from_a_moved_directory() {
    for environment in [None, Some("Dev")] {
        let mut harness = Harness::new(OutputFormat::Json, Script::Line("yes"));
        if let Some(environment) = environment {
            harness.tenant =
                TenantKey::with_environment("example.com/infrastructure", "app", environment)
                    .unwrap();
        }
        let other = ProjectInstance::try_new("_staging/app", "cuenv").unwrap();
        harness
            .seed(&["random_pet.pet", "random_pet.cat"], Some(&other))
            .await;
        let before = harness.store.list(&harness.tenant).await.unwrap();
        let pet = before
            .iter()
            .find(|record| record.address.name == "pet")
            .unwrap();
        let mut saved = pet.clone();
        saved.state = serde_json::json!({"id": "recovered"});
        let unrecorded = UnrecordedStore::at(harness.directory.path().join("unrecorded"));
        unrecorded
            .save(
                &harness.tenant,
                &ConditionalPut {
                    resource: &saved,
                    expected: RecordVersion::of(Some(pet)),
                },
                None,
            )
            .unwrap();

        harness
            .run(InfrastructureAction::State(StateAction::Recover {
                overrides: RecoverOverrides::default(),
            }))
            .await
            .unwrap();
        let recorded = harness.store.list(&harness.tenant).await.unwrap();
        assert!(recorded.iter().any(|record| record.same_content(&saved)));
        assert_eq!(
            unrecorded.list(&harness.tenant).unwrap(),
            [] as [cuenv_infrastructure::UnrecordedRecord; 0]
        );
        assert_eq!(harness.last_writer().await, Some(harness.instance.clone()));

        harness
            .run(InfrastructureAction::State(StateAction::Remove {
                address: "random_pet.cat".to_string(),
            }))
            .await
            .unwrap();
        let remaining = harness.store.list(&harness.tenant).await.unwrap();
        assert_eq!(remaining.len(), 1);
        assert!(harness.current_lock().await.is_none());
    }
}

#[tokio::test]
async fn declining_the_prompt_cancels_with_exit_code_one_and_releases_the_lock() {
    for (script, reason) in [
        (Script::Line("no"), "not 'yes'"),
        (Script::EndOfInput, "ended without an answer"),
    ] {
        let harness = Harness::new(OutputFormat::Text, script);
        let context = harness.context();
        let error = super::lock::under_lock(&context, "apply", |_lock| async {
            super::confirm::confirm(cuenv_infrastructure::PlanMode::Apply, &context).await
        })
        .await
        .unwrap_err();
        assert_eq!(crate::cli::exit_code_for(&error), EXIT_CANCELLED);
        assert_eq!(crate::cli::exit_code_for(&error), 1);
        assert_eq!(
            crate::cli::error_code_for(&error),
            "infrastructure_cancelled"
        );
        assert!(error.to_string().contains(reason), "{error}");
        // The prompt was answered while the lock was held, and the lock is
        // released afterwards.
        let held = harness.answers.locks_while_asked()[0].clone().unwrap();
        assert!(
            held.holder.starts_with("cuenv infrastructure apply by "),
            "{}",
            held.holder
        );
        assert_eq!(
            lock_of(&error),
            Some(&LockStatus {
                identifier: held.identifier().unwrap().to_string(),
                released: true
            })
        );
        assert!(harness.current_lock().await.is_none());
    }
}

#[tokio::test]
async fn an_unanswered_prompt_expires_cancels_with_exit_code_one_and_releases_the_lock() {
    let harness = Harness::new(OutputFormat::Text, Script::Silent);
    let context = harness.context();
    let error = super::lock::under_lock(&context, "apply", |_lock| async {
        super::confirm::confirm(cuenv_infrastructure::PlanMode::Apply, &context).await
    })
    .await
    .unwrap_err();
    assert_eq!(crate::cli::exit_code_for(&error), EXIT_CANCELLED);
    assert_eq!(
        crate::cli::error_code_for(&error),
        "infrastructure_cancelled"
    );
    let message = error.to_string();
    assert!(message.contains("no answer within 50 ms"), "{message}");
    assert!(message.contains("nothing was applied"), "{message}");
    // The prompt was shown under the lock, which is released afterwards.
    assert!(harness.answers.locks_while_asked()[0].is_some());
    assert!(lock_of(&error).unwrap().released);
    assert!(harness.current_lock().await.is_none());
}

#[test]
fn the_prompt_timeout_reads_in_the_largest_exact_unit() {
    use std::time::Duration;
    let name = super::confirm::describe_duration;
    assert_eq!(name(super::confirm::PROMPT_TIMEOUT), "10 minutes");
    assert_eq!(name(Duration::from_secs(60)), "1 minute");
    assert_eq!(name(Duration::from_secs(90)), "90 seconds");
    assert_eq!(name(Duration::from_secs(1)), "1 second");
    assert_eq!(name(Duration::from_millis(50)), "50 ms");
}

#[tokio::test]
async fn confirming_the_prompt_proceeds_under_the_same_lock() {
    let harness = Harness::new(OutputFormat::Text, Script::Line("yes"));
    let context = harness.context();
    let lock = super::lock::under_lock(&context, "apply", |lock| async {
        super::confirm::confirm(cuenv_infrastructure::PlanMode::Apply, &context).await?;
        Ok(lock)
    })
    .await
    .unwrap();
    let held = harness.answers.locks_while_asked()[0].clone().unwrap();
    assert_eq!(held.identifier(), Some(lock.lock_identifier.as_str()));
    assert!(harness.current_lock().await.is_none());
}

#[tokio::test]
async fn an_interrupt_at_the_prompt_releases_the_lock() {
    let harness = Harness::new(
        OutputFormat::Text,
        Script::Interrupt(mpsc::unbounded_channel().0),
    );
    let context = harness.context();
    let error = super::lock::under_lock(&context, "destroy", |_lock| async {
        super::confirm::confirm(cuenv_infrastructure::PlanMode::Destroy, &context).await
    })
    .await
    .unwrap_err();
    assert_eq!(crate::cli::exit_code_for(&error), EXIT_INTERRUPTED);
    assert!(lock_of(&error).unwrap().released);
    assert!(harness.answers.locks_while_asked()[0].is_some());
    assert!(harness.current_lock().await.is_none());
}

#[tokio::test]
async fn state_recover_records_and_deletes_unrecorded_files() {
    let harness = Harness::new(OutputFormat::Json, Script::Line("yes"));
    let unrecorded = UnrecordedStore::at(harness.directory.path().join("unrecorded"));
    unrecorded
        .save(
            &harness.tenant,
            &ConditionalPut {
                resource: &managed("random_pet.pet"),
                expected: RecordVersion::Absent,
            },
            None,
        )
        .unwrap();

    harness
        .run(InfrastructureAction::State(StateAction::Recover {
            overrides: RecoverOverrides::default(),
        }))
        .await
        .unwrap();
    let recorded: Vec<String> = harness
        .store
        .list(&harness.tenant)
        .await
        .unwrap()
        .iter()
        .map(|resource| resource.address.to_string())
        .collect();
    assert_eq!(recorded, vec!["random_pet.pet".to_string()]);
    assert_eq!(
        unrecorded.list(&harness.tenant).unwrap(),
        [] as [cuenv_infrastructure::UnrecordedRecord; 0]
    );
    assert!(harness.current_lock().await.is_none());
    assert_eq!(
        harness.result()["recovered"],
        serde_json::json!(["random_pet.pet"])
    );
}

#[tokio::test]
async fn state_recover_refuses_to_overwrite_a_newer_record_unless_forced() {
    let harness = Harness::new(OutputFormat::Json, Script::Line("yes"));
    let unrecorded = UnrecordedStore::at(harness.directory.path().join("unrecorded"));
    unrecorded
        .save(
            &harness.tenant,
            &ConditionalPut {
                resource: &managed("random_pet.pet"),
                expected: RecordVersion::Absent,
            },
            None,
        )
        .unwrap();
    // Another run recorded the resource since the change was saved.
    let mut newer = managed("random_pet.pet");
    newer.state = serde_json::json!({"id": "newer"});
    let lock = harness.store.lock(&harness.tenant, "other").await.unwrap();
    harness
        .store
        .put(&harness.tenant, &lock, &newer)
        .await
        .unwrap();
    harness.store.unlock(&harness.tenant, &lock).await.unwrap();

    let error = harness
        .run(InfrastructureAction::State(StateAction::Recover {
            overrides: RecoverOverrides::default(),
        }))
        .await
        .unwrap_err();
    assert_eq!(crate::cli::exit_code_for(&error), EXIT_INFRASTRUCTURE);
    let help = error.help().unwrap();
    assert!(help.contains("state recover --force"), "{help}");
    assert!(help.contains("move its file"), "{help}");
    assert!(!help.contains("Turso"), "{help}");
    assert_eq!(unrecorded.list(&harness.tenant).unwrap().len(), 1);
    assert!(harness.current_lock().await.is_none());

    harness
        .run(InfrastructureAction::State(StateAction::Recover {
            overrides: overwrite_changed(),
        }))
        .await
        .unwrap();
    let stored = harness.store.list(&harness.tenant).await.unwrap();
    assert_eq!(stored[0].state, serde_json::json!({"id": "x"}));
    assert_eq!(
        unrecorded.list(&harness.tenant).unwrap(),
        [] as [cuenv_infrastructure::UnrecordedRecord; 0]
    );
}

#[tokio::test]
async fn an_unusable_unrecorded_file_names_the_file_not_the_state_store() {
    let harness = Harness::new(OutputFormat::Json, Script::Line("yes"));
    let unrecorded = UnrecordedStore::at(harness.directory.path().join("unrecorded"));
    unrecorded
        .save(
            &harness.tenant,
            &ConditionalPut {
                resource: &managed("random_pet.pet"),
                expected: RecordVersion::Absent,
            },
            None,
        )
        .unwrap();
    let file = unrecorded.list(&harness.tenant).unwrap()[0].file.clone();
    std::fs::write(&file, "{not json").unwrap();

    let error = harness
        .run(InfrastructureAction::State(StateAction::Recover {
            overrides: RecoverOverrides::default(),
        }))
        .await
        .unwrap_err();
    assert_eq!(crate::cli::exit_code_for(&error), EXIT_INFRASTRUCTURE);
    let help = error.help().unwrap();
    assert!(help.contains(&file.display().to_string()), "{help}");
    assert!(help.contains("move it out of that directory"), "{help}");
    assert!(!help.contains("Turso"), "{help}");
}

#[tokio::test]
async fn unlock_with_another_identifier_is_a_lock_failure() {
    let harness = Harness::new(OutputFormat::Text, Script::Line("yes"));
    let lock = harness
        .store
        .lock(&harness.tenant, "someone")
        .await
        .unwrap();
    let error = harness
        .run(InfrastructureAction::Unlock {
            lock_identifier: Some("stale".to_string()),
            scope: UnlockScope::default(),
            fence: FenceRelease::Refuse,
        })
        .await
        .unwrap_err();
    assert_eq!(crate::cli::exit_code_for(&error), EXIT_LOCKED);
    assert_eq!(crate::cli::error_code_for(&error), "infrastructure_locked");
    assert!(!format!("{error:?}").contains("stale"));
    assert_eq!(
        lock_of(&error),
        Some(&LockStatus {
            identifier: lock.lock_identifier.clone(),
            released: false
        })
    );
    assert!(harness.current_lock().await.is_some());
}

/// A store whose lock is free and whose unlock always fails, counting
/// attempts.
#[derive(Debug, Default)]
struct UnreleasableStore {
    unlock_attempts: AtomicUsize,
    /// After this many failed releases, the lock is found gone.
    gone_after_failures: Option<usize>,
    force_unlock_attempts: AtomicUsize,
    reported_lock: Option<LockInformation>,
}

#[async_trait]
impl StateStore for UnreleasableStore {
    async fn migrate(&self) -> cuenv_infrastructure::Result<()> {
        Ok(())
    }

    async fn list(
        &self,
        _tenant: &TenantKey,
    ) -> cuenv_infrastructure::Result<Vec<ManagedResource>> {
        Ok(Vec::new())
    }

    async fn put(
        &self,
        _tenant: &TenantKey,
        _lock: &StateLock,
        _resource: &ManagedResource,
    ) -> cuenv_infrastructure::Result<()> {
        Ok(())
    }

    async fn put_if_unchanged(
        &self,
        _tenant: &TenantKey,
        _lock: &StateLock,
        _put: &ConditionalPut<'_>,
    ) -> cuenv_infrastructure::Result<()> {
        Ok(())
    }

    async fn delete(
        &self,
        _tenant: &TenantKey,
        _lock: &StateLock,
        _address: &ResourceAddress,
    ) -> cuenv_infrastructure::Result<()> {
        Ok(())
    }

    async fn acquire_lock(
        &self,
        _tenant: &TenantKey,
        request: &LockRequest<'_>,
    ) -> cuenv_infrastructure::Result<StateLock> {
        Ok(request.lock.clone())
    }

    async fn locks(&self) -> cuenv_infrastructure::Result<Vec<cuenv_infrastructure::TenantLock>> {
        // The lock this store hands out is never recorded anywhere.
        Ok(Vec::new())
    }

    async fn last_writer(
        &self,
        _tenant: &TenantKey,
    ) -> cuenv_infrastructure::Result<Option<LastWriter>> {
        Ok(None)
    }

    async fn unlock(
        &self,
        _tenant: &TenantKey,
        _lock: &StateLock,
    ) -> cuenv_infrastructure::Result<bool> {
        let failed = self.unlock_attempts.fetch_add(1, Ordering::SeqCst);
        if self
            .gone_after_failures
            .is_some_and(|failures| failed >= failures)
        {
            return Ok(false);
        }
        Err(InfrastructureError::state("unavailable"))
    }

    async fn current_lock(
        &self,
        _tenant: &TenantKey,
    ) -> cuenv_infrastructure::Result<Option<LockInformation>> {
        Ok(self.reported_lock.clone())
    }

    async fn force_unlock(
        &self,
        _tenant: &TenantKey,
        _lock_identifier: &str,
    ) -> cuenv_infrastructure::Result<bool> {
        self.force_unlock_attempts.fetch_add(1, Ordering::SeqCst);
        Ok(false)
    }
}

#[tokio::test]
async fn migration_lock_inspection_and_unlock_do_not_expose_or_release_the_token() {
    let harness = Harness::new(OutputFormat::Json, Script::Line("yes"));
    let operation = uuid::Uuid::new_v4();
    let token = "private-migration-token";
    let store = Arc::new(UnreleasableStore {
        reported_lock: Some(LockInformation {
            identity: cuenv_infrastructure::LockIdentity::Migration {
                operation_id: Some(operation),
            },
            holder: token.to_string(),
            acquired_at: "2026-01-01T00:00:00Z".to_string(),
        }),
        ..UnreleasableStore::default()
    });
    let dynamic: Arc<dyn StateStore> = store.clone();
    let context = CommandContext {
        store: &dynamic,
        ..harness.context()
    };
    let error = super::state_actions::unlock(&context, Some(token), FenceRelease::Allow)
        .await
        .unwrap_err();
    let envelope = serde_json::to_string(&crate::cli::error_envelope(&error)).unwrap();
    assert!(!format!("{error:?} {envelope}").contains(token));
    assert_eq!(store.force_unlock_attempts.load(Ordering::SeqCst), 0);

    super::state_actions::unlock(&context, None, FenceRelease::Refuse)
        .await
        .unwrap();
    let result = harness.result();
    assert_eq!(result["lock"]["kind"], "migration");
    assert_eq!(result["lock"]["operationId"], operation.to_string());
    assert!(result["lock"].get("lockIdentifier").is_none());
    assert!(!result.to_string().contains(token));
}

#[test]
fn migration_lock_diagnostics_do_not_offer_an_ordinary_unlock() {
    let operation = uuid::Uuid::new_v4();
    let secret = "private-holder-token";
    let lock = LockInformation {
        identity: cuenv_infrastructure::LockIdentity::Migration {
            operation_id: Some(operation),
        },
        holder: secret.to_string(),
        acquired_at: "2026-01-01T00:00:00Z".to_string(),
    };
    let held = cuenv_infrastructure::TenantLock {
        module_path: "example.com/app".into(),
        package: None,
        project: "app".into(),
        environment: None,
        lock: lock.clone(),
    };
    let invocation = Invocation::default();
    assert!(invocation.unlock_command(&held).is_none());
    let errors = [
        InfrastructureError::Locked {
            tenant: "example.com/app#app".into(),
            lock,
        },
        InfrastructureError::StateMigrationBlocked {
            version: 2,
            locks: vec![held],
        },
    ];
    for error in errors {
        let failure = super::failure(&error, &invocation);
        let rendered = format!(
            "{error:?} {failure:?} {}",
            serde_json::to_string(&crate::cli::error_envelope(&failure)).unwrap()
        );
        assert!(!rendered.contains(secret), "{rendered}");
        assert!(rendered.contains(&operation.to_string()), "{rendered}");
        assert!(!rendered.contains("unlockCommand"), "{rendered}");
    }
}

#[tokio::test(start_paused = true)]
async fn release_does_not_wait_after_its_last_attempt() {
    let store = UnreleasableStore::default();
    let tenant = TenantKey::try_new("example.com/infrastructure", "app").unwrap();
    let started = tokio::time::Instant::now();
    assert!(
        super::lock::release(&store, &tenant, &StateLock::generate())
            .await
            .is_err()
    );
    assert_eq!(store.unlock_attempts.load(Ordering::SeqCst), 3);
    // Time is paused and advances only through the waits: 250 ms and
    // 500 ms between the three attempts, and none after the last.
    assert_eq!(started.elapsed().as_millis(), 750);
}

#[tokio::test(start_paused = true)]
async fn an_unreleased_lock_is_never_reported_as_released() {
    let mut harness = Harness::new(OutputFormat::Json, Script::Line("yes"));
    harness.store = Arc::new(UnreleasableStore::default());
    let context = harness.context();

    // An interrupted run whose release failed.
    let error = super::lock::under_lock(&context, "apply", |_lock| async {
        Err::<(), _>(super::interrupts::interrupted())
    })
    .await
    .unwrap_err();
    assert_eq!(crate::cli::exit_code_for(&error), EXIT_INTERRUPTED);
    let lock = lock_of(&error).unwrap();
    assert!(!lock.released);
    let help = error.help().unwrap();
    assert!(help.contains("NOT released"), "{help}");
    assert!(
        help.contains(&format!("cuenv infrastructure unlock {}", lock.identifier)),
        "{help}"
    );

    // A successful run whose release failed.
    let error = super::lock::under_lock(&context, "state remove", |_lock| async { Ok(()) })
        .await
        .unwrap_err();
    assert_eq!(crate::cli::exit_code_for(&error), EXIT_INFRASTRUCTURE);
    assert!(!lock_of(&error).unwrap().released);
    assert!(error.to_string().contains("was NOT released"), "{error}");

    // A configuration error whose release failed keeps the lock in the
    // report.
    let error = super::lock::under_lock(&context, "state remove", |_lock| async {
        Err::<(), _>(CliError::config("no such resource"))
    })
    .await
    .unwrap_err();
    assert!(error.to_string().contains("no such resource"), "{error}");
    assert!(!lock_of(&error).unwrap().released);
}

#[tokio::test]
async fn a_lock_that_was_taken_away_during_the_run_is_not_reported_as_released() {
    let harness = Harness::new(OutputFormat::Json, Script::Line("yes"));
    let context = harness.context();
    let store = Arc::clone(&harness.store);
    let tenant = harness.tenant.clone();

    // The run loses its lock (the row is removed by another actor) and fails
    // on its next fenced write, as the engine does.
    let error = super::lock::under_lock(&context, "apply", |lock| async move {
        assert!(
            store
                .force_unlock(&tenant, &lock.lock_identifier)
                .await
                .unwrap()
        );
        Err::<(), _>(CliError::infrastructure(
            "the lock was lost",
            None,
            crate::cli::InfrastructureFailureKind::Failed,
        ))
    })
    .await
    .unwrap_err();
    assert!(error.to_string().contains("the lock was lost"), "{error}");
    let lock = lock_of(&error).expect("the error carries the lock");
    assert!(!lock.released, "nothing was released: the row was gone");
    let envelope = serde_json::to_value(crate::cli::error_envelope(&error)).unwrap();
    assert_eq!(envelope["error"]["lockReleased"], false);
    assert!(harness.current_lock().await.is_none());

    // A run that finished but no longer held its lock still succeeded.
    let store = Arc::clone(&harness.store);
    let tenant = harness.tenant.clone();
    super::lock::under_lock(&context, "state remove", |lock| async move {
        store
            .force_unlock(&tenant, &lock.lock_identifier)
            .await
            .unwrap();
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_lock_found_gone_after_a_failed_release_is_uncertain() {
    let store = UnreleasableStore {
        gone_after_failures: Some(1),
        ..UnreleasableStore::default()
    };
    let tenant = TenantKey::try_new("example.com/infrastructure", "app").unwrap();
    let release = super::lock::release(&store, &tenant, &StateLock::generate())
        .await
        .unwrap();
    assert_eq!(release, super::lock::Release::Uncertain);
    assert_eq!(store.unlock_attempts.load(Ordering::SeqCst), 2);

    // The run's error never reports the lock released.
    let mut harness = Harness::new(OutputFormat::Json, Script::Line("yes"));
    harness.store = Arc::new(UnreleasableStore {
        gone_after_failures: Some(1),
        ..UnreleasableStore::default()
    });
    let context = harness.context();
    let error = super::lock::under_lock(&context, "apply", |_lock| async {
        Err::<(), _>(super::interrupts::interrupted())
    })
    .await
    .unwrap_err();
    assert!(!lock_of(&error).unwrap().released);
}

#[test]
fn the_release_notice_says_what_the_release_did() {
    let lock = StateLock::generate();
    let tenant = TenantKey::try_new("example.com/infrastructure", "app").unwrap();
    let released = super::lock::release_notice(&lock, &tenant, super::lock::Release::Released);
    assert!(released.starts_with("Released lock "), "{released}");
    assert!(released.contains(&lock.lock_identifier), "{released}");
    let gone = super::lock::release_notice(&lock, &tenant, super::lock::Release::NoLongerHeld);
    assert!(!gone.contains("Released"), "{gone}");
    assert!(gone.contains("no longer held"), "{gone}");
    assert!(gone.contains("nothing was released"), "{gone}");
    assert!(gone.contains(&lock.lock_identifier), "{gone}");
    let uncertain = super::lock::release_notice(&lock, &tenant, super::lock::Release::Uncertain);
    assert!(!uncertain.starts_with("Released"), "{uncertain}");
    assert!(
        uncertain.contains("does not claim the release"),
        "{uncertain}"
    );
    assert!(!uncertain.contains("nothing was released"), "{uncertain}");
}

// ---------------------------------------------------------------------------
// Milestone 5: preflight order, identities, state-only evaluation, hints.
// ---------------------------------------------------------------------------

/// A module whose project declares a secret that, when resolved, leaves
/// `marker` behind, and the given `infrastructure` block.
fn module_with_marker_secret(marker: &Path, infrastructure: &str) -> tempfile::TempDir {
    let module = module_directory();
    write(module.path(), "cue.mod/module.cue", MODULE);
    write(
        module.path(),
        "app/env.cue",
        &format!(
            r#"package cuenv
name: "app"
env: SECRET_TOKEN: {{resolver: "exec", command: "/bin/sh", args: ["-c", "touch {} && echo value-1234"]}}
{infrastructure}"#,
            marker.display()
        ),
    );
    module
}

fn options_for(module: &Path, action: InfrastructureAction) -> InfrastructureOptions {
    InfrastructureOptions {
        path: module.join("app").to_string_lossy().into_owned(),
        package: "cuenv".into(),
        environment: None,
        action,
        output: OutputFormat::Text,
        diagnostics: CueDiagnostics::default(),
    }
}

#[tokio::test]
async fn migration_requires_maintenance_before_configuration_evaluation() {
    let scratch = module_directory();
    let options = options_for(
        scratch.path(),
        InfrastructureAction::State(StateAction::Migrate(MigrateRequest {
            maintenance: MigrationMaintenance::Unconfirmed,
            physical_identities: None,
            scope: MigrationScope::Selected,
            direction: MigrationDirection::Forward,
            source_upgrade: SourceUpgrade::Refuse,
        })),
    );
    let harness = Harness::new(OutputFormat::Text, Script::Line("yes"));
    let error = super::run::run(&options, &harness.output, &harness.interrupts)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("maintenance window"));
    assert!(error.help().unwrap().contains("--confirm-maintenance"));
}

#[tokio::test]
async fn migration_rejects_missing_or_equal_physical_identities_before_evaluation() {
    let scratch = module_directory();
    for identities in [
        None,
        Some(MigrationPhysicalIdentities {
            source: uuid::Uuid::nil(),
            target: uuid::Uuid::from_u128(1),
        }),
        Some(MigrationPhysicalIdentities {
            source: uuid::Uuid::from_u128(1),
            target: uuid::Uuid::from_u128(1),
        }),
    ] {
        let options = options_for(
            scratch.path(),
            InfrastructureAction::State(StateAction::Migrate(MigrateRequest {
                maintenance: MigrationMaintenance::Confirmed,
                physical_identities: identities,
                scope: MigrationScope::Selected,
                direction: MigrationDirection::Forward,
                source_upgrade: SourceUpgrade::Refuse,
            })),
        );
        let harness = Harness::new(OutputFormat::Text, Script::Line("yes"));
        let error = super::run::run(&options, &harness.output, &harness.interrupts)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("identit"), "{error}");
    }
}

#[tokio::test]
async fn an_invalid_state_url_fails_before_any_secret_resolver_runs_for_every_action() {
    let scratch = module_directory();
    let marker = scratch.path().join("resolver-ran");
    let module = module_with_marker_secret(
        &marker,
        r#"infrastructure: {
  state: turso: url: "http://example.invalid:8080"
  providers: random: {source: "hashicorp/random", version: "3.7.2"}
  resources: pet: {type: "random_pet", configuration: length: 2}
}
"#,
    );
    for action in [
        InfrastructureAction::Plan,
        InfrastructureAction::Apply {
            confirmation: ConfirmationPolicy::AssumeYes,
            expected_plan: None,
            separate_state: SeparateState::Refuse,
            identity: Identity::Detect,
        },
        InfrastructureAction::Destroy {
            confirmation: ConfirmationPolicy::AssumeYes,
            identity: Identity::Detect,
        },
        InfrastructureAction::State(StateAction::List),
        InfrastructureAction::State(StateAction::Remove {
            address: "random_pet.pet".to_string(),
        }),
        InfrastructureAction::State(StateAction::Recover {
            overrides: RecoverOverrides::default(),
        }),
        InfrastructureAction::State(StateAction::Adopt),
        InfrastructureAction::Unlock {
            lock_identifier: None,
            scope: UnlockScope::default(),
            fence: FenceRelease::Refuse,
        },
    ] {
        let harness = Harness::new(OutputFormat::Text, Script::Line("yes"));
        let error = super::run::run(
            &options_for(module.path(), action.clone()),
            &harness.output,
            &harness.interrupts,
        )
        .await
        .unwrap_err();
        assert_eq!(
            crate::cli::exit_code_for(&error),
            EXIT_CLI,
            "{action:?}: {error}"
        );
        assert!(
            error.to_string().to_lowercase().contains("loopback"),
            "{action:?}: expected the URL contract, got {error}"
        );
        assert!(
            !marker.exists(),
            "{action:?}: the secret resolver ran before the URL was validated"
        );
    }
}

/// Whether a test project declares top-level `resources` beside its
/// environments.
#[derive(Debug, Clone, Copy)]
enum TopLevelResources {
    Declared,
    Absent,
}

fn module_with_environments(top_level_resources: TopLevelResources) -> tempfile::TempDir {
    let module = module_directory();
    write(module.path(), "cue.mod/module.cue", MODULE);
    let top_level = match top_level_resources {
        TopLevelResources::Declared => {
            "  providers: random: {source: \"hashicorp/random\", version: \"3.7.2\"}\n  \
             resources: pet: {type: \"random_pet\", configuration: length: 2}\n"
        }
        TopLevelResources::Absent => {
            "  providers: random: {source: \"hashicorp/random\", version: \"3.7.2\"}\n"
        }
    };
    write(
        module.path(),
        "app/env.cue",
        &format!(
            r#"package cuenv
name: "app"
infrastructure: {{
  state: turso: url: "http://127.0.0.1:8080"
{top_level}  environments: {{
    dev: {{
      providers: random: {{source: "hashicorp/random", version: "3.7.2"}}
      resources: pet: {{type: "random_pet", configuration: length: 2}}
    }}
    prod: {{
      providers: random: {{source: "hashicorp/random", version: "3.7.2"}}
      resources: pet: {{type: "random_pet", configuration: length: 4}}
    }}
  }}
}}
"#
        ),
    );
    module
}

/// The project `app` of the harness, as one run selects its state identity.
struct GuardCase<'case> {
    harness: &'case Harness,
    /// The `--env` the run selected.
    environment: Option<&'case str>,
    /// Environments the project declares.
    declared: &'case [&'case str],
    /// What the project declares at the top level.
    top_level: TopLevel,
    /// Addresses the selected configuration manages.
    configured: &'case [&'case str],
}

impl GuardCase<'_> {
    fn tenant(&self) -> TenantKey {
        match self.environment {
            Some(name) => {
                TenantKey::with_environment("example.com/infrastructure", "app", name).unwrap()
            }
            None => self.harness.tenant.clone(),
        }
    }

    async fn guard(&self, action: &InfrastructureAction) -> Result<(), CliError> {
        let tenant = self.tenant();
        let siblings = Siblings {
            unselected_tenant: self.harness.tenant.clone(),
            declared_environments: self.declared.iter().map(ToString::to_string).collect(),
            selected: self.environment.map(str::to_string),
            top_level: self.top_level,
        };
        let invocation = Invocation::default().with_environment(self.environment);
        let facts = SelectionFacts {
            selection: match self.environment {
                None => EnvironmentSelection::NotSelected,
                Some(name) if self.declared.contains(&name) => EnvironmentSelection::Declared,
                Some(_) => EnvironmentSelection::NotDeclared,
            },
            configured: self
                .configured
                .iter()
                .map(|address| {
                    let (resource_type, name) = address.split_once('.').unwrap();
                    ResourceAddress::new(resource_type, name)
                })
                .collect(),
        };
        let context = CommandContext {
            tenant: &tenant,
            siblings: &siblings,
            invocation: &invocation,
            ..self.harness.context()
        };
        let inputs = self.harness.inputs();
        let request = GuardRequest {
            action,
            facts: &facts,
            inputs: &inputs,
        };
        super::guard::guard_selection(&context, &request).await
    }
}

fn apply_action() -> InfrastructureAction {
    InfrastructureAction::Apply {
        confirmation: ConfirmationPolicy::AssumeYes,
        expected_plan: None,
        separate_state: SeparateState::Refuse,
        identity: Identity::Detect,
    }
}

fn destroy_action() -> InfrastructureAction {
    InfrastructureAction::Destroy {
        confirmation: ConfirmationPolicy::AssumeYes,
        identity: Identity::Detect,
    }
}

fn texts(error: &CliError) -> String {
    format!("{error} {}", error.help().unwrap_or_default())
}

const ENVIRONMENTS_ONLY: TopLevel = TopLevel {
    providers: 1,
    resources: 0,
    data_sources: 0,
};

#[tokio::test]
async fn a_run_without_env_is_refused_when_only_environments_are_declared() {
    let harness = Harness::new(OutputFormat::Text, Script::Line("yes"));
    let case = GuardCase {
        harness: &harness,
        environment: None,
        declared: &["dev", "prod"],
        top_level: ENVIRONMENTS_ONLY,
        configured: &[],
    };
    for action in [apply_action(), destroy_action()] {
        let error = case.guard(&action).await.unwrap_err();
        assert_eq!(
            crate::cli::exit_code_for(&error),
            EXIT_CLI,
            "{action:?}: {error}"
        );
        let text = texts(&error);
        assert!(text.contains("--env"), "{action:?}: {text}");
        assert!(text.contains("declared environments: dev, prod"), "{text}");
        assert!(text.contains("--env dev"), "an example to copy: {text}");
        // Nothing is recorded without --env, so no command is offered to
        // delete or forget anything.
        assert!(!text.contains("state remove"), "{text}");
    }
    // A plan only reads: it warns instead.
    case.guard(&InfrastructureAction::Plan).await.unwrap();
    assert_eq!(harness.acquisitions(), 0);
}

#[tokio::test]
async fn destroy_without_env_is_the_way_out_of_an_old_layout() {
    let harness = Harness::new(OutputFormat::Text, Script::Line("yes"));
    harness.seed(&["random_pet.pet"], None).await;
    let mut case = GuardCase {
        harness: &harness,
        environment: None,
        declared: &["dev", "prod"],
        top_level: ENVIRONMENTS_ONLY,
        configured: &[],
    };
    // State is recorded without --env and the providers that delete it are
    // still declared: destroy runs.
    case.guard(&destroy_action()).await.unwrap();
    // Apply does not, and its help names only what works from here.
    let error = case.guard(&apply_action()).await.unwrap_err();
    let text = texts(&error);
    assert!(text.contains("1 resource(s) are still recorded"), "{text}");
    assert!(text.contains("`cuenv infrastructure destroy`"), "{text}");
    assert!(
        text.contains("`cuenv infrastructure state remove random_pet.pet`"),
        "{text}"
    );
    // Without the providers destroy cannot run, and the help says so.
    case.top_level = TopLevel {
        providers: 0,
        resources: 0,
        data_sources: 0,
    };
    let error = case.guard(&destroy_action()).await.unwrap_err();
    let text = texts(&error);
    assert!(text.contains("no top-level `providers`"), "{text}");
    assert!(text.contains("state remove random_pet.pet"), "{text}");
}

#[tokio::test]
async fn data_only_top_level_configuration_coexists_with_named_environments() {
    let harness = Harness::new(OutputFormat::Text, Script::Line("yes"));
    let case = GuardCase {
        harness: &harness,
        environment: None,
        declared: &["dev", "prod"],
        top_level: TopLevel {
            providers: 1,
            resources: 0,
            data_sources: 1,
        },
        configured: &[],
    };
    for action in [InfrastructureAction::Plan, apply_action(), destroy_action()] {
        case.guard(&action).await.unwrap();
    }
}

#[tokio::test]
async fn data_only_top_level_cannot_bypass_recorded_legacy_managed_state() {
    use cuenv_events::{EventBus, EventCategory, OutputEvent};

    let harness = Harness::new(OutputFormat::Text, Script::Line("yes"));
    harness.seed(&["random_pet.pet"], None).await;
    let case = GuardCase {
        harness: &harness,
        environment: None,
        declared: &["data-only-legacy-regression"],
        top_level: TopLevel {
            providers: 1,
            resources: 0,
            data_sources: 1,
        },
        configured: &[],
    };
    let error = case.guard(&apply_action()).await.unwrap_err();
    assert_eq!(crate::cli::exit_code_for(&error), EXIT_CLI);
    let text = texts(&error);
    assert!(text.contains("1 resource(s) are still recorded"), "{text}");
    assert!(text.contains("`cuenv infrastructure destroy`"), "{text}");

    // Capture this plan's warning, restoring the process-wide event sender
    // before assertions or waiting for the bus to deliver it.
    let bus = EventBus::new();
    let mut events = bus.subscribe();
    let previous = cuenv_events::global_sender();
    cuenv_events::set_global_sender(bus.sender().unwrap());
    let planned = case.guard(&InfrastructureAction::Plan).await;
    match previous {
        Some(sender) => {
            cuenv_events::set_global_sender(sender);
        }
        None => cuenv_events::clear_global_sender(),
    }
    planned.unwrap();
    let warning = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while let Some(event) = events.recv().await {
            if let EventCategory::Output(OutputEvent::Stderr { content }) = event.category
                && content.starts_with("warning:")
                && content.contains("data-only-legacy-regression")
            {
                return content;
            }
        }
        panic!("the plan warning event stream ended without the warning");
    })
    .await
    .unwrap();
    assert!(
        warning.contains("1 resource(s) are still recorded"),
        "{warning}"
    );

    case.guard(&destroy_action()).await.unwrap();
    assert_eq!(harness.store.list(&harness.tenant).await.unwrap().len(), 1);
}

#[tokio::test]
async fn named_environment_state_does_not_block_data_only_top_level() {
    let harness = Harness::new(OutputFormat::Text, Script::Line("yes"));
    record_for_environment(&harness, "dev", &["random_pet.pet"]).await;
    let case = GuardCase {
        harness: &harness,
        environment: None,
        declared: &["dev", "prod"],
        top_level: TopLevel {
            providers: 1,
            resources: 0,
            data_sources: 1,
        },
        configured: &[],
    };
    assert_eq!(
        harness.store.list(&harness.tenant).await.unwrap(),
        [] as [ManagedResource; 0]
    );
    for action in [InfrastructureAction::Plan, apply_action(), destroy_action()] {
        case.guard(&action).await.unwrap();
    }
    let dev = TenantKey::with_environment("example.com/infrastructure", "app", "dev").unwrap();
    assert_eq!(harness.store.list(&dev).await.unwrap().len(), 1);
}

#[tokio::test]
async fn top_level_resources_and_non_overlapping_environments_coexist() {
    let harness = Harness::new(OutputFormat::Text, Script::Line("yes"));
    harness.seed(&["random_pet.pet"], None).await;
    // Without --env, with top-level resources: the documented mixed layout.
    let unselected = GuardCase {
        harness: &harness,
        environment: None,
        declared: &["dev"],
        top_level: TopLevel {
            providers: 1,
            resources: 1,
            data_sources: 0,
        },
        configured: &["random_pet.pet"],
    };
    for action in [InfrastructureAction::Plan, apply_action(), destroy_action()] {
        unselected.guard(&action).await.unwrap();
    }
    // An environment with other addresses is not a conflict, though the
    // identity without --env has state and the environment has none.
    let dev = GuardCase {
        environment: Some("dev"),
        configured: &["random_id.id"],
        ..unselected
    };
    for action in [InfrastructureAction::Plan, apply_action(), destroy_action()] {
        dev.guard(&action).await.unwrap();
    }
}

#[tokio::test]
async fn an_environment_creating_what_the_unselected_identity_records_is_refused() {
    let harness = Harness::new(OutputFormat::Text, Script::Line("yes"));
    harness
        .seed(&["random_pet.pet", "random_id.id"], None)
        .await;
    let case = GuardCase {
        harness: &harness,
        environment: Some("dev"),
        declared: &["dev"],
        top_level: TopLevel {
            providers: 1,
            resources: 2,
            data_sources: 0,
        },
        configured: &["random_pet.pet"],
    };
    let error = case.guard(&apply_action()).await.unwrap_err();
    assert_eq!(crate::cli::exit_code_for(&error), EXIT_CLI);
    let text = texts(&error);
    assert!(text.contains("random_pet.pet"), "{text}");
    assert!(text.contains("already recorded"), "{text}");
    assert!(text.contains("without --env"), "{text}");
    assert!(text.contains("`state move`"), "{text}");
    assert!(text.contains("is not available yet"), "{text}");
    // The hints act on the identity that holds the records, and the one that
    // lifts the refusal names the flag.
    assert!(text.contains("`cuenv infrastructure destroy`"), "{text}");
    assert!(
        text.contains("`cuenv infrastructure state remove random_pet.pet`"),
        "{text}"
    );
    assert!(
        text.contains("`cuenv infrastructure apply --allow-separate-state --env dev`"),
        "{text}"
    );

    // A plan only reads: it warns. Destroying creates nothing.
    case.guard(&InfrastructureAction::Plan).await.unwrap();
    case.guard(&destroy_action()).await.unwrap();
    // The override is explicit.
    case.guard(&InfrastructureAction::Apply {
        confirmation: ConfirmationPolicy::AssumeYes,
        expected_plan: None,
        separate_state: SeparateState::Allow,
        identity: Identity::Detect,
    })
    .await
    .unwrap();

    // Once the environment records the address itself, it is its own.
    let named = case.tenant();
    let lock = harness.store.lock(&named, "seed").await.unwrap();
    harness
        .store
        .put(&named, &lock, &managed("random_pet.pet"))
        .await
        .unwrap();
    harness.store.unlock(&named, &lock).await.unwrap();
    case.guard(&apply_action()).await.unwrap();
}

/// Records `addresses` for the named environment of the harness's project, as
/// an earlier `--env` run would have left them.
async fn record_for_environment(harness: &Harness, environment: &str, addresses: &[&str]) {
    let tenant =
        TenantKey::with_environment("example.com/infrastructure", "app", environment).unwrap();
    let lock = harness.store.lock(&tenant, "seed").await.unwrap();
    for address in addresses {
        harness
            .store
            .put(&tenant, &lock, &managed(address))
            .await
            .unwrap();
    }
    harness.store.unlock(&tenant, &lock).await.unwrap();
}

#[tokio::test]
async fn a_run_without_env_creating_what_an_environment_records_is_refused() {
    let harness = Harness::new(OutputFormat::Text, Script::Line("yes"));
    record_for_environment(&harness, "dev", &["random_pet.pet", "random_id.id"]).await;
    record_for_environment(&harness, "prod", &["random_pet.pet"]).await;
    let case = GuardCase {
        harness: &harness,
        environment: None,
        declared: &["dev", "prod"],
        top_level: TopLevel {
            providers: 1,
            resources: 3,
            data_sources: 0,
        },
        configured: &["random_pet.pet", "random_id.id", "random_string.fresh"],
    };
    let error = case.guard(&apply_action()).await.unwrap_err();
    assert_eq!(crate::cli::exit_code_for(&error), EXIT_CLI);
    let text = texts(&error);
    // It names the environments and the addresses, never the address nobody
    // else records.
    assert!(text.contains("'dev'"), "{text}");
    assert!(text.contains("'prod'"), "{text}");
    assert!(text.contains("random_pet.pet"), "{text}");
    assert!(text.contains("random_id.id"), "{text}");
    assert!(!text.contains("random_string.fresh"), "{text}");
    assert!(text.contains("without --env"), "{text}");
    // The way out acts on the environment that holds the records, and the
    // override names the flag.
    assert!(
        text.contains("`cuenv infrastructure destroy --env dev`"),
        "{text}"
    );
    assert!(
        text.contains("`cuenv infrastructure state remove random_pet.pet --env dev`"),
        "{text}"
    );
    assert!(
        text.contains("`cuenv infrastructure apply --allow-separate-state`"),
        "{text}"
    );

    // A plan only reads: it warns. Destroying creates nothing.
    case.guard(&InfrastructureAction::Plan).await.unwrap();
    case.guard(&destroy_action()).await.unwrap();
    // The override is explicit.
    case.guard(&InfrastructureAction::Apply {
        confirmation: ConfirmationPolicy::AssumeYes,
        expected_plan: None,
        separate_state: SeparateState::Allow,
        identity: Identity::Detect,
    })
    .await
    .unwrap();

    // Once the identity without --env records the address itself, it is its
    // own, even though an environment records it too.
    harness
        .seed(&["random_pet.pet", "random_id.id"], None)
        .await;
    case.guard(&apply_action()).await.unwrap();
}

#[tokio::test]
async fn a_long_list_of_claimed_addresses_is_shortened() {
    let harness = Harness::new(OutputFormat::Text, Script::Line("yes"));
    let addresses = [
        "random_pet.a",
        "random_pet.b",
        "random_pet.c",
        "random_pet.d",
        "random_pet.e",
    ];
    record_for_environment(&harness, "dev", &addresses).await;
    let case = GuardCase {
        harness: &harness,
        environment: None,
        declared: &["dev"],
        top_level: TopLevel {
            providers: 1,
            resources: addresses.len(),
            data_sources: 0,
        },
        configured: &addresses,
    };
    let text = texts(&case.guard(&apply_action()).await.unwrap_err());
    assert!(text.contains("random_pet.a"), "{text}");
    assert!(text.contains("random_pet.c"), "{text}");
    assert!(!text.contains("random_pet.d"), "{text}");
    assert!(text.contains("2 more"), "{text}");
}

#[tokio::test]
async fn nothing_is_refused_when_the_unselected_identity_has_no_state() {
    let harness = Harness::new(OutputFormat::Text, Script::Line("yes"));
    let case = GuardCase {
        harness: &harness,
        environment: Some("dev"),
        declared: &["dev"],
        top_level: TopLevel::default(),
        configured: &["random_pet.pet"],
    };
    case.guard(&apply_action()).await.unwrap();
}

#[tokio::test]
async fn a_mistyped_environment_is_refused_but_a_removed_one_with_state_is_used() {
    let harness = Harness::new(OutputFormat::Text, Script::Line("yes"));
    let case = GuardCase {
        harness: &harness,
        environment: Some("stagin"),
        declared: &["dev", "prod"],
        top_level: TopLevel::default(),
        configured: &[],
    };
    for action in [
        InfrastructureAction::State(StateAction::List),
        InfrastructureAction::State(StateAction::Adopt),
        InfrastructureAction::Unlock {
            lock_identifier: None,
            scope: UnlockScope::default(),
            fence: FenceRelease::Refuse,
        },
    ] {
        let error = case.guard(&action).await.unwrap_err();
        assert_eq!(crate::cli::exit_code_for(&error), EXIT_CLI, "{action:?}");
        let text = texts(&error);
        assert!(
            text.contains("no infrastructure environment named 'stagin'"),
            "{text}"
        );
        assert!(text.contains("declared environments: dev, prod"), "{text}");
    }
    // The whole database, and another project's lock, do not depend on the
    // evaluated project's environments.
    case.guard(&InfrastructureAction::State(StateAction::Locks(
        LockListing::Module,
    )))
    .await
    .unwrap();
    case.guard(&InfrastructureAction::Unlock {
        lock_identifier: None,
        scope: UnlockScope {
            module_path: None,
            project: Some("other".to_string()),
        },
        fence: FenceRelease::Refuse,
    })
    .await
    .unwrap();

    // The same name with state recorded for it is a removed environment:
    // each kind of leftover counts, and the command goes on (with a warning).
    let tenant = case.tenant();
    let lock = harness.store.lock(&tenant, "seed").await.unwrap();
    case.guard(&InfrastructureAction::State(StateAction::List))
        .await
        .expect("a lock counts");
    harness
        .store
        .put(&tenant, &lock, &managed("random_pet.pet"))
        .await
        .unwrap();
    harness.store.unlock(&tenant, &lock).await.unwrap();
    case.guard(&InfrastructureAction::State(StateAction::List))
        .await
        .expect("a record counts");
}

/// A JSON-mode harness whose `dev` environment records `random_pet.pet`.
async fn harness_with_a_recorded_dev_environment() -> (Harness, TenantKey) {
    let harness = Harness::new(OutputFormat::Json, Script::Line("yes"));
    let dev = TenantKey::with_environment("example.com/infrastructure", "app", "dev").unwrap();
    let lock = harness.store.lock(&dev, "seed").await.unwrap();
    harness
        .store
        .put(&dev, &lock, &managed("random_pet.pet"))
        .await
        .unwrap();
    harness.store.unlock(&dev, &lock).await.unwrap();
    (harness, dev)
}

fn siblings_of(harness: &Harness, selected: Option<&str>) -> Siblings {
    Siblings {
        unselected_tenant: harness.tenant.clone(),
        declared_environments: vec!["dev".to_string(), "prod".to_string()],
        selected: selected.map(str::to_string),
        top_level: ENVIRONMENTS_ONLY,
    }
}

#[tokio::test]
async fn other_environments_reach_the_json_result_of_state_list() {
    let (harness, _) = harness_with_a_recorded_dev_environment().await;
    let siblings = siblings_of(&harness, None);
    let context = CommandContext {
        siblings: &siblings,
        ..harness.context()
    };
    super::dispatch::dispatch(
        &InfrastructureAction::State(StateAction::List),
        &context,
        harness.inputs(),
    )
    .await
    .unwrap();
    // Environments only: every environment is named, with its count.
    assert_eq!(
        harness.result()["otherEnvironments"],
        serde_json::json!([
            {
                "environment": "dev",
                "resources": 1,
                "command": "cuenv infrastructure state list --env dev"
            },
            {
                "environment": "prod",
                "resources": 0,
                "command": "cuenv infrastructure state list --env prod"
            }
        ])
    );
}

#[tokio::test]
async fn state_list_refuses_an_unreadable_sibling_without_a_partial_result() {
    let (harness, _) = harness_with_a_recorded_dev_environment().await;
    harness
        .counting
        .fail_dev_addresses
        .store(true, Ordering::SeqCst);
    let siblings = siblings_of(&harness, None);
    let context = CommandContext {
        siblings: &siblings,
        ..harness.context()
    };
    let error = super::dispatch::dispatch(
        &InfrastructureAction::State(StateAction::List),
        &context,
        harness.inputs(),
    )
    .await
    .expect_err("a sibling read failure must fail the command");
    assert!(error.to_string().contains("sibling state unavailable"));
    assert!(matches!(harness.output.finish(), Finish::Report(None)));
}

#[tokio::test]
async fn state_list_refuses_an_invalid_declared_environment_without_partial_output() {
    let harness = Harness::new(OutputFormat::Json, Script::Line("yes"));
    let siblings = Siblings {
        declared_environments: vec!["dev ".to_string()],
        ..siblings_of(&harness, None)
    };
    let context = CommandContext {
        siblings: &siblings,
        ..harness.context()
    };
    let error = super::dispatch::dispatch(
        &InfrastructureAction::State(StateAction::List),
        &context,
        harness.inputs(),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("invalid name"));
    assert!(matches!(harness.output.finish(), Finish::Report(None)));
}

#[tokio::test]
async fn unlock_refuses_an_unreadable_sibling_without_partial_output_or_mutation() {
    for identifier in [None, Some("stale".to_string())] {
        let (harness, _) = harness_with_a_recorded_dev_environment().await;
        harness.counting.fail_dev_lock.store(true, Ordering::SeqCst);
        let siblings = siblings_of(&harness, None);
        let context = CommandContext {
            siblings: &siblings,
            ..harness.context()
        };
        let error = super::dispatch::dispatch(
            &InfrastructureAction::Unlock {
                lock_identifier: identifier,
                scope: UnlockScope::default(),
                fence: FenceRelease::Refuse,
            },
            &context,
            harness.inputs(),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("sibling lock unavailable"));
        assert!(matches!(harness.output.finish(), Finish::Report(None)));
        assert!(harness.current_lock().await.is_none());
    }
}

#[tokio::test]
async fn recover_refuses_an_unreadable_sibling_before_writing_current_state() {
    let harness = Harness::new(OutputFormat::Json, Script::Line("yes"));
    let unrecorded = UnrecordedStore::at(harness.directory.path().join("unrecorded"));
    let dev = TenantKey::with_environment("example.com/infrastructure", "app", "dev").unwrap();
    let resource = managed("random_pet.pet");
    let put = ConditionalPut {
        resource: &resource,
        expected: RecordVersion::Absent,
    };
    let own_file = unrecorded.save(&harness.tenant, &put, None).unwrap();
    let dev_file = unrecorded.save(&dev, &put, None).unwrap();
    let dev_directory = dev_file.parent().unwrap().to_path_buf();
    std::fs::remove_file(dev_file).unwrap();
    std::fs::remove_dir(&dev_directory).unwrap();
    std::fs::write(dev_directory, b"not a directory").unwrap();
    let siblings = siblings_of(&harness, None);
    let context = CommandContext {
        siblings: &siblings,
        ..harness.context()
    };
    let error = super::state_actions::recover(&context, &unrecorded, RecoverOverrides::default())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("directory"));
    assert!(own_file.exists());
    assert_eq!(
        harness.store.list(&harness.tenant).await.unwrap(),
        [] as [ManagedResource; 0]
    );
    assert_eq!(harness.acquisitions(), 0);
    assert!(matches!(harness.output.finish(), Finish::Report(None)));
}

#[tokio::test]
async fn undeclared_environment_refuses_an_unreadable_recovery_directory() {
    let harness = Harness::new(OutputFormat::Json, Script::Line("yes"));
    std::fs::write(
        harness.directory.path().join("unrecorded"),
        b"not a directory",
    )
    .unwrap();
    let case = GuardCase {
        harness: &harness,
        environment: Some("stagin"),
        declared: &["dev", "prod"],
        top_level: TopLevel::default(),
        configured: &[],
    };
    let error = case
        .guard(&InfrastructureAction::State(StateAction::List))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("directory"));
    assert!(matches!(harness.output.finish(), Finish::Report(None)));
}

#[tokio::test]
async fn other_environments_reach_the_json_result_of_unlock() {
    let (harness, dev) = harness_with_a_recorded_dev_environment().await;
    let lock = harness.store.lock(&dev, "ci-run").await.unwrap();
    let siblings = siblings_of(&harness, None);
    let context = CommandContext {
        siblings: &siblings,
        ..harness.context()
    };
    super::dispatch::dispatch(
        &InfrastructureAction::Unlock {
            lock_identifier: None,
            scope: UnlockScope::default(),
            fence: FenceRelease::Refuse,
        },
        &context,
        harness.inputs(),
    )
    .await
    .unwrap();
    let result = harness.result();
    assert_eq!(result["otherEnvironments"][0]["environment"], "dev");
    assert_eq!(
        result["otherEnvironments"][0]["lockIdentifier"],
        lock.lock_identifier
    );
    assert_eq!(result["otherEnvironments"][0]["holder"], "ci-run");
}

#[tokio::test]
async fn the_other_environments_field_is_present_and_empty_with_env_selected() {
    let (harness, _) = harness_with_a_recorded_dev_environment().await;
    let siblings = siblings_of(&harness, Some("dev"));
    let context = CommandContext {
        siblings: &siblings,
        ..harness.context()
    };
    super::dispatch::dispatch(
        &InfrastructureAction::State(StateAction::List),
        &context,
        harness.inputs(),
    )
    .await
    .unwrap();
    assert_eq!(harness.result()["otherEnvironments"], serde_json::json!([]));
}

#[test]
fn evaluation_reports_what_the_top_level_declares_before_an_environment_replaces_it() {
    for (top_level_resources, expected) in [
        (
            TopLevelResources::Declared,
            TopLevel {
                providers: 1,
                resources: 1,
                data_sources: 0,
            },
        ),
        (TopLevelResources::Absent, ENVIRONMENTS_ONLY),
    ] {
        let module = module_with_environments(top_level_resources);
        let project = module.path().join("app");
        let unselected = evaluate_at(&project, NameCheck::TargetOnly).unwrap();
        assert_eq!(unselected.top_level, expected, "{top_level_resources:?}");
        assert_eq!(unselected.selection, EnvironmentSelection::NotSelected);
        // The selected environment replaces the configuration, but not the
        // facts about the top level the guards need.
        let dev = evaluate_at_environment(&project, NameCheck::TargetOnly, Some("dev")).unwrap();
        assert_eq!(dev.top_level, expected, "{top_level_resources:?}");
        assert_eq!(dev.selection, EnvironmentSelection::Declared);
        assert_eq!(dev.infrastructure.resources.len(), 1);
    }
}

#[test]
fn an_unknown_environment_lists_the_declared_names_and_escapes_the_typed_one() {
    let module = module_with_environments(TopLevelResources::Declared);
    let project = module.path().join("app");
    let error =
        evaluate_at_environment(&project, NameCheck::TargetOnly, Some("stage")).unwrap_err();
    let text = format!("{error} {}", error.help().unwrap_or_default());
    assert!(
        text.contains("no infrastructure environment named 'stage'"),
        "{text}"
    );
    assert!(
        text.to_lowercase()
            .contains("declared environments: dev, prod"),
        "{text}"
    );
    assert!(
        text.contains("not inherited"),
        "top-level is not inherited: {text}"
    );
    // An environment that was removed from the configuration cannot be
    // destroyed under its old name: the way out names both options.
    assert!(text.contains("`state remove`"), "{text}");
    assert!(text.contains("without touching the real objects"), "{text}");
    assert!(
        text.contains("restore the configuration of the environment"),
        "{text}"
    );

    let error = evaluate_at_environment(&project, NameCheck::TargetOnly, Some("a\u{1b}[31mred"))
        .unwrap_err();
    let text = format!("{error} {}", error.help().unwrap_or_default());
    assert!(!text.contains('\u{1b}'), "raw escape in {text:?}");
    assert!(text.contains("a\\u{1b}[31mred"), "{text}");
}

#[test]
fn a_project_declaring_no_environments_says_so() {
    let module = module_with_target();
    let error = evaluate_at_environment(
        &module.path().join("app"),
        NameCheck::TargetOnly,
        Some("dev"),
    )
    .unwrap_err();
    let text = format!("{error} {}", error.help().unwrap_or_default());
    assert!(
        text.contains("declares no infrastructure environments"),
        "{text}"
    );
}

fn evaluate_state_only(project: &Path, environment: Option<&str>) -> evaluation::Target {
    evaluation::evaluate(TargetRequest {
        path: project.to_str().unwrap(),
        package: "cuenv",
        name_check: NameCheck::TargetOnly,
        needs: Needs::StateOnly,
        environment,
        diagnostics: CueDiagnostics::default(),
    })
    .unwrap()
}

#[test]
fn state_only_evaluation_needs_nothing_but_the_state_backend() {
    let module = module_directory();
    write(module.path(), "cue.mod/module.cue", MODULE);
    write(
        module.path(),
        "app/env.cue",
        r#"package cuenv
name: "app"
infrastructure: {
  state: turso: url: "http://127.0.0.1:8080"
  // Not concrete: planning could not use this, listing state can.
  providers: random: {source: "hashicorp/random", version: string}
  resources: pet: {type: "random_pet", configuration: length: int}
  environments: dev: providers: random: {source: "hashicorp/random", version: _}
}
"#,
    );
    let project = module.path().join("app");
    // The configuration is incomplete: a command that needs it fails ...
    assert!(evaluate_at(&project, NameCheck::TargetOnly).is_err());
    assert!(evaluate_at_environment(&project, NameCheck::TargetOnly, Some("dev")).is_err());
    // ... and a state-only command does not.
    let target = evaluate_state_only(&project, None);
    assert!(matches!(
        &target.infrastructure.state,
        InfrastructureState::Turso(turso) if turso.url == "http://127.0.0.1:8080"
    ));
    assert!(target.infrastructure.providers.is_empty());
    assert_eq!(target.warnings, [] as [String; 0]);
    let target = evaluate_state_only(&project, Some("dev"));
    assert_eq!(
        target.tenant,
        TenantKey::with_environment("example.com/infrastructure", "app", "dev").unwrap()
    );
    assert_eq!(target.warnings, [] as [String; 0]);
}

/// A project with infrastructure, a `dev`
/// environment, and the given `cache` block.
fn module_with_cache(cache: &str) -> tempfile::TempDir {
    let module = module_directory();
    write(module.path(), "cue.mod/module.cue", MODULE);
    write(
        module.path(),
        "app/env.cue",
        &format!(
            "package cuenv\nname: \"app\"\n{cache}\ninfrastructure: {{\n\
             \tstate: turso: url: \"http://127.0.0.1:8080\"\n\
             \tproviders: random: {{source: \"hashicorp/random\", version: \"3.7.2\"}}\n\
             \tresources: pet: {{type: \"random_pet\", configuration: length: 2}}\n\
             \tenvironments: dev: {{\n\
             \t\tproviders: random: {{source: \"hashicorp/random\", version: \"3.7.2\"}}\n\
             \t\tresources: pet: {{type: \"random_pet\", configuration: length: 4}}\n\
             \t}}\n\
             }}\n"
        ),
    );
    module
}

#[test]
fn the_variables_the_remote_cache_reads_credentials_from_are_found_by_every_evaluation() {
    let bearer = module_with_cache(
        "cache: remote: {endpoint: \"grpcs://cache.example.com\", auth: bearerTokenEnv: \"CACHE_TOKEN\"}",
    );
    let project = bearer.path().join("app");
    let names = |target: &evaluation::Target| target.remote_cache_credential_variables.clone();
    let expected = vec!["CACHE_TOKEN".to_string()];
    assert_eq!(
        names(&evaluate_at(&project, NameCheck::TargetOnly).unwrap()),
        expected
    );
    assert_eq!(
        names(&evaluate_at_environment(&project, NameCheck::TargetOnly, Some("dev")).unwrap()),
        expected
    );
    assert_eq!(names(&evaluate_state_only(&project, None)), expected);
    assert_eq!(names(&evaluate_state_only(&project, Some("dev"))), expected);

    let header = module_with_cache(
        "cache: remote: {endpoint: \"grpcs://cache.example.com\", auth: header: {name: \"x-key\", valueEnv: \"CACHE_KEY\"}}",
    );
    assert_eq!(
        names(&evaluate_at(&header.path().join("app"), NameCheck::TargetOnly).unwrap()),
        vec!["CACHE_KEY".to_string()]
    );
}

#[test]
fn a_cache_block_that_is_not_a_complete_cache_never_stops_an_infrastructure_command() {
    // Neither an incomplete endpoint nor a field the cache schema does not
    // know belongs to this command; the credential variables are still found.
    let incomplete = module_with_cache(
        "cache: remote: {endpoint: string, upload: \"maybe\", auth: bearerTokenEnv: \"CACHE_TOKEN\", unknown: 1}",
    );
    let project = incomplete.path().join("app");
    let target = evaluate_at(&project, NameCheck::TargetOnly).unwrap();
    assert_eq!(target.remote_cache_credential_variables, ["CACHE_TOKEN"]);
    let target = evaluate_state_only(&project, None);
    assert_eq!(target.remote_cache_credential_variables, ["CACHE_TOKEN"]);
    // A cache without credentials names no variable.
    let plain = module_with_cache("cache: remote: endpoint: \"grpcs://cache.example.com\"");
    let target = evaluate_at(&plain.path().join("app"), NameCheck::TargetOnly).unwrap();
    assert_eq!(target.remote_cache_credential_variables, [] as [String; 0]);
}

#[test]
fn state_only_evaluation_tolerates_an_undeclared_environment() {
    let module = module_with_environments(TopLevelResources::Declared);
    let target = evaluate_state_only(&module.path().join("app"), Some("retired"));
    assert_eq!(
        target.tenant,
        TenantKey::with_environment("example.com/infrastructure", "app", "retired").unwrap()
    );
    // Whether that is a removed environment or a typo is decided against the
    // state store (`guard_environment_known`), not here.
    assert_eq!(target.selection, EnvironmentSelection::NotDeclared);
    assert_eq!(target.declared_environments, vec!["dev", "prod"]);
}

fn state_changed() -> InfrastructureError {
    InfrastructureError::StateChanged {
        address: "random_pet.pet".to_string(),
        expected: "1".to_string(),
        found: "2".to_string(),
        file: None,
    }
}

#[test]
fn every_repair_hint_carries_the_selected_environment_and_project() {
    let invocation = Invocation::of(&InfrastructureOptions {
        path: "./services/api".to_string(),
        package: "ops".to_string(),
        environment: Some("dev".to_string()),
        action: InfrastructureAction::Plan,
        output: OutputFormat::Text,
        diagnostics: CueDiagnostics::default(),
    });
    let flags = "--env dev -p ./services/api --package ops";
    let help = super::failure(&state_changed(), &invocation)
        .help()
        .unwrap()
        .to_string();
    assert!(
        help.contains(&format!(
            "cuenv infrastructure state recover --force {flags}"
        )),
        "{help}"
    );
    let pending = InfrastructureError::UnrecordedChangesPending {
        tenant: "example.com/infrastructure#app@dev".to_string(),
        count: 1,
        directory: "/state/x".to_string(),
    };
    let error = super::failure(&pending, &invocation);
    let text = format!("{error} {}", error.help().unwrap());
    assert!(
        text.contains(&format!("cuenv infrastructure state recover {flags}")),
        "{text}"
    );
    assert!(
        !text.contains("`cuenv infrastructure state recover`"),
        "a hint without the flags: {text}"
    );
    // The library errors name no command; the help carries the exact one.
    let unrecorded = InfrastructureError::UnrecordedChange {
        address: "random_pet.pet".to_string(),
        reason: "store unreachable".to_string(),
        saved_to: "/state/x/file".to_string(),
    };
    let error = super::failure(&unrecorded, &invocation);
    assert!(
        !error.to_string().contains("cuenv infrastructure"),
        "{error}"
    );
    let help = error.help().unwrap().to_string();
    assert!(
        help.contains(&format!("`cuenv infrastructure state recover {flags}`")),
        "{help}"
    );
    let locked = InfrastructureError::Locked {
        tenant: "t".to_string(),
        lock: LockInformation {
            identity: cuenv_infrastructure::LockIdentity::Ordinary {
                identifier: "abc".to_string(),
            },
            holder: "someone".to_string(),
            acquired_at: "now".to_string(),
        },
    };
    let error = super::failure(&locked, &invocation);
    assert!(
        !error.to_string().contains("cuenv infrastructure"),
        "{error}"
    );
    let help = error.help().unwrap().to_string();
    assert!(
        help.contains(&format!("`cuenv infrastructure unlock abc {flags}`")),
        "{help}"
    );
    let lost = InfrastructureError::LockLost {
        tenant: "t".to_string(),
    };
    let help = super::failure(&lost, &invocation)
        .help()
        .unwrap()
        .to_string();
    assert!(
        help.contains(&format!("cuenv infrastructure plan {flags}")),
        "{help}"
    );
}

#[tokio::test(start_paused = true)]
async fn an_unreleased_lock_hint_carries_the_environment() {
    let harness = Harness::new(OutputFormat::Text, Script::Line("yes"));
    let invocation = Invocation::default().with_environment(Some("dev"));
    let store: Arc<dyn StateStore> = Arc::new(UnreleasableStore::default());
    let context = CommandContext {
        invocation: &invocation,
        store: &store,
        ..harness.context()
    };
    let error = super::lock::under_lock(&context, "state remove", |_lock| async { Ok(()) })
        .await
        .unwrap_err();
    let help = error.help().unwrap();
    assert!(
        help.contains("`cuenv infrastructure unlock ") && help.contains(" --env dev`"),
        "{help}"
    );
}

#[tokio::test]
async fn unlock_with_an_identifier_that_matches_no_lock_fails_and_names_where_it_is() {
    let harness = Harness::new(OutputFormat::Text, Script::Line("yes"));
    let dev = TenantKey::with_environment("example.com/infrastructure", "app", "dev").unwrap();
    let lock = harness.store.lock(&dev, "someone").await.unwrap();
    let siblings = Siblings {
        unselected_tenant: harness.tenant.clone(),
        declared_environments: vec!["dev".to_string()],
        selected: None,
        top_level: TopLevel::default(),
    };
    let context = CommandContext {
        siblings: &siblings,
        ..harness.context()
    };
    // Nothing is locked here, and the named lock is the dev environment's.
    let error = super::dispatch::dispatch(
        &InfrastructureAction::Unlock {
            lock_identifier: Some(lock.lock_identifier.clone()),
            scope: UnlockScope::default(),
            fence: FenceRelease::Refuse,
        },
        &context,
        harness.inputs(),
    )
    .await
    .unwrap_err();
    assert_ne!(crate::cli::exit_code_for(&error), EXIT_OK);
    let text = format!("{error} {}", error.help().unwrap());
    assert!(text.contains("unlock --env dev"), "{text}");
    assert!(!text.contains(&lock.lock_identifier), "{text}");
    assert!(
        harness.store.current_lock(&dev).await.unwrap().is_some(),
        "the other environment's lock is untouched"
    );

    // An identifier that is nowhere also fails.
    let error = super::dispatch::dispatch(
        &InfrastructureAction::Unlock {
            lock_identifier: Some("nowhere".to_string()),
            scope: UnlockScope::default(),
            fence: FenceRelease::Refuse,
        },
        &context,
        harness.inputs(),
    )
    .await
    .unwrap_err();
    assert_ne!(crate::cli::exit_code_for(&error), EXIT_OK);
    assert!(!error.to_string().contains("nowhere"), "{error}");
    // The help is prose, not a run of padding spaces, and names where to look.
    let help = error.help().unwrap();
    assert!(!help.contains("  "), "{help:?}");
    assert!(
        help.contains("`cuenv infrastructure state locks`"),
        "{help}"
    );
}

#[tokio::test]
async fn showing_the_lock_without_env_mentions_locks_in_declared_environments() {
    let harness = Harness::new(OutputFormat::Text, Script::Line("yes"));
    let dev = TenantKey::with_environment("example.com/infrastructure", "app", "dev").unwrap();
    let lock = harness.store.lock(&dev, "ci-run").await.unwrap();
    let siblings = Siblings {
        unselected_tenant: harness.tenant.clone(),
        declared_environments: vec!["dev".to_string(), "prod".to_string()],
        selected: None,
        top_level: TopLevel::default(),
    };
    let context = CommandContext {
        siblings: &siblings,
        ..harness.context()
    };
    let found = super::state_actions::locks_in_other_environments(&context)
        .await
        .unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    let note = found[0].note();
    assert!(
        note.contains("environment 'dev' is locked by 'ci-run'"),
        "{note}"
    );
    assert!(
        note.contains(&format!("unlock {} --env dev", lock.lock_identifier)),
        "{note}"
    );
    // With --env selected, nothing else is mentioned.
    let siblings = Siblings {
        selected: Some("dev".to_string()),
        ..siblings
    };
    let context = CommandContext {
        siblings: &siblings,
        ..harness.context()
    };
    assert_eq!(
        super::state_actions::locks_in_other_environments(&context)
            .await
            .unwrap(),
        [] as [crate::commands::infrastructure::output::OtherEnvironment; 0]
    );
}

#[tokio::test]
async fn recovering_without_env_mentions_pending_changes_of_declared_environments() {
    let harness = Harness::new(OutputFormat::Text, Script::Line("yes"));
    let unrecorded = UnrecordedStore::at(harness.directory.path().join("unrecorded"));
    let dev = TenantKey::with_environment("example.com/infrastructure", "app", "dev").unwrap();
    unrecorded
        .save(
            &dev,
            &cuenv_infrastructure::ConditionalPut {
                resource: &managed("random_pet.pet"),
                expected: RecordVersion::Absent,
            },
            None,
        )
        .unwrap();
    let siblings = Siblings {
        unselected_tenant: harness.tenant.clone(),
        declared_environments: vec!["dev".to_string(), "prod".to_string()],
        selected: None,
        top_level: TopLevel::default(),
    };
    let context = CommandContext {
        siblings: &siblings,
        ..harness.context()
    };
    let found = super::state_actions::pending_in_other_environments(&context, &unrecorded).unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    let note = found[0].note();
    assert!(note.contains("environment 'dev'"), "{note}");
    assert!(
        note.contains("cuenv infrastructure state recover --env dev"),
        "{note}"
    );
}

#[test]
fn json_results_carry_the_environment_in_its_own_field() {
    let output = Output::new(OutputFormat::Json);
    let dev = TenantKey::with_environment("example.com/infrastructure", "app", "dev").unwrap();
    output.state(&dev, &[], None);
    let Finish::Report(Some(payload)) = output.finish() else {
        panic!("expected a result");
    };
    assert_eq!(payload["tenant"], "example.com/infrastructure#app");
    assert_eq!(payload["environment"], "dev");

    let output = Output::new(OutputFormat::Json);
    let unselected = TenantKey::try_new("example.com/infrastructure", "app").unwrap();
    output.state(&unselected, &[], None);
    let Finish::Report(Some(payload)) = output.finish() else {
        panic!("expected a result");
    };
    assert_eq!(payload["tenant"], "example.com/infrastructure#app");
    assert!(payload["environment"].is_null(), "{payload}");
}

#[tokio::test]
async fn a_failing_secret_names_its_variable_and_never_echoes_the_command_output() {
    let variables = HashMap::from([
        (
            "OK_VARIABLE".to_string(),
            EnvValue::String("plain".to_string()),
        ),
        (
            "DB_PASSWORD".to_string(),
            EnvValue::Secret(cuenv_manifest::secrets::Secret::new(
                "/bin/sh".to_string(),
                vec![
                    "-c".to_string(),
                    "echo leaked-token-VALUE-77 >&2; exit 7".to_string(),
                ],
            )),
        ),
    ]);
    let error =
        super::resolve::resolve_environment_variables(InfrastructurePolicyAction::Plan, &variables)
            .await
            .unwrap_err();
    let text = format!("{error} {}", error.help().unwrap_or_default());
    assert!(text.contains("DB_PASSWORD"), "{text}");
    assert!(!text.contains("leaked-token"), "{text}");
    assert!(!text.contains("'secret'"), "{text}");
    assert_eq!(crate::cli::exit_code_for(&error), EXIT_EVAL);
}

#[test]
fn the_selected_configurations_provider_environment_reaches_the_target() {
    use cuenv_manifest::manifest::ProviderEnvironment;
    let module = module_directory();
    write(module.path(), "cue.mod/module.cue", MODULE);
    write(
        module.path(),
        "app/env.cue",
        r#"package cuenv
name: "app"
infrastructure: {
  state: turso: url: "http://127.0.0.1:8080"
  providerEnvironment: "isolated"
  providers: random: {source: "hashicorp/random", version: "3.7.2"}
  resources: pet: {type: "random_pet", configuration: length: 2}
  environments: {
    dev: {
      providerEnvironment: "inherit"
      providers: random: {source: "hashicorp/random", version: "3.7.2"}
      resources: pet: {type: "random_pet", configuration: length: 2}
    }
    staging: {
      providers: random: {source: "hashicorp/random", version: "3.7.2"}
      resources: pet: {type: "random_pet", configuration: length: 3}
    }
    prod: {
      providerEnvironment: "isolated"
      providers: random: {source: "hashicorp/random", version: "3.7.2"}
      resources: pet: {type: "random_pet", configuration: length: 4}
    }
  }
}
"#,
    );
    let project = module.path().join("app");
    let top_level = evaluate_at(&project, NameCheck::TargetOnly).unwrap();
    assert_eq!(
        top_level.provider_environment,
        ProviderEnvironment::Isolated
    );
    let dev = evaluate_at_environment(&project, NameCheck::TargetOnly, Some("dev")).unwrap();
    assert_eq!(
        dev.provider_environment,
        ProviderEnvironment::Inherit,
        "an environment does not inherit the top level's mode"
    );
    // An environment that does not set the mode while the top level does is
    // refused: it would silently run providers with the ambient environment.
    let error =
        evaluate_at_environment(&project, NameCheck::TargetOnly, Some("staging")).unwrap_err();
    let text = error.to_string();
    assert!(text.contains("providerEnvironment"), "{text}");
    assert!(text.contains("'staging'"), "{text}");
    assert_eq!(crate::cli::exit_code_for(&error), EXIT_CLI);
    let prod = evaluate_at_environment(&project, NameCheck::TargetOnly, Some("prod")).unwrap();
    assert_eq!(prod.provider_environment, ProviderEnvironment::Isolated);
}

#[tokio::test(start_paused = true)]
async fn an_operation_that_finished_but_could_not_release_its_lock_keeps_its_result() {
    let mut harness = Harness::new(OutputFormat::Json, Script::Line("yes"));
    harness.store = Arc::new(UnreleasableStore::default());
    let context = harness.context();
    let error = super::lock::under_lock(&context, "state remove", |_lock| async {
        // What the operation produced: the result envelope waits for the end
        // of the command.
        context
            .output
            .removed(context.tenant, &ResourceAddress::new("random_pet", "pet"));
        Ok(())
    })
    .await
    .unwrap_err();
    assert_eq!(crate::cli::exit_code_for(&error), EXIT_INFRASTRUCTURE);
    let envelope = serde_json::to_value(crate::cli::error_envelope(&error)).unwrap();
    assert_eq!(envelope["error"]["lockReleased"], false);
    assert_eq!(envelope["error"]["result"]["removed"], "random_pet.pet");
    // The result went into the error, not out as a second document.
    assert!(matches!(harness.output.finish(), Finish::Report(None)));
}

#[test]
fn a_signal_during_the_last_operation_is_still_an_interrupt() {
    let error = super::interrupts::interrupted_after_completion(
        "0 created, 0 updated, 1 replaced, 0 deleted, 0 refreshed",
        &Invocation::default(),
    );
    assert_eq!(crate::cli::exit_code_for(&error), EXIT_INTERRUPTED);
    assert_eq!(
        crate::cli::error_code_for(&error),
        "infrastructure_interrupted"
    );
    assert!(error.to_string().contains("1 replaced"), "{error}");
    assert!(
        error
            .help()
            .unwrap()
            .contains("`cuenv infrastructure plan`"),
        "{error:?}"
    );
}

fn tenant_lock(project: &str, environment: Option<&str>) -> cuenv_infrastructure::TenantLock {
    cuenv_infrastructure::TenantLock {
        module_path: "example.com/other".to_string(),
        project: project.to_string(),
        environment: environment.map(str::to_string),
        package: None,
        lock: LockInformation {
            identity: cuenv_infrastructure::LockIdentity::Ordinary {
                identifier: format!("lock-{project}"),
            },
            holder: "apply by ci".to_string(),
            acquired_at: "2026-01-01T00:00:00+00:00".to_string(),
        },
    }
}

#[test]
fn a_blocked_migration_is_a_lock_failure_with_every_lock_and_a_command_for_each() {
    let error = super::failure(
        &InfrastructureError::StateMigrationBlocked {
            version: 2,
            locks: vec![tenant_lock("web", Some("Dev")), tenant_lock("api", None)],
        },
        &Invocation::default(),
    );
    assert_eq!(crate::cli::exit_code_for(&error), EXIT_LOCKED);
    assert_eq!(crate::cli::error_code_for(&error), "infrastructure_locked");
    let text = format!("{error} {}", error.help().unwrap());
    assert!(text.contains("example.com/other#web@Dev"), "{text}");
    assert!(
        text.contains(
            "`cuenv infrastructure unlock lock-web --module example.com/other --project web \
             --env Dev`"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "`cuenv infrastructure unlock lock-api --module example.com/other --project api`"
        ),
        "{text}"
    );
    assert!(
        text.contains("`cuenv infrastructure state locks`"),
        "{text}"
    );
    let envelope = serde_json::to_value(crate::cli::error_envelope(&error)).unwrap();
    let blocking = envelope["error"]["blockingLocks"].as_array().unwrap();
    assert_eq!(blocking.len(), 2);
    assert_eq!(blocking[0]["environment"], "Dev");
    assert_eq!(blocking[1]["environment"], serde_json::Value::Null);
    assert_eq!(blocking[1]["lockIdentifier"], "lock-api");

    // A migration waiting on a lock about to be taken is a lock failure, too.
    let pending = super::failure(
        &InfrastructureError::StateMigrationPending { version: 2 },
        &Invocation::default(),
    );
    assert_eq!(crate::cli::exit_code_for(&pending), EXIT_LOCKED);
}

#[test]
fn schema_and_file_problems_get_help_that_fits_them() {
    use cuenv_infrastructure::UnrecordedFileProblem as Problem;
    let invocation = Invocation::default();
    let help = |error: InfrastructureError| {
        let error = super::failure(&error, &invocation);
        error.help().unwrap().to_string()
    };
    let unreleased = help(InfrastructureError::StateUnreleasedLayout {
        tables: vec!["cuenv_infrastructure_schema".to_string()],
    });
    assert!(
        unreleased.contains("unreleased development build"),
        "{unreleased}"
    );
    assert!(
        unreleased.contains("not a connection problem"),
        "{unreleased}"
    );
    assert!(!unreleased.contains("Upgrade cuenv"), "{unreleased}");
    // The message lists the tables; the help points at them in the singular
    // or the plural, whichever it listed.
    assert!(
        unreleased.contains("the table listed above"),
        "{unreleased}"
    );
    assert!(!unreleased.contains("tables listed above"), "{unreleased}");
    let several = help(InfrastructureError::StateUnreleasedLayout {
        tables: vec![
            "cuenv_infrastructure_schema".to_string(),
            "cuenv_infrastructure_resources".to_string(),
        ],
    });
    assert!(several.contains("the tables listed above"), "{several}");
    let conflict = help(InfrastructureError::StateSchemaConflict {
        problem: "it holds tables".to_string(),
    });
    assert!(conflict.contains("not a connection problem"), "{conflict}");
    assert!(!conflict.contains("Check the Turso URL"), "{conflict}");

    let file = |kind| {
        help(InfrastructureError::UnrecordedFile {
            path: "/state/file.json".to_string(),
            problem: "it is not valid".to_string(),
            kind,
        })
    };
    assert!(file(Problem::Backend).contains("--accept-backend"));
    for other in [Problem::Format, Problem::DevelopmentBuild, Problem::Other] {
        let text = file(other);
        assert!(!text.contains("--accept-backend"), "{other:?}: {text}");
        assert!(
            text.contains("move it out of that directory"),
            "{other:?}: {text}"
        );
    }
    assert!(file(Problem::DevelopmentBuild).contains("unreleased development build"));

    // A damaged record is removed by address, which works without decoding it.
    let damaged = help(InfrastructureError::UndecodableRecord {
        address: "random_pet.pet".to_string(),
        problem: "state_json is not valid JSON".to_string(),
    });
    assert!(
        damaged.contains("`cuenv infrastructure state remove random_pet.pet`"),
        "{damaged}"
    );
    for address in ["(an unknown resource)", "random_pet.pet; touch /tmp/no"] {
        let damaged = help(InfrastructureError::UndecodableRecord {
            address: address.to_string(),
            problem: "invalid record".to_string(),
        });
        assert!(damaged.contains("does not identify"), "{damaged}");
        assert!(
            !damaged.contains("`cuenv infrastructure state remove"),
            "{damaged}"
        );
    }
}

#[tokio::test]
async fn state_locks_lists_every_tenants_lock_and_unlock_names_a_project_that_need_not_evaluate() {
    let harness = Harness::new(OutputFormat::Json, Script::Line("yes"));
    let other = TenantKey::with_environment("example.com/other", "gone", "Prod").unwrap();
    harness.store.lock(&other, "apply by ci").await.unwrap();
    // By default only this module's locks are listed.
    harness
        .run(InfrastructureAction::State(StateAction::Locks(
            LockListing::Module,
        )))
        .await
        .unwrap();
    assert_eq!(
        harness.result()["locks"].as_array().unwrap().as_slice(),
        [] as [serde_json::Value; 0]
    );
    // `--all` lists every lock of the backend.
    let harness = Harness::new(OutputFormat::Json, Script::Line("yes"));
    let held = harness.store.lock(&other, "apply by ci").await.unwrap();
    harness
        .run(InfrastructureAction::State(StateAction::Locks(
            LockListing::All,
        )))
        .await
        .unwrap();
    let result = harness.result();
    let locks = result["locks"].as_array().unwrap();
    assert_eq!(locks.len(), 1);
    assert_eq!(locks[0]["module"], "example.com/other");
    assert_eq!(locks[0]["project"], "gone");
    assert_eq!(locks[0]["environment"], "Prod");
    assert_eq!(
        locks[0]["unlockCommand"],
        format!(
            "cuenv infrastructure unlock {} --module example.com/other --project gone --env Prod",
            held.lock_identifier
        )
    );

    // Releasing it: the context's tenant is the named project's.
    let harness = Harness::new(OutputFormat::Json, Script::Line("yes"));
    let held = harness.store.lock(&other, "apply by ci").await.unwrap();
    let context = CommandContext {
        tenant: &other,
        ..harness.context()
    };
    super::dispatch::dispatch(
        &InfrastructureAction::Unlock {
            lock_identifier: Some(held.lock_identifier.clone()),
            scope: UnlockScope {
                module_path: Some("example.com/other".to_string()),
                project: Some("gone".to_string()),
            },
            fence: FenceRelease::Refuse,
        },
        &context,
        harness.inputs(),
    )
    .await
    .unwrap();
    assert_eq!(harness.result()["released"], true);
    assert!(harness.store.current_lock(&other).await.unwrap().is_none());
}

#[test]
fn an_unlock_scope_replaces_only_what_it_names() {
    let evaluated = TenantKey::with_environment("example.com/app", "web", "Dev").unwrap();
    let scoped = |module_path: Option<&str>, project: Option<&str>| {
        super::run::scoped_tenant(
            &evaluated,
            &UnlockScope {
                module_path: module_path.map(str::to_string),
                project: project.map(str::to_string),
            },
            &Invocation::default(),
        )
        .unwrap()
    };
    assert_eq!(
        scoped(Some("example.com/other"), None).to_string(),
        "example.com/other#web@Dev"
    );
    assert_eq!(
        scoped(None, Some("api")).to_string(),
        "example.com/app#api@Dev"
    );
    assert!(
        super::run::scoped_tenant(
            &evaluated,
            &UnlockScope {
                module_path: None,
                project: Some(String::new()),
            },
            &Invocation::default(),
        )
        .is_err()
    );
}

mod object;
