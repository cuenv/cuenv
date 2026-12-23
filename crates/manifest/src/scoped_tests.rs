use super::ScopedConflict;
use crate::environment::{EnvSelection, EnvValue, EnvValueSimple};
use serde_json::json;

fn scoped(value: serde_json::Value) -> EnvValue {
    serde_json::from_value(value).unwrap()
}

fn api_url() -> EnvValue {
    scoped(json!({
        "cuenvScopedVar": true,
        "default": "http://localhost:3000",
        "staging": "https://staging.example.com",
        "production": "https://api.example.com",
        "plan": "https://plan.example.com",
        "apply": "https://apply.example.com",
    }))
}

fn pick(value: &EnvValue, environment: Option<&str>, contexts: &[&str]) -> Option<String> {
    let contexts: Vec<String> = contexts.iter().map(ToString::to_string).collect();
    value
        .flatten(EnvSelection {
            environment,
            contexts: &contexts,
        })
        .unwrap()
        .map(|value| value.to_string_value())
}

#[test]
fn the_default_applies_when_nothing_else_matches() {
    assert_eq!(
        pick(&api_url(), None, &[]).as_deref(),
        Some("http://localhost:3000")
    );
}

#[test]
fn the_selected_environment_beats_the_default() {
    assert_eq!(
        pick(&api_url(), Some("production"), &[]).as_deref(),
        Some("https://api.example.com")
    );
}

#[test]
fn an_environment_without_a_key_uses_the_default() {
    assert_eq!(
        pick(&api_url(), Some("qa"), &[]).as_deref(),
        Some("http://localhost:3000")
    );
}

#[test]
fn an_active_context_beats_the_environment() {
    assert_eq!(
        pick(&api_url(), Some("production"), &["plan"]).as_deref(),
        Some("https://plan.example.com")
    );
}

#[test]
fn a_context_that_has_no_key_changes_nothing() {
    assert_eq!(
        pick(&api_url(), Some("production"), &["unrelated"]).as_deref(),
        Some("https://api.example.com")
    );
}

#[test]
fn two_active_contexts_with_keys_conflict() {
    let contexts = vec!["plan".to_string(), "apply".to_string()];
    let error = api_url()
        .flatten(EnvSelection {
            environment: None,
            contexts: &contexts,
        })
        .unwrap_err();
    assert_eq!(
        error,
        ScopedConflict {
            contexts: vec!["apply".to_string(), "plan".to_string()]
        }
    );
    assert!(error.to_string().contains("`apply` and `plan`"), "{error}");
}

#[test]
fn a_value_with_no_default_is_absent_outside_its_keys() {
    let production_only = scoped(json!({"cuenvScopedVar": true, "production": "secret"}));
    assert_eq!(pick(&production_only, None, &[]), None);
    assert_eq!(pick(&production_only, Some("staging"), &[]), None);
    assert_eq!(
        pick(&production_only, Some("production"), &[]).as_deref(),
        Some("secret")
    );
}

#[test]
fn a_plain_value_flattens_to_itself() {
    let plain = EnvValue::String("x".to_string());
    assert_eq!(
        pick(&plain, Some("production"), &["plan"]).as_deref(),
        Some("x")
    );
}

#[test]
fn a_scoped_secret_flattens_to_a_secret() {
    let token = scoped(json!({
        "cuenvScopedVar": true,
        "production": {"resolver": "onepassword", "ref": "op://p/i/f"},
    }));
    assert!(token.is_secret());
    let selected = token
        .flatten(EnvSelection {
            environment: Some("production"),
            contexts: &[],
        })
        .unwrap()
        .unwrap();
    assert!(matches!(selected, EnvValue::Secret(_)));
}

#[test]
fn a_scoped_value_with_a_null_key_names_the_key() {
    let error = serde_json::from_value::<EnvValue>(json!({
        "cuenvScopedVar": true,
        "production": null,
    }))
    .unwrap_err()
    .to_string();
    assert!(error.contains("`production` is null"), "{error}");
}

#[test]
fn a_scoped_value_round_trips() {
    let value = api_url();
    let text = serde_json::to_string(&value).unwrap();
    assert_eq!(serde_json::from_str::<EnvValue>(&text).unwrap(), value);
}

#[test]
fn scoped_arms_are_simple_values() {
    let EnvValue::Scoped(value) = scoped(json!({"cuenvScopedVar": true, "default": 3})) else {
        panic!("expected a scoped value");
    };
    assert_eq!(value.default, Some(EnvValueSimple::Int(3)));
}

#[test]
fn a_variable_cannot_have_a_host_passthrough_arm() {
    let error = serde_json::from_value::<EnvValue>(json!({
        "cuenvScopedVar": true,
        "default": {"cuenvPassthrough": true, "name": "HOST_TOKEN"},
    }))
    .unwrap_err()
    .to_string();
    assert!(error.contains("EnvPassthrough"), "{error}");
}

mod in_json {
    use super::super::{contains_scoped, passthrough_names, select_in_json};
    use crate::environment::EnvSelection;
    use serde_json::json;

    fn state() -> serde_json::Value {
        json!({"s3": {
            "region": "auto",
            "bucket": {"cuenvScopedVar": true, "default": "dev", "production": "prod"},
            "accessKeyId": {
                "cuenvScopedVar": true,
                "default": {"cuenvPassthrough": true, "name": "READ_KEY"},
                "apply": {"cuenvPassthrough": true, "name": "WRITE_KEY"},
            },
            "sessionToken": {"cuenvScopedVar": true, "production": "token"},
        }})
    }

    fn select(environment: Option<&str>, contexts: &[&str]) -> serde_json::Value {
        let contexts: Vec<String> = contexts.iter().map(ToString::to_string).collect();
        let mut value = state();
        select_in_json(
            &mut value,
            EnvSelection {
                environment,
                contexts: &contexts,
            },
        )
        .unwrap();
        value
    }

    #[test]
    fn defaults_apply_without_a_selection() {
        let value = select(None, &[]);
        assert_eq!(value["s3"]["bucket"], "dev");
        assert_eq!(value["s3"]["accessKeyId"]["name"], "READ_KEY");
        assert!(value["s3"].get("sessionToken").is_none());
        assert!(!contains_scoped(&value));
    }

    #[test]
    fn an_environment_and_a_context_each_pick_their_key() {
        let value = select(Some("production"), &["apply"]);
        assert_eq!(value["s3"]["bucket"], "prod");
        assert_eq!(value["s3"]["accessKeyId"]["name"], "WRITE_KEY");
        assert_eq!(value["s3"]["sessionToken"], "token");
    }

    #[test]
    fn two_active_contexts_with_a_key_each_conflict() {
        let mut value = json!({"a": {"cuenvScopedVar": true, "apply": "x", "plan": "y"}});
        let contexts = vec!["apply".to_string(), "plan".to_string()];
        let error = select_in_json(
            &mut value,
            EnvSelection {
                environment: None,
                contexts: &contexts,
            },
        )
        .unwrap_err();
        assert_eq!(error.contexts, ["apply", "plan"]);
    }

    #[test]
    fn passthrough_names_are_read_from_every_arm() {
        let mut names = Vec::new();
        passthrough_names(&state(), &mut names);
        names.sort();
        assert_eq!(names, ["READ_KEY", "WRITE_KEY"]);
        assert!(contains_scoped(&state()));
        assert!(!contains_scoped(&json!({"a": "b"})));
    }
}
