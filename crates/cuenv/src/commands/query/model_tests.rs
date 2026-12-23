//! The JSON of `cuenv query`, and the JSON Schemas that describe it.

use super::model::{ProjectsOutput, TaskEntry, TasksOutput};
use schemars::{JsonSchema, schema_for};
use std::path::PathBuf;

fn schemas_directory() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/public/schemas")
}

/// The committed schema must be what the types derive. Set
/// `CUENV_UPDATE_QUERY_SCHEMAS=1` to rewrite the files after a change that
/// adds a field.
fn assert_committed_schema<T: JsonSchema>(file: &str) {
    let generated = serde_json::to_string_pretty(&schema_for!(T)).unwrap() + "\n";
    let path = schemas_directory().join(file);
    if std::env::var_os("CUENV_UPDATE_QUERY_SCHEMAS").is_some() {
        std::fs::create_dir_all(schemas_directory()).unwrap();
        std::fs::write(&path, &generated).unwrap();
    }
    let committed = std::fs::read_to_string(&path).unwrap_or_default();
    assert_eq!(
        committed, generated,
        "{file} is out of date: run the tests with CUENV_UPDATE_QUERY_SCHEMAS=1"
    );
}

#[test]
fn the_projects_schema_is_committed() {
    assert_committed_schema::<ProjectsOutput>("query-projects.v1.schema.json");
}

#[test]
fn the_tasks_schema_is_committed() {
    assert_committed_schema::<TasksOutput>("query-tasks.v1.schema.json");
}

#[test]
fn a_task_always_has_every_field() {
    let entry = TaskEntry {
        project: "app".into(),
        name: "checks".into(),
        path: ".".into(),
        kind: super::model::TaskKind::Group,
        labels: Vec::new(),
        depends_on: Vec::new(),
        inputs: Vec::new(),
        outputs: Vec::new(),
        cache_mode: None,
        hermetic: None,
        requires_arguments: false,
        description: None,
    };
    let json = serde_json::to_value(&entry).unwrap();
    let mut keys: Vec<_> = json.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "cacheMode",
            "dependsOn",
            "description",
            "hermetic",
            "inputs",
            "kind",
            "labels",
            "name",
            "outputs",
            "path",
            "project",
            "requiresArguments"
        ]
    );
    assert_eq!(json["kind"], "group");
    assert!(json["cacheMode"].is_null());
}
