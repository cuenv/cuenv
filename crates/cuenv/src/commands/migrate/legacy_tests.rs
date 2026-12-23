//! Tests for reading the old `env` and deciding who received what.

use super::*;
use serde_json::json;

fn task(name: &str, command: &str) -> TaskInfo {
    TaskInfo {
        path: vec![Segment::Key(name.to_string())],
        name: name.to_string(),
        command: Some(command.to_string()),
        labels: Vec::new(),
        own_env: Vec::new(),
        env: serde_json::Map::new(),
    }
}

fn consumer(kind: ConsumerKind, name: &str) -> Consumer {
    Consumer {
        kind,
        name: name.to_string(),
    }
}

fn pulls(env: &Value, tasks: &[TaskInfo], who: &Consumer) -> Vec<String> {
    let legacy = LegacyEnv::parse(env).expect("the env parses");
    let contexts = BTreeMap::new();
    Scope {
        env: &legacy,
        contexts: &contexts,
        tasks,
    }
    .delivery(who)
    .pulls
}

#[test]
fn a_plain_value_reaches_every_consumer() {
    let env = json!({"NAME": "value"});
    let tasks = [task("build", "cargo")];
    for who in [
        consumer(ConsumerKind::Task, "build"),
        consumer(ConsumerKind::Shell, ""),
        consumer(ConsumerKind::Service, "api"),
        consumer(ConsumerKind::Exec, "anything"),
    ] {
        assert_eq!(pulls(&env, &tasks, &who), vec!["NAME".to_string()]);
    }
}

#[test]
fn allow_tasks_covers_the_task_its_children_and_sequence_items() {
    let env = json!({
        "TOKEN": {"value": "secret", "policies": [{"allowTasks": ["deploy"]}]},
    });
    let tasks = [
        task("deploy", "wrangler"),
        task("deploy.main", "wrangler"),
        task("deploy[0]", "wrangler"),
        task("build", "cargo"),
    ];
    for name in ["deploy", "deploy.main", "deploy[0]"] {
        assert_eq!(
            pulls(&env, &tasks, &consumer(ConsumerKind::Task, name)),
            vec!["TOKEN".to_string()],
            "{name} is allowed"
        );
    }
    assert!(pulls(&env, &tasks, &consumer(ConsumerKind::Task, "build")).is_empty());
    assert!(pulls(&env, &tasks, &consumer(ConsumerKind::Shell, "")).is_empty());
    assert!(pulls(&env, &tasks, &consumer(ConsumerKind::Service, "api")).is_empty());
}

#[test]
fn allow_exec_names_the_commands_that_receive_the_variable() {
    let env = json!({
        "TOKEN": {"value": "secret", "policies": [{"allowExec": ["terraform"]}]},
    });
    assert_eq!(
        pulls(&env, &[], &consumer(ConsumerKind::Exec, "terraform")),
        vec!["TOKEN".to_string()]
    );
    assert!(pulls(&env, &[], &consumer(ConsumerKind::Exec, "ls")).is_empty());
    assert!(pulls(&env, &[], &consumer(ConsumerKind::Task, "build")).is_empty());
}

#[test]
fn infrastructure_actions_are_reported_when_a_policy_limits_them() {
    let env = json!({
        "TOKEN": {"value": "secret", "policies": [{"allowInfrastructure": ["plan"]}]},
    });
    let legacy = LegacyEnv::parse(&env).expect("the env parses");
    let contexts = BTreeMap::new();
    let delivery = Scope {
        env: &legacy,
        contexts: &contexts,
        tasks: &[],
    }
    .delivery(&consumer(ConsumerKind::Infrastructure, ""));
    assert_eq!(delivery.pulls, vec!["TOKEN".to_string()]);
    assert_eq!(delivery.notes.len(), 1);
    assert!(delivery.notes[0].contains("limited to some infrastructure actions"));
}

#[test]
fn environments_are_listed_once_and_sorted() {
    let env = json!({
        "A": "1",
        "environment": {
            "production": {"A": "2", "B": "3"},
            "staging": {"B": "4"},
        },
    });
    let legacy = LegacyEnv::parse(&env).expect("the env parses");
    assert_eq!(legacy.environments(), vec!["production", "staging"]);
    assert_eq!(legacy.names(), vec!["A", "B"]);
}

#[test]
fn resolve_picks_the_environment_over_the_base() {
    let env = json!({
        "A": "base",
        "environment": {"production": {"A": "prod"}},
    });
    let legacy = LegacyEnv::parse(&env).expect("the env parses");
    let contexts = BTreeMap::new();
    let scope = Scope {
        env: &legacy,
        contexts: &contexts,
        tasks: &[],
    };
    let who = consumer(ConsumerKind::Shell, "");
    assert_eq!(scope.resolve(&who, None)["A"], json!("base"));
    assert_eq!(scope.resolve(&who, Some("production"))["A"], json!("prod"));
    assert_eq!(scope.resolve(&who, Some("staging"))["A"], json!("base"));
}

#[test]
fn a_task_filter_context_applies_to_the_tasks_it_matches() {
    let env = json!({
        "context": {"sandbox": {"HOME_DIR": "/scratch"}},
    });
    let contexts = parse_contexts(Some(&json!({
        "sandbox": {"name": "nix.*"},
    })));
    let legacy = LegacyEnv::parse(&env).expect("the env parses");
    let tasks = [task("nixBuild", "nix"), task("build", "cargo")];
    let scope = Scope {
        env: &legacy,
        contexts: &contexts,
        tasks: &tasks,
    };
    assert_eq!(
        scope
            .delivery(&consumer(ConsumerKind::Task, "nixBuild"))
            .pulls,
        vec!["HOME_DIR".to_string()]
    );
    assert!(
        scope
            .delivery(&consumer(ConsumerKind::Task, "build"))
            .pulls
            .is_empty()
    );
}

#[test]
fn leaf_tasks_walk_groups_and_sequences() {
    let tasks = json!({
        "build": {"command": "cargo", "labels": ["ci"], "env": {"A": "1"}},
        "deploy": {"type": "group", "main": {"command": "wrangler"}},
        "release": [{"command": "a"}, {"command": "b"}],
    });
    let found = leaf_tasks(Some(&tasks));
    let names: Vec<&str> = found.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        names,
        vec!["build", "deploy.main", "release[0]", "release[1]"]
    );
    assert_eq!(found[0].own_env, vec!["A".to_string()]);
    assert_eq!(found[0].labels, vec!["ci".to_string()]);
}
