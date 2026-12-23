use super::*;
use serde_json::json;

fn project(value: serde_json::Value) -> Project {
    serde_json::from_value(value).unwrap()
}

#[test]
fn a_declared_environment_is_accepted() {
    let project = project(json!({
        "name": "web",
        "environments": {"production": {}, "staging": {}},
        "vars": {"URL": "x"},
    }));
    assert!(project.check_environment("production").is_ok());
    assert_eq!(project.declared_environments(), ["production", "staging"]);
}

#[test]
fn an_undeclared_environment_names_the_declared_ones() {
    let project = project(json!({
        "name": "web",
        "environments": {"production": {}},
        "vars": {"URL": "x"},
    }));
    let error = project.check_environment("prodution").unwrap_err();
    assert_eq!(
        error.to_string(),
        "environment 'prodution' is not declared in project 'web'; declared environments: production"
    );
}

#[test]
fn a_project_that_pulls_vars_must_declare_an_environment_to_select_it() {
    let project = project(json!({"name": "web", "vars": {"URL": "x"}}));
    let error = project.check_environment("production").unwrap_err();
    assert!(
        error
            .to_string()
            .ends_with("declare it under `environments`"),
        "{error}"
    );
}

#[test]
fn a_project_without_environments_or_vars_accepts_any_name() {
    let project = project(json!({"name": "web"}));
    assert!(project.check_environment("production").is_ok());
}

#[test]
fn the_environments_of_env_environment_count_as_declared() {
    let project = project(json!({
        "name": "web",
        "env": {"A": "a", "environment": {"production": {"A": "b"}}},
    }));
    assert!(project.check_environment("production").is_ok());
    assert!(project.check_environment("staging").is_err());
}
