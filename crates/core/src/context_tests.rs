use super::*;
use serde_json::from_value;

fn facts(ci: Option<CiFacts>) -> Facts {
    Facts {
        ci,
        user_name: Some("Ada".to_string()),
        user_email: Some("ada@example.com".to_string()),
        host_os: "linux".to_string(),
        host_arch: "x86_64".to_string(),
        host_name: Some("workstation".to_string()),
        branch: Some("main".to_string()),
    }
}

fn pull_request() -> CiFacts {
    CiFacts {
        provider: "github".to_string(),
        event: Some("pull_request".to_string()),
        reference: Some("refs/pull/1/merge".to_string()),
        actor: Some("ada".to_string()),
    }
}

fn definition(filter: Value) -> When {
    from_value(filter).unwrap()
}

fn definitions(filters: &[(&str, Value)]) -> HashMap<String, When> {
    filters
        .iter()
        .map(|(name, filter)| ((*name).to_string(), definition(filter.clone())))
        .collect()
}

fn plan_and_apply() -> HashMap<String, When> {
    definitions(&[
        ("plan", json!({"infrastructure": "plan"})),
        ("apply", json!({"infrastructure": "apply|import|destroy"})),
    ])
}

#[test]
fn ci_facts_are_absent_outside_ci() {
    assert_eq!(CiFacts::from_variables(|_| None), None);
    assert_eq!(
        CiFacts::from_variables(|name| (name == "CI").then(|| "false".to_string())),
        None
    );
}

#[test]
fn ci_facts_read_github_variables() {
    let ci = CiFacts::from_variables(|name| match name {
        "GITHUB_ACTIONS" => Some("true".to_string()),
        "GITHUB_EVENT_NAME" => Some("pull_request".to_string()),
        "GITHUB_REF" => Some("refs/pull/1/merge".to_string()),
        "GITHUB_ACTOR" => Some("ada".to_string()),
        _ => None,
    });
    assert_eq!(ci, Some(pull_request()));
}

#[test]
fn ci_facts_name_an_unrecognised_provider_unknown() {
    let ci = CiFacts::from_variables(|name| (name == "CI").then(|| "true".to_string())).unwrap();
    assert_eq!(ci.provider, "unknown");
    assert_eq!(ci.event, None);
}

#[test]
fn document_has_every_fact_for_every_consumer() {
    let document = facts(None).document(Consumer::Task);
    assert_eq!(document["consumer"], "task");
    assert_eq!(document["exec"], Value::Null);
    assert_eq!(document["infrastructure"], Value::Null);
    assert_eq!(document["ci"], Value::Null);
    assert_eq!(document["user"]["email"], "ada@example.com");
    assert_eq!(document["vcs"]["branch"], "main");

    let document = facts(Some(pull_request()))
        .document(Consumer::Infrastructure(InfrastructurePolicyAction::Plan));
    assert_eq!(document["consumer"], "infrastructure");
    assert_eq!(document["infrastructure"], "plan");
    assert_eq!(document["ci"]["event"], "pull_request");
    assert_eq!(document["ci"]["ref"], "refs/pull/1/merge");
}

fn active(filter: Value, facts: &Facts, consumer: Consumer<'_>) -> bool {
    let definitions = definitions(&[("context", filter)]);
    !active_contexts(&definitions, facts, consumer)
        .unwrap()
        .is_empty()
}

#[test]
fn a_string_must_match_the_whole_value() {
    let local = facts(None);
    for (filter, program, expected) in [
        ("bun", "bun", true),
        ("bun", "bunx", false),
        ("bun", "ubuntu", false),
        ("bun.*", "bunx", true),
        ("bun|bunx", "bunx", true),
        ("^bun$", "bun", true),
        ("g\\+\\+", "g++", true),
    ] {
        assert_eq!(
            active(json!({"exec": filter}), &local, Consumer::Exec(program)),
            expected,
            "{filter} against {program}"
        );
    }
}

#[test]
fn a_when_matches_the_facts_it_names() {
    let local_task = (facts(None), Consumer::Task);
    let ci_exec = (facts(Some(pull_request())), Consumer::Exec("wrangler"));
    let cases = [
        (json!({"ci": null}), true, false),
        (json!({"consumer": "task"}), true, false),
        (json!({"consumer": "task|exec"}), true, true),
        (json!({"exec": null}), true, false),
        (json!({"exec": "wrangler"}), false, true),
        (json!({"ci": {"event": "pull_request"}}), false, true),
        (json!({"ci": {"event": "push"}}), false, false),
        (
            json!({"ci": {"provider": "github"}, "exec": "w.*"}),
            false,
            true,
        ),
        (json!({"user": {"email": ".*@example\\.com"}}), true, true),
        (
            json!({"vcs": {"branch": "main"}, "host": {"os": "linux"}}),
            true,
            true,
        ),
        (json!({"vcs": {"branch": null}}), false, false),
    ];
    for (filter, expect_local_task, expect_ci_exec) in cases {
        assert_eq!(
            active(filter.clone(), &local_task.0, local_task.1),
            expect_local_task,
            "{filter}"
        );
        assert_eq!(
            active(filter.clone(), &ci_exec.0, ci_exec.1),
            expect_ci_exec,
            "{filter}"
        );
    }
}

#[test]
fn active_contexts_are_sorted() {
    let mut definitions = plan_and_apply();
    definitions.insert("aLocal".to_string(), definition(json!({"ci": null})));
    assert_eq!(
        active_contexts(
            &definitions,
            &facts(None),
            Consumer::Infrastructure(InfrastructurePolicyAction::Apply)
        )
        .unwrap(),
        ["aLocal", "apply"]
    );
}

#[test]
fn an_invalid_filter_is_an_error() {
    for (filter, expected) in [
        (json!({"tsak": "deploy"}), "`tsak` is not a fact"),
        (json!({"ci": {"evnt": "push"}}), "`ci.evnt` is not a fact"),
        (
            json!({"exec": {"name": "bun"}}),
            "`exec.name` is not a fact",
        ),
        (json!({"exec": "("}), "is not a valid regular expression"),
        // Would otherwise close the anchoring group and match everything.
        (
            json!({"exec": "deploy)|(.*"}),
            "is not a valid regular expression",
        ),
        (
            json!({"infrastructure": "aply"}),
            "`aply` matches no value of `infrastructure`",
        ),
        (
            json!({"consumer": "tasks"}),
            "`tasks` matches no value of `consumer`",
        ),
        (json!({"host": {"os": 1}}), "`host.os` must be a string"),
        (json!({}), "the filter is empty"),
    ] {
        let mut definitions = plan_and_apply();
        definitions.insert("typo".to_string(), definition(filter));
        let error = validate(&definitions).unwrap_err().to_string();
        assert!(error.contains("contexts.typo:"), "{error}");
        assert!(error.contains(expected), "{error}");
    }
}

#[test]
fn facts_are_read_from_the_repository_without_running_git() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    gix::init(directory.path()).expect("a repository");
    let git = directory.path().join(".git");
    std::fs::write(git.join("HEAD"), "ref: refs/heads/feature/contexts\n").expect("HEAD");
    std::fs::write(
        git.join("config"),
        "[core]\n\trepositoryformatversion = 0\n[user]\n\tname = Ada\n\temail = ada@example.com\n",
    )
    .expect("config");

    let facts = temp_env::with_var("PATH", Some(""), || Facts::detect(directory.path()));

    assert_eq!(facts.user_name.as_deref(), Some("Ada"));
    assert_eq!(facts.user_email.as_deref(), Some("ada@example.com"));
    assert_eq!(facts.branch.as_deref(), Some("feature/contexts"));
    #[cfg(unix)]
    assert!(facts.host_name.is_some());
}

#[test]
fn a_directory_outside_a_repository_has_no_git_facts() {
    let directory = tempfile::tempdir().expect("a temporary directory");

    let facts = temp_env::with_var("GIT_CEILING_DIRECTORIES", directory.path().parent(), || {
        Facts::detect(directory.path())
    });

    assert_eq!(facts.branch, None);
}
