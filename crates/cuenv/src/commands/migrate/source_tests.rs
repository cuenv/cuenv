//! Tests for finding the old `env` in CUE source.

use super::*;

fn find(text: &str) -> (SourceFile, Findings) {
    let source = SourceFile::parse(text.to_string()).expect("the file parses");
    let findings = source.find(&[]);
    (source, findings)
}

fn variables(findings: &Findings) -> Vec<(Arm, String, String)> {
    findings
        .env_decls
        .iter()
        .flat_map(|decl| decl.leaves.iter())
        .filter_map(|leaf| match leaf {
            Leaf::Variable {
                arm, name, value, ..
            } => Some((arm.clone(), name.clone(), value.clone())),
            Leaf::WholeContext { .. } => None,
        })
        .collect()
}

#[test]
fn reads_base_environment_and_context_arms() {
    let (_, findings) = find(
        r#"package cuenv

name: "p"

env: {
	A: "1"
	environment: production: B: "2"
	context: workload: C: "3"
	context: plan: environment: production: D: "4"
}
"#,
    );
    assert_eq!(findings.env_decls.len(), 1);
    assert_eq!(findings.env_decls[0].problems.len(), 0);
    let found = variables(&findings);
    assert_eq!(
        found,
        vec![
            (Arm::Base, "A".to_string(), "\"1\"".to_string()),
            (
                Arm::Environment("production".to_string()),
                "B".to_string(),
                "\"2\"".to_string()
            ),
            (
                Arm::Context {
                    name: "workload".to_string(),
                    environment: None
                },
                "C".to_string(),
                "\"3\"".to_string()
            ),
            (
                Arm::Context {
                    name: "plan".to_string(),
                    environment: Some("production".to_string())
                },
                "D".to_string(),
                "\"4\"".to_string()
            ),
        ]
    );
}

#[test]
fn unwraps_the_value_and_policies_form() {
    let (_, findings) = find(
        r#"package cuenv

env: TOKEN: {
	value: "secret"
	policies: [{allowTasks: ["deploy"]}]
}
"#,
    );
    let found = variables(&findings);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].1, "TOKEN");
    assert_eq!(found[0].2, "\"secret\"");
}

#[test]
fn keeps_the_comments_that_belong_to_a_variable() {
    let (_, findings) = find(
        r#"package cuenv

env: {
	// Where the API lives.
	API_URL: "https://example.com" // production
}
"#,
    );
    let Some(Leaf::Variable {
        comments, trailing, ..
    }) = findings.env_decls[0].leaves.first()
    else {
        panic!("one variable");
    };
    assert_eq!(comments, &vec!["// Where the API lives.".to_string()]);
    assert_eq!(trailing.as_deref(), Some("// production"));
}

#[test]
fn an_env_in_a_conditional_is_found_and_its_vars_are_hoisted() {
    let text = r#"package cuenv

if _own == _|_ {
	env: A: "1"
}
"#;
    let (_, findings) = find(text);
    assert_eq!(findings.env_decls.len(), 1);
    assert_eq!(
        findings.hoist_vars_at,
        Some(text.find("if _own").expect("present"))
    );
}

#[test]
fn an_unconditional_env_needs_no_hoisting() {
    let (_, findings) = find("package cuenv\n\nenv: A: \"1\"\n");
    assert_eq!(findings.hoist_vars_at, None);
}

#[test]
fn a_task_env_is_not_the_project_env() {
    let (_, findings) = find(
        r#"package cuenv

tasks: build: {
	command: "cargo"
	env: A: "1"
}
"#,
    );
    // `tasks.build.env` sits below `tasks`; only a file-level `env` is the project's.
    assert!(
        findings.env_decls.is_empty(),
        "found {:?}",
        findings.env_decls
    );
}

#[test]
fn finds_references_to_the_old_env() {
    let (_, findings) = find(
        r#"package cuenv

env: ACCOUNT: "x"
_account: env.ACCOUNT
_all: env
"#,
    );
    let names: Vec<Option<&str>> = findings
        .env_refs
        .iter()
        .map(|reference| reference.name.as_deref())
        .collect();
    assert_eq!(names, vec![Some("ACCOUNT"), None]);
}

#[test]
fn the_schema_import_is_found_or_planned() {
    let (_, with) =
        find("package cuenv\n\nimport \"github.com/cuenv/cuenv/schema\"\n\nenv: A: \"1\"\n");
    assert_eq!(with.schema_alias.as_deref(), Some("schema"));
    assert_eq!(with.import_at, None);

    let (_, aliased) =
        find("package cuenv\n\nimport s \"github.com/cuenv/cuenv/schema\"\n\nenv: A: \"1\"\n");
    assert_eq!(aliased.schema_alias.as_deref(), Some("s"));

    let text = "package cuenv\n\nenv: A: \"1\"\n";
    let (_, without) = find(text);
    assert_eq!(without.schema_alias.as_deref(), Some("schema"));
    assert_eq!(without.import_at, Some("package cuenv".len()));
}

#[test]
fn an_env_that_is_not_written_out_is_a_problem_with_a_line() {
    let (_, findings) = find("package cuenv\n\n_shared: {A: \"1\"}\nenv: _shared\n");
    let decl = &findings.env_decls[0];
    assert_eq!(decl.problems.len(), 1);
    assert_eq!(decl.problems[0].line, 4);
}

#[test]
fn unused_lets_are_removed_only_when_the_rewrite_orphaned_them() {
    let old = "package cuenv\n\n// Who may read it.\nlet _p = [1]\nlet _already_unused = 2\n\nenv: A: {value: \"x\", policies: _p}\n";
    let new = "package cuenv\n\n// Who may read it.\nlet _p = [1]\nlet _already_unused = 2\n\nvars: A: \"x\"\n".to_string();
    let (text, removed) = prune_unused_lets(old, new);
    assert_eq!(removed, vec!["_p".to_string()]);
    assert_eq!(
        text,
        "package cuenv\n\nlet _already_unused = 2\n\nvars: A: \"x\"\n"
    );
}

#[test]
fn a_syntax_error_is_reported_with_its_line() {
    let error = SourceFile::parse("package cuenv\n\nenv: {\n".to_string())
        .err()
        .expect("does not parse");
    assert!(error.starts_with("line "), "{error}");
}
