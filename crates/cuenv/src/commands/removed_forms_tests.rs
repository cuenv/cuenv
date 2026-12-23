use super::*;
use cuenv_core::Error;
use std::path::Path;

fn failed(message: &str) -> Error {
    Error::cue_parse(Path::new("."), message)
}

fn module_with(file: &str, text: &str) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join(file), text).unwrap();
    root
}

#[test]
fn a_policy_form_names_its_rewrite() {
    let root = module_with(
        "env.cue",
        "vars: FOO: {value: \"x\", policies: [{allowTasks: [\"a\"]}]}\n",
    );
    let error = explain_removed_forms(
        Some(root.path()),
        failed(
            "No instances could be evaluated:\n.: vars.FOO: conflicting values struct and string:\n      ./env.cue:1:7",
        ),
    );
    let text = error.to_string();
    assert!(text.contains("`{ value, policies }`"), "{text}");
    assert!(text.contains("NAME: vars.NAME"), "{text}");
    assert!(text.contains("cuenv migrate env"), "{text}");
    assert!(
        text.contains("conflicting values"),
        "the CUE error stays: {text}"
    );
}

#[test]
fn a_policy_form_is_found_in_a_task_env_too() {
    let root = module_with(
        "env.cue",
        "tasks: build: env: FOO: {value: \"x\", policies: [{allowExec : [\"a\"]}]}\n",
    );
    let error = explain_removed_forms(
        Some(root.path()),
        failed(
            ".: tasks.build.env.FOO.value: explicit error (_|_ literal) in source:\n      ./env.cue:1:7",
        ),
    );
    assert!(
        error.to_string().contains("`{ value, policies }`"),
        "{error}"
    );
}

#[test]
fn a_list_form_script_dirs_names_its_rewrite() {
    let error = explain_removed_forms(
        None,
        failed(
            ".: scriptDirs: conflicting values struct and list (mismatched types):\n      ./env.cue:8:1",
        ),
    );
    let text = error.to_string();
    assert!(
        text.contains("`scriptDirs` is a map keyed by directory"),
        "{text}"
    );
    assert!(text.contains("cuenv migrate env"), "{text}");
}

#[test]
fn a_task_filter_context_names_its_rewrite() {
    for message in [
        ".: contexts.plan: undefined field '#TaskFilter':\n      ./env.cue:8:17",
        ".: contexts.plan.name: field not allowed:\n      ./env.cue:8:17",
        "│ .: contexts.plan.labels: field not allowed:",
    ] {
        let text = explain_removed_forms(None, failed(message)).to_string();
        assert!(text.contains("`#TaskFilter`"), "{message}: {text}");
    }
}

#[test]
fn an_unrelated_failure_is_left_alone() {
    let root = module_with("env.cue", "vars: FOO: {value: 1}\n");
    for message in [
        ".: vars.FOO: conflicting values struct and string:\n      ./env.cue:1:7",
        ".: contexts.plan.consumer: field not allowed:",
        ".: tasks.scriptDirs: conflicting values struct and list:",
    ] {
        let before = failed(message).to_string();
        let after = explain_removed_forms(Some(root.path()), failed(message)).to_string();
        assert_eq!(before, after);
    }
    let not_an_evaluation = Error::configuration("scriptDirs: conflicting values struct and list");
    assert_eq!(
        explain_removed_forms(None, not_an_evaluation).to_string(),
        Error::configuration("scriptDirs: conflicting values struct and list").to_string()
    );
}
