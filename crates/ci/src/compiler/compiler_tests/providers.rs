use super::{
    ActivationCondition, CI, Compiler, CompilerOptions, Contributor, HashMap, Pipeline, Project,
};
use serde_json::{Value, json};

fn github_provider_config(config: Value) -> cuenv_core::ci::ProviderConfig {
    HashMap::from([("github".to_string(), config)])
}

fn compiler_with_github_provider(global: Value, pipeline: Option<Value>) -> Compiler {
    let mut project = Project::new("test");
    project.ci = Some(CI {
        provider: Some(github_provider_config(global)),
        ..Default::default()
    });

    let options = CompilerOptions {
        pipeline: pipeline.map(|config| Pipeline {
            provider: Some(github_provider_config(config)),
            ..Default::default()
        }),
        ..Default::default()
    };

    Compiler::with_options(project, options)
}

fn compiler_with_github_provider_and_environment(global: Value, environment: &str) -> Compiler {
    let mut project = Project::new("test");
    project.ci = Some(CI {
        provider: Some(github_provider_config(global)),
        ..Default::default()
    });

    let options = CompilerOptions {
        pipeline: Some(Pipeline {
            environment: Some(environment.to_string()),
            ..Default::default()
        }),
        ..Default::default()
    };

    Compiler::with_options(project, options)
}

fn trusted_publishing_contributor() -> Contributor {
    super::test_contributor(
        "trusted-publishing",
        Some(ActivationCondition {
            provider_config: vec!["github.trustedPublishing.cratesIo".to_string()],
            ..Default::default()
        }),
    )
}

fn cue_registry_trusted_publishing_contributor() -> Contributor {
    super::test_contributor(
        "trusted-publishing.cue-registry",
        Some(ActivationCondition {
            provider_config: vec!["github.trustedPublishing.cueRegistry".to_string()],
            environment: vec!["production".to_string()],
            ..Default::default()
        }),
    )
}

#[test]
fn test_cue_registry_trusted_publishing_requires_production_environment() {
    let production_compiler = compiler_with_github_provider_and_environment(
        json!({
            "trustedPublishing": { "cueRegistry": true },
        }),
        "production",
    );

    assert!(production_compiler.cue_contributor_is_active(
        &cue_registry_trusted_publishing_contributor(),
        &super::test_ir()
    ));

    let development_compiler = compiler_with_github_provider_and_environment(
        json!({
            "trustedPublishing": { "cueRegistry": true },
        }),
        "development",
    );
    assert!(!development_compiler.cue_contributor_is_active(
        &cue_registry_trusted_publishing_contributor(),
        &super::test_ir()
    ));
}

#[test]
fn test_provider_config_false_does_not_activate_contributor() {
    let compiler = compiler_with_github_provider(
        json!({
            "trustedPublishing": { "cratesIo": false },
        }),
        None,
    );

    assert!(
        !compiler.cue_contributor_is_active(&trusted_publishing_contributor(), &super::test_ir())
    );
}

#[test]
fn test_provider_config_true_activates_contributor() {
    let compiler = compiler_with_github_provider(
        json!({
            "trustedPublishing": { "cratesIo": true },
        }),
        None,
    );

    assert!(
        compiler.cue_contributor_is_active(&trusted_publishing_contributor(), &super::test_ir())
    );
}

#[test]
fn test_pipeline_provider_config_false_overrides_global_true() {
    let compiler = compiler_with_github_provider(
        json!({
            "trustedPublishing": { "cratesIo": true },
        }),
        Some(json!({
            "trustedPublishing": { "cratesIo": false },
        })),
    );

    assert!(
        !compiler.cue_contributor_is_active(&trusted_publishing_contributor(), &super::test_ir())
    );
}

#[test]
fn test_pipeline_provider_config_field_owns_missing_nested_value() {
    let compiler = compiler_with_github_provider(
        json!({
            "trustedPublishing": { "cratesIo": true },
        }),
        Some(json!({
            "trustedPublishing": {},
        })),
    );

    assert!(
        !compiler.cue_contributor_is_active(&trusted_publishing_contributor(), &super::test_ir())
    );
}

#[test]
fn test_pipeline_provider_config_inherits_unowned_global_field() {
    let compiler = compiler_with_github_provider(
        json!({
            "trustedPublishing": { "cratesIo": true },
        }),
        Some(json!({
            "runner": "ubuntu-latest",
        })),
    );

    assert!(
        compiler.cue_contributor_is_active(&trusted_publishing_contributor(), &super::test_ir())
    );
}

fn provides(value: &serde_json::Value, provider: &str) -> bool {
    Compiler::json_has_provider(value, &[provider.to_string()])
}

#[test]
fn test_json_has_provider_exec_secret_is_not_onepassword() {
    let value =
        serde_json::json!(["prefix-", {"resolver": "exec", "command": "echo", "args": ["test"]}]);
    assert!(!provides(&value, "onepassword"));
    assert!(provides(&value, "exec"));
}

#[test]
fn test_json_has_provider_onepassword_secret() {
    let value =
        serde_json::json!(["prefix-", {"resolver": "onepassword", "ref": "op://vault/item/field"}]);
    assert!(provides(&value, "onepassword"));
}

#[test]
fn test_json_has_provider_infisical_secret() {
    let value = serde_json::json!({
        "resolver": "infisical",
        "projectId": "project",
        "environment": "prod",
        "secretName": "API_KEY",
    });
    assert!(provides(&value, "infisical"));
    assert!(!provides(&value, "onepassword"));
}

#[test]
fn test_json_has_provider_only_literals() {
    let value = serde_json::json!(["hello", "world"]);
    assert!(!provides(&value, "onepassword"));
}

#[test]
fn test_json_has_provider_op_uri_in_literal() {
    // A literal holding an op:// reference needs the 1Password login.
    let value = serde_json::json!(["op://vault/item/field", "-suffix"]);
    assert!(provides(&value, "onepassword"));
}

#[test]
fn test_json_has_provider_op_uri_does_not_match_other_providers() {
    let value = serde_json::json!(["op://vault/item/password"]);
    assert!(!provides(&value, "aws"));
    assert!(!provides(&value, "vault"));
}
