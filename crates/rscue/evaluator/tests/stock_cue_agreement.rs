//! Programs where evaluation used to differ from stock CUE v0.18.0. Each test
//! states what stock CUE does with the program.
#![expect(
    clippy::expect_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]
use rscue_evaluator::{CueEvaluator, EvalOptions};
use rscue_export::export_json;

/// The JSON export of `src`, or the error it fails with.
fn export(src: &str) -> Result<serde_json::Value, String> {
    let out = CueEvaluator::new()
        .eval_source(src, &EvalOptions::default())
        .expect("eval_source failed");
    let json = export_json(&out.value).map_err(|error| error.to_string())?;
    Ok(serde_json::from_str(&json).expect("invalid json"))
}

#[test]
fn a_pattern_that_is_not_a_regexp_fails_the_fields_it_is_tried_against() {
    // Stock CUE: `a: invalid regexp: error parsing regexp: unexpected ): ...`
    let error = export(r#"a: {[=~"INVALID)"]: string, y: 17}"#).expect_err("must fail");
    assert!(error.contains("a.y") && error.contains("regex"), "{error}");
}

#[test]
fn a_pattern_that_is_not_a_regexp_is_not_an_error_while_no_field_meets_it() {
    // Stock CUE: `a: {}`; the pattern is only compiled when a label is tried.
    let value = export(r#"a: {[=~"INVALID)"]: string}"#).expect("no field meets the pattern");
    assert_eq!(value, serde_json::json!({"a": {}}));
}

#[test]
fn a_pattern_that_does_not_match_a_label_leaves_the_field_alone() {
    let value = export(r#"a: {[=~"^x"]: int, y: "text"}"#).expect("y is not matched");
    assert_eq!(value, serde_json::json!({"a": {"y": "text"}}));
    export(r#"a: {[=~"^y"]: int, y: "text"}"#).expect_err("y is matched");
}

#[test]
fn a_schema_given_to_a_builtin_keeps_its_optional_fields() {
    // Stock CUE: both are conflicts (`mismatched types bool and int`).
    for call in [
        r#"import "encoding/json"
v: json.Validate("{\"x\":true}", {x?: int})"#,
        r#"import "encoding/yaml"
v: yaml.Validate("x: true", {x?: int})"#,
        r#"import "encoding/json"
v: json.Validate("{\"a\":{\"x\":true}}", {a: {x?: int}})"#,
    ] {
        export(call).expect_err(call);
    }
    // `list.MatchN` counts the schema's mismatches: no element matches, so
    // asking for one match is false.
    let value = export(
        r#"import "list"
v: list.MatchN([{x: true}], 1, {x?: int})"#,
    )
    .expect("MatchN reports a bool");
    assert_eq!(value, serde_json::json!({"v": false}));
}

#[test]
fn an_optional_field_of_a_schema_still_accepts_matching_and_missing_data() {
    for call in [
        r#"import "encoding/json"
v: json.Validate("{\"x\":1}", {x?: int})"#,
        r#"import "encoding/json"
v: json.Validate("{}", {x?: int})"#,
    ] {
        let value = export(call).expect(call);
        assert_eq!(value, serde_json::json!({"v": true}), "{call}");
    }
}

#[test]
fn close_of_a_disjunction_closes_each_struct_of_it() {
    // Stock CUE: `out: 2 errors in empty disjunction`; the default `{}` is
    // closed, and the other arm, `0`, is not a struct.
    export(
        r#"_empty: close(*{} | 0)
out: _empty & {extra: "extra"}"#,
    )
    .expect_err("extra is not allowed by the closed default");
    // A struct that is allowed passes, and so does the non-struct arm.
    let value =
        export("a: close(*{x: 1} | 0)\nb: a & {x: 1}\nc: a & 0").expect("allowed values unify");
    assert_eq!(value["b"], serde_json::json!({"x": 1}));
    assert_eq!(value["c"], serde_json::json!(0));
}

#[test]
fn a_builtin_that_does_not_read_a_schema_passes_optional_bounded_fields_on() {
    // Stock CUE: `v: [{x?: int & >0}, {y: 1}]`.
    let value = export(
        r#"import "list"
v: list.Concat([[{x?: int & >0}], [{y: 1}]])"#,
    )
    .expect("an optional bounded field is not evaluated by list.Concat");
    assert_eq!(value, serde_json::json!({"v": [{}, {"y": 1}]}));
}
