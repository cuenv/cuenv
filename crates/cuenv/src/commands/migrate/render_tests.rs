//! Tests for writing `vars` from the old `env`.

use super::*;
use crate::commands::migrate::source::SourceFile;

fn render(text: &str, scoped: &[&str]) -> Result<Rendered, Vec<Problem>> {
    let source = SourceFile::parse(text.to_string()).expect("the file parses");
    let findings = source.find(&[]);
    let scoped: BTreeSet<String> = scoped.iter().map(|name| (*name).to_string()).collect();
    let contexts = BTreeMap::new();
    vars_block(
        &findings.env_decls[0],
        &Render {
            schema: Some("schema"),
            scoped: &scoped,
            contexts: &contexts,
            infra: &BTreeMap::new(),
            splits: &BTreeMap::new(),
        },
    )
}

#[test]
fn plain_variables_become_plain_vars() {
    let rendered =
        render("package cuenv\n\nenv: {\n\tA: \"1\"\n\tB: 2\n}\n", &[]).expect("renders");
    assert_eq!(rendered.text, "vars: {\n\tA: \"1\"\n\tB: 2\n}");
    assert_eq!(rendered.notes.len(), 0);
}

#[test]
fn an_environment_arm_makes_the_variable_scoped_and_declares_the_environment() {
    let rendered = render(
        "package cuenv\n\nenv: {\n\tURL: \"http://localhost\"\n\tenvironment: production: URL: \"https://example.com\"\n}\n",
        &[],
    )
    .expect("renders");
    assert!(
        rendered.text.contains("URL: schema.#Scoped & {"),
        "{}",
        rendered.text
    );
    assert!(rendered.text.contains("default: \"http://localhost\""));
    assert!(
        rendered
            .text
            .contains("production: \"https://example.com\"")
    );
    assert!(rendered.text.contains("environments: {production: {}}"));
}

#[test]
fn a_variable_scoped_elsewhere_is_scoped_here_too() {
    let rendered = render("package cuenv\n\nenv: A: \"1\"\n", &["A"]).expect("renders");
    assert!(
        rendered.text.contains("A: schema.#Scoped & {"),
        "{}",
        rendered.text
    );
    assert!(rendered.text.contains("default: \"1\""));
}

#[test]
fn policies_are_dropped_from_the_value() {
    let rendered = render(
        "package cuenv\n\nenv: A: {\n\tvalue:    \"x\"\n\tpolicies: [{allowTasks: [\"t\"]}]\n}\n",
        &[],
    )
    .expect("renders");
    assert_eq!(rendered.text, "vars: {\n\tA: \"x\"\n}");
}

#[test]
fn a_name_that_is_not_an_identifier_is_quoted() {
    assert_eq!(label("PLAIN_NAME"), "PLAIN_NAME");
    assert_eq!(label("with-dash"), "\"with-dash\"");
    assert_eq!(label("1abc"), "\"1abc\"");
}

#[test]
fn needing_scoped_without_the_schema_import_is_a_problem() {
    let source = SourceFile::parse("package cuenv\n\nenv: A: \"1\"\n".to_string()).expect("parses");
    let findings = source.find(&[]);
    let scoped: BTreeSet<String> = ["A".to_string()].into();
    let contexts = BTreeMap::new();
    let result = vars_block(
        &findings.env_decls[0],
        &Render {
            schema: None,
            scoped: &scoped,
            contexts: &contexts,
            infra: &BTreeMap::new(),
            splits: &BTreeMap::new(),
        },
    );
    let Err(problems) = result else {
        panic!("a problem");
    };
    assert!(
        problems[0]
            .message
            .contains("does not import the cuenv schema")
    );
}
