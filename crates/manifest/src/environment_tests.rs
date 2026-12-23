use super::EnvValue;
use crate::manifest::InfrastructurePolicyAction;
use serde_json::json;

fn error_of(value: serde_json::Value) -> String {
    serde_json::from_value::<EnvValue>(value)
        .unwrap_err()
        .to_string()
}

#[test]
fn the_policy_form_was_removed_and_says_how_to_rewrite_it() {
    for value in [
        json!({"value": "x", "policies": [{"allowTasks": ["build"]}]}),
        json!({"value": "x"}),
        json!({"policies": []}),
    ] {
        let error = error_of(value);
        assert!(error.contains("removed in 1.0"), "{error}");
        assert!(error.contains("vars.NAME"), "{error}");
    }
}

#[test]
fn every_action_round_trips_through_its_schema_name() {
    let names = [
        "plan",
        "apply",
        "import",
        "destroy",
        "state-list",
        "state-remove",
        "state-recover",
        "state-adopt",
        "unlock",
    ];
    for name in names {
        let action: InfrastructurePolicyAction = serde_json::from_value(json!(name)).unwrap();
        assert_eq!(action.as_str(), name);
        assert_eq!(action.to_string(), name);
        assert_eq!(serde_json::to_value(action).unwrap(), json!(name));
    }
}

#[test]
fn secrets_deserialize_next_to_plain_values() {
    let secret: EnvValue =
        serde_json::from_value(json!({"resolver": "exec", "command": "echo", "args": ["hi"]}))
            .unwrap();
    assert!(matches!(secret, EnvValue::Secret(_)));

    let onepassword: EnvValue =
        serde_json::from_value(json!({"resolver": "onepassword", "ref": "op://v/i/f"})).unwrap();
    assert!(matches!(onepassword, EnvValue::Secret(_)));
}

#[test]
fn simple_values_keep_their_variants() {
    assert!(matches!(
        serde_json::from_value::<EnvValue>(json!("text")).unwrap(),
        EnvValue::String(_)
    ));
    assert!(matches!(
        serde_json::from_value::<EnvValue>(json!(7)).unwrap(),
        EnvValue::Int(7)
    ));
    assert!(matches!(
        serde_json::from_value::<EnvValue>(json!(true)).unwrap(),
        EnvValue::Bool(true)
    ));
    assert!(matches!(
        serde_json::from_value::<EnvValue>(json!(["a", {"resolver": "exec", "command": "x"}]))
            .unwrap(),
        EnvValue::Interpolated(_)
    ));
}

#[test]
fn incomplete_values_say_so() {
    let error = error_of(json!(null));
    assert!(error.contains("incomplete CUE value"), "{error}");
    let error = error_of(json!(1.5));
    assert!(error.contains("must be an integer"), "{error}");
}

#[test]
fn secret_without_resolver_names_the_secret() {
    let error = error_of(json!({"command": "echo"}));
    assert!(error.contains("secret"), "{error}");
    assert!(error.contains("resolver"), "{error}");
}

#[test]
fn interpolated_value_error_names_an_environment_variable() {
    // The module loader adds the `env.NAME` path and the value hint only to
    // messages that name an environment variable.
    let error = error_of(json!(["a", {"command": "echo"}]));
    assert!(error.contains("environment variable"), "{error}");
}

#[test]
fn passthrough_is_rejected_in_vars_with_the_reason() {
    let error = error_of(json!({"cuenvPassthrough": true, "name": "USER"}));
    assert!(error.contains("#EnvPassthrough"), "{error}");
    assert!(error.contains("task's `env`"), "{error}");
    assert!(!error.contains("resolver"), "{error}");
}
