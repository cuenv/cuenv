//! Unification is associative and commutative. Check each order against the
//! expected value even on machines without a Go CUE installation.
#![expect(
    clippy::unwrap_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]
use rscue_conformance::oracle::DiffOracleCompareOutcomesArgs;
use rscue_conformance::runner::TestCaseInputTxtarArgs;
use rscue_conformance::{
    CueCommand, DiffOracle, GoCueOracle, RscueEvalRunner, TestCaseInput, TestCaseRunner,
    TxtarArchive,
};
use serde_json::{Value, json};

#[expect(
    clippy::needless_pass_by_value,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn check_orders(parts: [&str; 3], separator: &str, expected: Value) {
    let runner = RscueEvalRunner::new();
    let oracle = GoCueOracle::discover();
    let compare_go = oracle.version().is_ok();
    for order in [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ] {
        let source = order.map(|i| parts[i]).join(separator);
        let archive = TxtarArchive::parse(&format!("-- in.cue --\n{source}\n"));
        let case = TestCaseInput::txtar(TestCaseInputTxtarArgs {
            id: &source,
            archive,
            section: "out/json",
            command: CueCommand::ExportJson,
        });
        let result = runner.run_case(&case).unwrap();
        assert!(result.passed, "{source}\n{}", result.stderr);
        assert_eq!(
            serde_json::from_str::<Value>(&result.stdout).unwrap(),
            expected,
            "{source}"
        );
        if compare_go {
            let reference = oracle.run_reference(&case).unwrap();
            let diff = oracle.compare_outcomes(DiffOracleCompareOutcomesArgs {
                case_id: &source,
                command: case.command,
                candidate: &result,
                reference: &reference,
            });
            assert!(diff.matches, "{source}\n{diff:?}");
        }
    }
}

#[test]
fn conditional_fields_in_any_declaration_order() {
    check_orders(
        ["a: true\nb?: int", "if a {b: 1}", "if b == 1 {c: 2}"],
        "\n",
        json!({"a": true, "b": 1, "c": 2}),
    );
}

#[test]
fn conditional_fields_across_struct_conjuncts() {
    check_orders(
        [
            "{b?: int, if b == 1 {c: 2}}",
            "{if true {b: 1}}",
            "{b?: >0}",
        ],
        " & ",
        json!({"b": 1, "c": 2}),
    );
}

#[test]
fn guard_observes_the_final_value_over_a_default() {
    check_orders(
        ["b: *0 | 1", "if true {b: 1}", "if b == 0 {stale: true}"],
        "\n",
        json!({"b": 1}),
    );
}

#[test]
fn unification_narrows_defaults_in_any_order() {
    check_orders(["(*1 | 2)", "int", ">1"], " & ", json!(2));
}

#[test]
fn reference_cycle_with_a_concrete_value() {
    check_orders(
        ["a: b", "b: c", "c: a & 4"],
        "\n",
        json!({"a": 4, "b": 4, "c": 4}),
    );
}

#[test]
fn sibling_contributes_to_iteration_source() {
    // cue-lang/cue#4098: all three paths start with a, but only the write
    // to a.items must precede the loop.
    check_orders(
        [
            "a: {flag: true, items: [string]: string, results: [string]: int}",
            "if a.flag {a: items: item: \"data\"}",
            "for k, v in a.items {a: results: (k): 2}",
        ],
        "\n",
        json!({"a": {"flag": true, "items": {"item": "data"}, "results": {"item": 2}}}),
    );
}

#[test]
fn guard_reads_through_a_let_and_an_intermediate_field() {
    check_orders(
        [
            "b?: int\nlet B = b == 1\nenabled: B",
            "if true {b: 1}",
            "if enabled {c: 2}",
        ],
        "\n",
        json!({"enabled": true, "b": 1, "c": 2}),
    );
}

#[test]
fn dynamic_label_depends_on_a_conditional_field() {
    check_orders(
        [
            "name?: string",
            "(name): 1",
            "if true {name: \"generated\"}",
        ],
        "\n",
        json!({"name": "generated", "generated": 1}),
    );
}

#[test]
fn multiple_yields_wait_for_a_sibling() {
    check_orders(
        [
            "b?: int",
            "for v in [\"x\", \"y\"] {if b == 1 {(v): v}}",
            "if true {b: 1}",
        ],
        "\n",
        json!({"b": 1, "x": "x", "y": "y"}),
    );
}

#[test]
fn retry_guard_after_a_computed_label_is_installed() {
    check_orders(
        [
            "b?: int\nkey: \"b\"",
            "if b == 1 {c: 2}",
            "if true {(key): 1}",
        ],
        "\n",
        json!({"key": "b", "b": 1, "c": 2}),
    );
}

#[test]
fn test_absence_after_expanding_siblings() {
    check_orders(
        ["b?: int", "if b == _|_ {missing: true}", "if true {b: 1}"],
        "\n",
        json!({"b": 1}),
    );
    check_orders(
        ["a: true\nb?: int", "if a != _|_ {b: 1}", "if b == 1 {c: 2}"],
        "\n",
        json!({"a": true, "b": 1, "c": 2}),
    );
}

#[test]
fn clause_and_nested_guards_observe_a_narrowed_default() {
    for body in [
        r#"for v in ["x", "y"] {if b == 1 {(v): v}}"#,
        r#"for v in ["x", "y"] if b == 1 {(v): v}"#,
    ] {
        check_orders(
            ["b: *0 | 1", body, "if true {b: 1}"],
            "\n",
            json!({"b": 1, "x": "x", "y": "y"}),
        );
    }
}

#[test]
fn nested_guard_produces_a_field() {
    check_orders(
        ["b: *0 | 1", "if b == 1 {c: 2}", "if true {if true {b: 1}}"],
        "\n",
        json!({"b": 1, "c": 2}),
    );
}

#[test]
fn computed_label_observes_a_narrowed_default() {
    check_orders(
        [
            r#"name: *"before" | "after""#,
            "(name): true",
            r#"if true {name: "after"}"#,
        ],
        "\n",
        json!({"name": "after", "after": true}),
    );
}

#[test]
fn indirect_guard_producers_can_also_read_local_fields() {
    check_orders(
        [
            "b: *0 | 1\nflag: true",
            "if flag {if true {b: 1}}",
            "if b == 1 {c: 2}",
        ],
        "\n",
        json!({"b": 1, "c": 2, "flag": true}),
    );
}

#[test]
fn selector_follows_a_guard_dependency_inside_a_literal() {
    for guard in ["cfg.ok", r#"cfg["ok"]"#] {
        check_orders(
            [
                "b: *0 | 1\nflag: true\ncfg: {ok: b == 1}",
                "if flag {b: 1}",
                &format!("if {guard} {{c: 2}}"),
            ],
            "\n",
            json!({"b": 1, "c": 2, "flag": true, "cfg": {"ok": true}}),
        );
    }
}

#[test]
fn embedded_default_can_select_from_its_parent() {
    // cue-lang/cue#4339
    check_orders(
        [
            "_withExtra: extra: out.one",
            "out: {*_withExtra | {}, one: 1}",
            "out: {enable: *true | false, if enable {}}",
        ],
        "\n",
        json!({"out": {"extra": 1, "one": 1, "enable": true}}),
    );
}

#[test]
fn guard_can_read_a_shared_definition_on_the_stack() {
    // cue-lang/cue#4520 (onStack)
    check_orders(
        [
            "#P: {v: 1, a: q.x}",
            "p: #P",
            "q: {m: p, if m.v == 1 {x: 1}}",
        ],
        "\n",
        json!({"p": {"v": 1, "a": 1}, "q": {"m": {"v": 1, "a": 1}, "x": 1}}),
    );
}

#[test]
fn same_shape_disjuncts_keep_distinct_field_constraints() {
    for alternatives in [
        r#"{t!: "a", out: 1} | {t!: "b", out: 2}"#,
        r#"{t!: "b", out: 2} | {t!: "a", out: 1}"#,
    ] {
        check_orders(
            [&format!("#T: {alternatives}"), "v: #T", r#"v: t: "b""#],
            "\n",
            json!({"v": {"t": "b", "out": 2}}),
        );
    }
}

#[test]
fn recursive_disjunction_in_either_declaration_order() {
    // cue-lang/cue#4475. Check both the direct and wrapped forms.
    let arms = r#"{t!: "leaf", out: {}} | {t!: "r", out: next: (#T & {t: "leaf"}).out}"#;
    for def in [format!("#T: {arms}"), format!("#T: {{ {arms} }}")] {
        check_orders(
            [&def, r#"out: (#T & {t: "r"}).out"#, "read: out.next"],
            "\n",
            json!({"out": {"next": {}}, "read": {}}),
        );
    }
}

#[test]
fn self_guard_waits_for_a_sibling() {
    for guard in ["self.b", "__self.b", "R.b"] {
        let declarations = if guard == "R.b" {
            "b: *0 | 1\nflag: true\nlet R = self"
        } else {
            "b: *0 | 1\nflag: true"
        };
        check_orders(
            [
                declarations,
                "if flag {b: 1}",
                &format!("if {guard} == 1 {{c: 2}}"),
            ],
            "\n",
            json!({"b": 1, "flag": true, "c": 2}),
        );
    }
}

#[test]
fn list_element_can_read_the_previous_iteration() {
    // cue-lang/cue#4474. The second iteration embeds the previous result.
    check_orders(
        [
            r#"seed: {st: "A"}"#,
            r#"list: [seed, for i in [0, 1] {let prev = list[i], if prev.st == "B" {prev}, st: "B"}]"#,
            "read: list[2].st",
        ],
        "\n",
        json!({"seed": {"st":"A"}, "list": [{"st":"A"}, {"st":"B"}, {"st":"B"}], "read": "B"}),
    );
}

#[test]
fn empty_refinement_retains_referenced_definition_fields() {
    // Reduced from cue-lang/cue#4533.
    check_orders(
        [
            "#Config: {pod: _}",
            "#Workload: {#config: #Config, let L = #config & {pod: {k: 1}}, out: L.pod}",
            "x: (#Workload & {#config: {}}).out",
        ],
        "\n",
        json!({"x": {"k": 1}}),
    );
}

#[test]
fn definition_refinements_are_order_independent() {
    check_orders(
        ["#B: {x: 1, y?: int}\nout: #C", "#C: #B", "#C: {y: 2}"],
        "\n",
        json!({"out": {"x": 1, "y": 2}}),
    );
    check_orders(
        ["#B: {x: 1}\nout: #C", "#C: #B...", "#C: {y: 2}"],
        "\n",
        json!({"out": {"x": 1, "y": 2}}),
    );
}
