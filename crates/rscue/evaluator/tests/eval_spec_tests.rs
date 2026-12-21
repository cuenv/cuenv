//! Tests.
#![expect(
    clippy::expect_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]
use rscue_core::{BottomKind, MemoryFileSystem, ValueKind, ValueView};
use rscue_evaluator::engine::{CueEvalEngineNewArgs, CueEvalEngineRegisterPackageArgs};
use rscue_evaluator::session::{CueEvaluatorEvalFsArgs, Promote};
use rscue_evaluator::{
    CueEvaluator, CueSubsumer, EvalArena, EvalOptions, Subsumer, VertexValue, translate_re2_pattern,
};
use rscue_export::{export_cue, export_json, export_yaml};
use rscue_hir::CompileFileArgs;
use std::path::Path;

fn eval_src(src: &str) -> rscue_evaluator::EvalOutput {
    CueEvaluator::new()
        .eval_source(src, &EvalOptions::default())
        .expect("eval_source failed")
}

fn eval_json(src: &str) -> serde_json::Value {
    let out = eval_src(src);
    let json = export_json(&out.value).expect("export_json failed");
    serde_json::from_str(&json).expect("invalid json")
}

#[test]
fn lattice_scalars_and_numeric_disjointness() {
    let j = eval_json(
        r#"
        n: null
        b: true
        i: 42
        f: 2.75
        s: "hello"
        bs: 'abc'
        sum_i: 10 + 32
        sum_f: 10 + 2.5
        div_exact: 4 / 2
        div_frac: 1 / 2
        eq_num: 1 == 1.0
        "#,
    );
    assert_eq!(j["n"], serde_json::json!(null));
    assert_eq!(j["b"], serde_json::json!(true));
    assert_eq!(j["i"], serde_json::json!(42));
    assert_eq!(j["f"], serde_json::json!(2.75));
    assert_eq!(j["s"], serde_json::json!("hello"));
    assert_eq!(j["bs"], serde_json::json!("YWJj"));
    assert_eq!(j["sum_i"], serde_json::json!(42));
    assert_eq!(j["sum_f"], serde_json::json!(12.5));
    assert_eq!(j["div_exact"], serde_json::json!(2));
    assert_eq!(j["div_frac"], serde_json::json!(0.5));
    assert_eq!(j["eq_num"], serde_json::json!(true));

    // int & float are disjoint!
    let conflict = eval_src("x: 1 & 1.0");
    let x = conflict.value.lookup_field("x").unwrap();
    assert_eq!(x.kind(), ValueKind::Bottom);
    assert_eq!(x.bottom_info().unwrap().kind, BottomKind::Conflict);

    // int & number == int, float & number == float
    let num_ok = eval_json("a: 1 & number, b: 1.0 & number");
    assert_eq!(num_ok["a"], serde_json::json!(1));
    assert_eq!(num_ok["b"], serde_json::json!(1.0));
}

#[test]
fn bounds_simplification_and_float_promotion() {
    let j = eval_json(
        r#"
        a1: >=1 & <=5 & 3
        a2: >=0 & <=7 & >=3 & <=10 & 5
        s1: >="d" & <="z" & "e"
        n1: !=null & 1
        r1: =~"^[a-z]+$" & "hello"
        r2: !~"bad" & "good"
        re2_v: !~"^[\\s\\v\\pZ\\x{85}]|[\\s\\v\\pZ\\x{85}]$" & "clean"
        "#,
    );
    assert_eq!(j["a1"], serde_json::json!(3));
    assert_eq!(j["a2"], serde_json::json!(5));
    assert_eq!(j["s1"], serde_json::json!("e"));
    assert_eq!(j["n1"], serde_json::json!(1));
    assert_eq!(j["r1"], serde_json::json!("hello"));
    assert_eq!(j["r2"], serde_json::json!("good"));
    assert_eq!(j["re2_v"], serde_json::json!("clean"));

    // RE2 translator check
    assert_eq!(
        translate_re2_pattern(r"^[\s\v\pZ\x{85}]$").as_ref(),
        r"^[\s\x0B\p{Z}\x{85}]$"
    );

    // Conflicting bounds
    for bad in [
        "x: >3 & <3",
        "x: >=3 & <3",
        "x: int & >=1.1 & <=1.3",
        "x: !=3 & \"hi\"",
        "x: =~\"a\" & 'a'",
        "x: !=null & null",
        "x: >=1 & <=5 & 6",
    ] {
        let out = eval_src(bad);
        let x = out.value.lookup_field("x").unwrap();
        assert_eq!(x.kind(), ValueKind::Bottom, "expected bottom for {bad}");
    }

    // Default Go CUE v0.18.0 mode: 2 & >1.0 & <3.0 -> 2 (int)
    let out_v18 = eval_src("x: 2 & >1.0 & <3.0");
    let x18 = out_v18.value.lookup_field("x").unwrap();
    assert_eq!(x18.kind(), ValueKind::Int);

    // Spec float promotion mode: 2 & >1.0 & <3.0 -> 2.0 (float)
    let out_spec = CueEvaluator::new()
        .eval_source(
            "x: 2 & >1.0 & <3.0",
            &EvalOptions::default().with_promote_float_bounds(Promote::Yes),
        )
        .unwrap();
    let x_spec = out_spec.value.lookup_field("x").unwrap();
    assert_eq!(x_spec.kind(), ValueKind::Float);
}

#[test]
fn failed_disjunction_keeps_custom_errors_after_the_first_conflict() {
    // cue/testdata/disjunctions/errors.txtar, userErrorSkipped. Inspect the
    // diagnostic itself so text in a quoted source line cannot satisfy it.
    let out = eval_src(
        r#"
        #A: {a: int}
        v: {B: #A & {b: 1}, later: c: error("custom")} | {d: 3 & 4}
    "#,
    );
    let v = out.value.lookup_field("v").unwrap();
    let error = v.bottom_info().unwrap();
    assert_eq!(error.kind, BottomKind::UserError);
    assert_eq!(error.message, "custom");

    let out = eval_src(
        r#"
        v: {a: 1 & 2, b: error("one"), skip?: error("unused")} |
           [3 & 4, error("two")] | error("three") | _|_
    "#,
    );
    let v = out.value.lookup_field("v").unwrap();
    assert_eq!(v.bottom_info().unwrap().message, "one\ntwo\nthree");

    let success = eval_json(r#"v: {a: 1 & 2, b: error("unused")} | {k: 7}"#);
    assert_eq!(success["v"], serde_json::json!({"k": 7}));
}

#[test]
fn disjunctions_defaults_and_rules_u0_to_m3() {
    let j = eval_json(
        r"
        d2: (*1 | 2) & int
        d3: (*1 | 2) & (*2 | 3)
        d5: (*1 | 2) | *3
        d6: (*1 | 2) & (*1 | 3)
        d7: (*{a: 1} | {a: 2}) & {a: int}
        d8: (*{a: 1, b: *10 | 20} | {a: 2})
        arith: (*1 | 2) + (2 | *3)
        sel: (*{ y: 1 } | { y: 2 }).y
        prune_incomp: (_x + 1) | 2
        _x: int
        ",
    );
    assert_eq!(j["d2"], serde_json::json!(1));
    assert_eq!(j["d3"], serde_json::json!(2));
    assert_eq!(j["d5"], serde_json::json!(3));
    assert_eq!(j["d6"], serde_json::json!(1));
    assert_eq!(j["d7"], serde_json::json!({"a": 1}));
    assert_eq!(j["d8"], serde_json::json!({"a": 1, "b": 10}));
    assert_eq!(j["arith"], serde_json::json!(4));
    assert_eq!(j["sel"], serde_json::json!(1));
    assert_eq!(j["prune_incomp"], serde_json::json!(2));

    // Conflicting defaults (*1 | 2) & (1 | *2) -> ambiguous (no default)
    let ambig = eval_src("d1: (*1 | 2) & (1 | *2)");
    let d1 = ambig.value.lookup_field("d1").unwrap();
    assert_eq!(d1.kind(), ValueKind::Disjunction);
    assert!(d1.default_view().is_none());

    // Multiple marked defaults (*1 | *2) -> ambiguous (no default)
    let multi = eval_src("d4: (*1 | *2)");
    let d4 = multi.value.lookup_field("d4").unwrap();
    assert_eq!(d4.kind(), ValueKind::Disjunction);
    assert!(d4.default_view().is_none());
}

#[test]
fn structs_late_binding_mutual_refs_and_closedness() {
    let j = eval_json(
        r#"
        a: b + 1
        b: 2
        mutA: { x: 1, y: mutB.x + 1 }
        mutB: { x: mutA.x + 10, y: 2 }

        #Schema: {
            name!: string
            let upper = name + "_ok"
            nested: {
                tag: upper
            }
        }
        inst: #Schema & { name: "svc" }

        // Pre-v0.18 embedding bypasses closedness for sibling in same literal, stays closed to external `&`
        #A: { a: int }
        emb: { #A, b: 1 } & { a: 10, b: 1 }

        // Scalar embedding with definitions
        sc: { int, #D: 1 } & 42
        sc_def: sc.#D

        // PostfixOpen shallowly opens top-level closed struct while keeping nested closed
        #Base: {
            a: int
            sub: { x: int }
        }
        opened: { #Base..., extra: 99, a: 1, sub: { x: 2 } }
        "#,
    );
    assert_eq!(j["a"], serde_json::json!(3));
    assert_eq!(j["mutA"], serde_json::json!({"x": 1, "y": 12}));
    assert_eq!(j["mutB"], serde_json::json!({"x": 11, "y": 2}));
    assert_eq!(
        j["inst"],
        serde_json::json!({"name": "svc", "nested": {"tag": "svc_ok"}})
    );
    assert_eq!(j["emb"], serde_json::json!({"a": 10, "b": 1}));
    assert_eq!(j["sc"], serde_json::json!(42));
    assert_eq!(j["sc_def"], serde_json::json!(1));
    assert_eq!(
        j["opened"],
        serde_json::json!({"a": 1, "extra": 99, "sub": {"x": 2}})
    );

    // PostfixOpen opens inherited sub-structs; re-embedding inside a new #Definition closes them again.
    let opened_sub = eval_json(
        "#Base: { a: int, sub: { x: int } }, ok: { #Base..., a: 1, sub: { x: 2, extra: 3 } }",
    );
    assert_eq!(
        opened_sub["ok"],
        serde_json::json!({"a": 1, "sub": {"x": 2, "extra": 3}})
    );

    // Closedness errors
    for bad in [
        "#A: { a: int }, x: #A & { a: 1, extra: 2 }",
        "x: close({ a: int }) & { a: 1, extra: 2 }",
        "#A: { a: int }, emb: { #A, b: 1 }, bad: emb & { extra: 2 }",
        "#Base: { a: int, sub: { x: int } }, #Outer: { #Base..., a: 1 }, bad: #Outer & { sub: { x: 2, extra: 3 } }",
    ] {
        let out = eval_src(bad);
        assert!(
            out.value
                .collect_errors()
                .iter()
                .any(|e| e.kind == BottomKind::NotAllowedField),
            "expected NotAllowedField for {bad}, got {:?}",
            out.value.collect_errors()
        );
    }

    // Hidden fields exempt from closedness
    let hid_ok = eval_json("#A: { a: int }, x: #A & { a: 1, _h: 99 }");
    assert_eq!(hid_ok["x"], serde_json::json!({"a": 1}));
}

#[test]
fn chained_dynamic_labels_resolve_in_either_order() {
    // cue/testdata/definitions/dynamic.txtar, chained.x (eq:todo).
    // The value at x.hello provides the label for the second field.
    let first = r#"(a.b): "foo""#;
    let second = r#"(x.hello): "true""#;
    for (left, right) in [(first, second), (second, first)] {
        let source = format!(r#"x: {{ {left}, {right}, a: b: "hello" }}"#);
        assert_eq!(
            eval_json(&source),
            serde_json::json!({"x": {"a": {"b": "hello"}, "hello": "foo", "foo": "true"}}),
            "{source}"
        );
    }

    // A computed label can also replace a default before a guard reads it.
    let value = eval_json(
        r#"
        b: *0 | 1
        key: "b"
        if b == 1 {c: 2}
        if true {(key): 1}
    "#,
    );
    assert_eq!(value, serde_json::json!({"b": 1, "key": "b", "c": 2}));

    let nested = eval_json(
        r#"
        b: *0 | 1
        key: "b"
        flag: true
        if b == 1 {c: 2}
        if true {if flag {(key): 1}}
    "#,
    );
    assert_eq!(
        nested,
        serde_json::json!({"flag": true, "b": 1, "key": "b", "c": 2})
    );

    let cycle = eval_src(r#"x: { (x.missing): "value" }"#);
    assert_eq!(
        cycle.value.lookup_field("x").unwrap().kind(),
        ValueKind::Bottom
    );
}

#[test]
fn missing_guard_inputs_are_not_a_false_guard() {
    for deferred in ["if b == 1 {c: 2}", "for _ in b {c: 2}", "(b): 2"] {
        let src = format!("known: 1\nb?: _\n{deferred}\nif false {{b: 1}}");
        let out = eval_src(&src);
        assert!(!out.value.is_concrete(), "{src}");
        let field = out.value.lookup_field("known").unwrap();
        assert_eq!(export_json(field).unwrap().trim(), "1");
        assert!(export_json(&out.value).is_err(), "{src}");
        assert!(export_yaml(&out.value).is_err(), "{src}");
    }

    // Incomplete definitions are valid. Only require concrete data at export.
    assert_eq!(
        eval_json("#D: {b?: int, if b == 1 {c: 2}}, v: #D & {b: 3}"),
        serde_json::json!({"v": {"b": 3}}),
    );
    assert_eq!(
        eval_json("b?: int, if b != _|_ {c: 2}"),
        serde_json::json!({})
    );
}

#[test]
fn reverse_conditional_chain_reaches_its_last_field() {
    use std::fmt::Write;

    let mut source = String::from("f0: true\n");
    for i in (1..=40).rev() {
        writeln!(source, "f{i}?: bool\nif f{} {{f{i}: true}}", i - 1).unwrap();
    }
    assert_eq!(eval_json(&source)["f40"], true);

    // Multiple iterations of the same guard must not consume one pass apiece.
    let many = eval_json(
        r#"
        import "list"
        enabled: true
        for n in list.Range(0, 80, 1) {if enabled {"x\(n)": n}}
    "#,
    );
    assert_eq!(many.as_object().unwrap().len(), 81);
}

#[test]
fn resolved_dynamic_fields_merge_constraints_and_keep_metadata() {
    let out = eval_src(
        r#"
        _many: {
            for k in ["a", "b"] { (k)!: 123 }
        }
        _single: {
            for k in ["a"] { (k)!: 123 }
        }
        _ordinary: {
            ("a")!: 123
        }
        _manyWithValue: {
            a: 123
            for k in ["a", "b"] { (k)!: 123 }
        }
        _ordinaryWithValue: {
            a: 123
            ("a")!: 123
        }
        _manyRequiredWithOptional: {
            a!: 123
            for k in ["a", "b"] { (k)?: 123 }
        }
        _ordinaryRequiredWithOptional: {
            a!: 123
            ("a")?: 123
        }
        #closed: {
            {
                for k in ["a", "b"] { (k): 123 @example(generated) }
            }
        }
        closed: #closed & {a: 123}
        result: {
            many: _many.a == _|_
            single: _single.a == _|_
            ordinary: _ordinary.a == _|_
            manyWithValue: _manyWithValue.a == _|_
            ordinaryWithValue: _ordinaryWithValue.a == _|_
            manyRequiredWithOptional: _manyRequiredWithOptional.a == _|_
            ordinaryRequiredWithOptional: _ordinaryRequiredWithOptional.a == _|_
            closedRejected: (closed & {c: 1}) == _|_
        }
        "#,
    );
    let json = export_json(&out.value).expect("export_json failed");
    let json: serde_json::Value = serde_json::from_str(&json).expect("invalid json");
    assert_eq!(
        json,
        serde_json::json!({
            "closed": {"a": 123, "b": 123},
            "result": {
                "many": true,
                "single": true,
                "ordinary": true,
                "manyWithValue": false,
                "ordinaryWithValue": false,
                "manyRequiredWithOptional": true,
                "ordinaryRequiredWithOptional": true,
                "closedRejected": true,
            },
        })
    );
    let closed = out.value.lookup_field("closed").unwrap();
    for index in 0..closed.struct_len() {
        let (field, _) = closed.struct_field(index).unwrap();
        assert_eq!(field.attrs.len(), 1, "field {}", field.label);
        assert_eq!(field.attrs[0].dedup_key(), "@example(generated)");
    }
}

#[test]
fn closed_definition_lookup_observes_a_new_conjunct() {
    use rscue_core::{FileId, Interner, LabelKind, PkgId, VecDiagnosticSink};
    use rscue_evaluator::{
        ArenaView, CloseMode, Conjunct, ConjunctSource, CueEvalEngine, Evaluator,
    };
    use rscue_hir::compile_file;
    use rscue_parser::parse_file;
    use rscue_stdlib::DefaultStdlibRegistry;

    let source = "#Def: {x: *1 | int}\n_read: #Def\n_update: {x: 2}\n";
    let mut diagnostics = VecDiagnosticSink::new();
    let (file, ast) = parse_file(FileId::new(0), source, &mut diagnostics);
    let pkg_id = PkgId::new(0);
    let (package, mut hir) = compile_file(CompileFileArgs {
        file: &file,
        ast: &ast,
        pkg_id,
        diags: &mut diagnostics,
    });
    assert_eq!(diagnostics.diagnostics(), []);

    let root = hir.hir_struct(hir.package(package).root_struct);
    let conjunct_for = |label| {
        let field = hir
            .field_list(root.fields)
            .iter()
            .map(|&field| hir.field(field))
            .find(|field| hir.label(field.label) == label)
            .unwrap();
        hir.field_conjuncts(field.conjuncts)[0]
    };
    let read = conjunct_for("_read");
    let update = conjunct_for("_update");
    let def = hir
        .interner_mut()
        .intern_label("#Def", LabelKind::Definition, None);
    let stdlib = DefaultStdlibRegistry::new();
    let mut engine = CueEvalEngine::new(CueEvalEngineNewArgs {
        hir: &mut hir,
        stdlib: &stdlib,
        tags: Vec::new(),
        inject_vars: false,
        promote_float_bounds: false,
    });
    let index = engine.register_package(CueEvalEngineRegisterPackageArgs {
        canonical_key: "test".into(),
        pkg_id,
        hir_pkg: package,
        allow_embedding_siblings: false,
        import_targets: std::collections::HashMap::default(),
    });
    let pkg = &engine.state.packages[index];
    let (root, env) = (pkg.root_vertex, pkg.root_env);
    engine.eval_vertex(root);
    let VertexValue::Struct(root_value) = &engine.state.arena.vertex(root).value else {
        panic!("expected package struct");
    };
    let def_vertex = root_value.get_field(def).unwrap().value;

    let read_definition = |engine: &mut CueEvalEngine<'_>| {
        let value = engine.eval_expr(read.value, env, CloseMode::Open);
        engine.materialize_recursive(value);
        let view = ArenaView::from_vertex(value, &engine.state.arena, engine.state.hir.interner());
        serde_json::from_str::<serde_json::Value>(&export_json(&view).unwrap()).unwrap()
    };
    assert_eq!(read_definition(&mut engine), serde_json::json!({"x": 1}));

    // Refine the source definition while keeping the same package and reference.
    engine
        .state
        .arena
        .vertex_mut(def_vertex)
        .push_conjunct(Conjunct {
            env,
            source: ConjunctSource::Expr(update.value),
            close_mode: CloseMode::Open,
            span: update.span,
            caller_env: None,
        });

    let fresh = eval_json(&format!("{source}\n#Def: {{x: 2}}\nresult: #Def\n"));
    assert_eq!(fresh["result"], serde_json::json!({"x": 2}));
    assert_eq!(read_definition(&mut engine), fresh["result"]);
}

#[test]
fn open_definition_conjunction_in_optional_disjunction() {
    let actual = eval_json(
        r#"
        #Secret: {resolver!: string, ...}
        #WriteOnly: #Secret & {writeOnly: true}
        #Ref: {type: "string", resolver?: _|_, ...}
        #Config: {value_wo?: ((string | #Secret) & #WriteOnly) | #Ref}
        out: #Config & {value_wo: #WriteOnly & {resolver: "example", ref: "test"}}
        #Either: (#WriteOnly | {count?: int}) & {writeOnly?: bool}
        selected: #Either & {resolver: "example", ref: "test"}
        "#,
    );
    assert_eq!(
        actual["out"]["value_wo"],
        serde_json::json!({"resolver": "example", "ref": "test", "writeOnly": true})
    );
    assert_eq!(actual["selected"], actual["out"]["value_wo"]);

    for bad in [
        "#Open: {...}, #Closed: {x: 1}, #Combined: #Open & #Closed, out: #Combined & {extra: 2}",
        "#Open: {...}, #Combined: #Open & {nested: {x: 1}}, out: #Combined & {nested: {extra: 2}}",
        "#Closed: {x?: int}, #Alias: #Closed..., #Combined: {...} & {x?: int} & #Alias, out: #Combined & {extra: 2}",
    ] {
        let out = eval_src(bad);
        assert!(
            out.value
                .collect_errors()
                .iter()
                .any(|e| e.kind == BottomKind::NotAllowedField),
            "expected NotAllowedField for {bad}, got {:?}",
            out.value.collect_errors()
        );
    }
}

#[test]
fn close_preserves_conditional_fields_through_unification() {
    // cue/testdata/builtins/closed.txtar, issue4535.
    for expr in [
        "close({k: int, if k == 1 {y: 1}})",
        "close(close({k: int, if k == 1 {y: 1}}))",
        "close(_x)",
        "close(_x & {})",
        "close({} & _x)",
    ] {
        let schema = format!("_x: {{k: int, if k == 1 {{y: 1}}}}\nv: {expr}");
        for (k, expected) in [
            (1, serde_json::json!({"k": 1, "y": 1})),
            (2, serde_json::json!({"k": 2})),
        ] {
            let source = format!("{schema} & {{k: {k}}}");
            assert_eq!(eval_json(&source)["v"], expected, "{source}");
        }
        let bad = eval_src(&format!("{schema}\nv: {{k: 1, z: 2}}"));
        assert!(
            bad.value
                .collect_errors()
                .iter()
                .any(|e| e.kind == BottomKind::NotAllowedField),
            "{schema}"
        );
    }
    // Closing a conjunction closes its combined field set, without
    // recursively closing children or combining independent close calls.
    assert_eq!(
        eval_json("v: close({a: {}} & {b: 1}) & {a: x: 2}")["v"],
        serde_json::json!({"a": {"x": 2}, "b": 1})
    );
    let bad = eval_src("v: close({a: 1} & {b: 1}) & close({a: 1} & {c: 1})");
    assert!(
        bad.value
            .collect_errors()
            .iter()
            .any(|e| e.kind == BottomKind::NotAllowedField)
    );
}

#[test]
fn selecting_from_a_definition_preserves_closedness() {
    // CUE v0.18, Definitions and hidden fields. Selecting from a definition
    // keeps the nested structs closed, whether the selected value is read
    // directly or its recipes replayed.
    for source in [
        "#S: {x: 2, sub: {x: 2}}, b: #S, c: {}, c: b, c: b.sub",
        "#A: t: {a: 1}, x: #A & {t: {extra: 1}}",
        "#A: t: {a: 1}, x: (#A).t & {extra: 1}",
        "#A: t: {a: 1}, _s: #A, x: _s.t & {extra: 1}",
    ] {
        let out = eval_src(source);
        assert!(
            out.value
                .collect_errors()
                .iter()
                .any(|e| e.kind == BottomKind::NotAllowedField),
            "{source}"
        );
    }
}

#[test]
fn unifying_a_definition_with_a_literal_leaves_nested_structs_open() {
    // CUE v0.18 checks the literal against the definition while it evaluates
    // `#Def & {…}`, then stops enforcing the definition on the nested structs.
    // cuenv's schema relies on it: a service built as `gen.#PlatformService &
    // {…}` has task groups that unify with `#TaskGroup`.
    for source in [
        r#"#Meta: meta: {name: "x"}, m: #Meta & {}, v: m.meta & {extra: 1}"#,
        "#Fn: {in!: int, out: {v: in}}, v: (#Fn & {in: 1}).out & {extra: 1}",
        r#"#D: y: z?: name: string, v: (#D & {y: z: _}).y.z & {name: "a", extra: 1}"#,
        "#B: {x: 2}, #D: s: #B..., d: #D & {}, v: d.s & {extra: 1}",
        "#A: t: {a: 1}, #G: {a: int, b?: int}, x: (#A & {}).t & #G & {b: 2}",
        "#A: t: {a: 1}, _s: #A & {}, x: _s.t & {extra: 1}",
    ] {
        let out = eval_src(source);
        assert!(out.value.collect_errors().is_empty(), "{source}");
    }
}

#[test]
fn values_embedded_in_a_definition_admit_each_others_nested_fields() {
    // CUE v0.18: a value embedded in a definition is part of it, however many
    // declarations the value has and whichever comprehension embeds it.
    for source in [
        "v: s: {a: 1}, v: s: {b: 2}, #P: {v}, x: #P",
        "v: s: t: {a: 1}, v: s: t: {b: 2}, #P: out: {v}, x: #P",
        "v: s: {a: 1}, w: s: {b: 2}, #P: {v, w, s: c: 3}, x: #P",
        "v: s: {a: 1}, w: s: {b: 2}, #P: {v & w}, x: #P",
        "v: s: {a: 1}, v: s: {b: 2}, #P: {v}, #Q: {#P}, x: #Q",
        "v: s: {a: 1}, v: s: {b: 2}, #P: {if true {v}, s: c: 3}, x: #P",
        "v: s: {a: 1}, v: s: {b: 2}, #P: {for _ in [1, 2] {v}}, x: #P",
        "#S: {a: 1, b?: int}, v: s: #S, v: s: b: 2, #P: {v}, x: #P",
        "v: s: {a: 1}, v: s: {b: 2}, #B: s: {a: 1, b: 2, c: 3}, #P: {v, #B}, x: #P",
    ] {
        let out = eval_src(source);
        assert!(out.value.collect_errors().is_empty(), "{source}");
    }
}

#[test]
fn embedded_values_stay_closed_to_everything_outside_the_definition() {
    for source in [
        "v: s: {a: 1}, v: s: {b: 2}, #P: {v}, x: #P & {s: c: 3}",
        "v: s: {a: 1}, v: s: {b: 2}, #P: {v}, #Q: s: {a: 1}, x: #P & #Q",
        "v: s: {a: 1}, w: s: {d: 1}, #P: {v}, #Q: {v, w}, x: #P & #Q",
        "v: s: {a: 1}, v: s: {b: 2}, #P: {v}, #Q: {#P, s: c: 3}, x: #Q",
        "#A: s: {a: 1}, v: s: {b: 2}, #P: {#A, v}, x: #P",
        "#A: s: {a: 1}, #P: {if true {#A}, s: c: 3}, x: #P",
        "#S: {a: 1}, v: s: #S, v: s: b: 2, #P: {v}, x: #P",
        "v: s: {a: 1}, #P: {if true {v}, s: c: 3}, x: #P & {s: d: 4}",
    ] {
        let out = eval_src(source);
        assert!(
            out.value
                .collect_errors()
                .iter()
                .any(|e| e.kind == BottomKind::NotAllowedField),
            "{source}"
        );
    }
}

#[test]
fn selecting_from_a_definition_keeps_each_closed_branch() {
    for source in [
        "#D: s: {x: 1}, d: #D, v: d.s... & {y: 2}",
        "#D: s: {x: 1}, d: #D, v: (d...).s & {y: 2}",
        "#D: s: {x: 1, ...}, d: #D & {s: x: 1}, v: d.s & {y: 2}",
        "#D: {s: {x: 1}, s: {...}}, d: #D & {}, v: d.s & {y: 2}",
        "#D: {s: {x: 1}, s: {[string]: int}}, d: #D & {}, v: d.s & {y: 2}",
    ] {
        assert_eq!(
            eval_json(source)["v"],
            serde_json::json!({"x": 1, "y": 2}),
            "{source}"
        );
    }
}

#[test]
fn repeated_definition_declarations_share_closedness() {
    let actual = eval_json(
        r#"
        #Schema: {[=~"^item"]: int, nested: {first: 1}}
        #Schema: {name!: string, nested: {second: 2}, if true {ready: true}}
        #Extended: {#Schema}
        out: #Extended & {name: "example", itemA: 1}
        "#,
    );
    assert_eq!(
        actual["out"],
        serde_json::json!({
            "name": "example", "itemA": 1, "ready": true, "nested": {"first": 1, "second": 2}
        })
    );

    let out = eval_src("#A: {a: 1}, #A: {b: 2}, #B: {a: 1, b: 2, c: 3}, out: #A & #B");
    assert!(out.value.collect_errors().iter().any(|error| {
        error.kind == BottomKind::NotAllowedField && error.message == "field not allowed"
    }));
}

#[test]
fn refinements_do_not_reopen_a_closed_definition() {
    for source in [
        "#B: {x: 1}\n#C: #B\n#C: {y: 2}\nout: #C",
        "#B: {x: 1}\n#C: #B...\n#C: {y: 2}\nout: #C & {z: 3}",
    ] {
        let out = eval_src(source);
        assert!(
            out.value
                .collect_errors()
                .iter()
                .any(|e| e.kind == BottomKind::NotAllowedField),
            "{source}"
        );
    }
    let out = eval_json("#B: {x: 1}\n#C: {s: #B..., s: {y: 2}}\n_d: #C & {}\nout: _d.s");
    assert_eq!(out["out"], serde_json::json!({"x":1, "y":2}));
    let open = eval_json("#B: {x: 1, ...}\n#C: #B\n#C: {}\nout: #C & {z:3}");
    assert_eq!(open["out"], serde_json::json!({"x":1, "z":3}));
}

#[test]
fn embedded_configuration_fields_remain_available_to_refinements() {
    let schema = r#"
        #Config: {nested: {name?: string, content?: string}}
        #Resource: {configuration: #Config, ...}
        #Derived: {#Resource, configuration: {nested: {name: "example"}}}
    "#;
    let actual = eval_json(&format!(
        r#"{schema} out: #Derived & {{configuration: {{nested: {{content: "text"}}}}}}"#
    ));
    assert_eq!(
        actual["out"]["configuration"]["nested"],
        serde_json::json!({"name": "example", "content": "text"})
    );

    let bad = eval_src(&format!(
        "{schema} out: #Derived & {{configuration: {{nested: {{extra: 1}}}}}}"
    ));
    assert!(bad.value.collect_errors().iter().any(|error| {
        error.kind == BottomKind::NotAllowedField && error.message == "field not allowed"
    }));
}

#[test]
fn comprehension_embeds_each_iterations_fields() {
    let actual = eval_json(
        r#"
        zones: {
            a: {resources: {a: "a"}}
            b: {resources: {b: "b"}}
        }
        out: {for _, zone in zones {zone.resources}}
        "#,
    );
    assert_eq!(actual["out"], serde_json::json!({"a": "a", "b": "b"}));
}

#[test]
fn comprehensions_for_if_let_try_fallback_and_patterns() {
    let j = eval_json(
        r#"
        @experiment(try)

        items: [1, 2, 3]
        doubled: [for i, v in items if v > 1 { i * 10 + v }]
        obj: {
            for k, v in { x: 1, y: 2 } {
                "\(k)_out": v + 10
            }
        }
        cond_chain: {
            a?: int
            if a != _|_ {
                b: a + 1
            }
            if true {
                a: 5
            }
        }
        try_opt: {
            s: { b: 1, opt?: string }
            hit: {
                try x = s.b? { val: x } else { val: 99 }
            }
            miss: {
                try x = s.opt? { val: x } else { val: "fallback" }
            }
            empty_for: {
                for z in [] { val: z } otherwise { val: "empty" }
            }
        }
        pat: {
            [=~"^num_"]: int
            [~(K, _)]: _
            num_a: 10
            num_b: 20
        }
        alias_pat: {
            options: ["red", "blue"]
            labels?: [or(options)]: string
            pick: or(options)
        } & {
            labels: { red: "Crimson" }
            pick: "blue"
        }
        "#,
    );
    assert_eq!(j["doubled"], serde_json::json!([12, 23]));
    assert_eq!(j["obj"], serde_json::json!({"x_out": 11, "y_out": 12}));
    assert_eq!(j["cond_chain"], serde_json::json!({"a": 5, "b": 6}));
    assert_eq!(j["try_opt"]["hit"], serde_json::json!({"val": 1}));
    assert_eq!(j["try_opt"]["miss"], serde_json::json!({"val": "fallback"}));
    assert_eq!(
        j["try_opt"]["empty_for"],
        serde_json::json!({"val": "empty"})
    );
    assert_eq!(j["pat"], serde_json::json!({"num_a": 10, "num_b": 20}));
    assert_eq!(
        j["alias_pat"],
        serde_json::json!({"options": ["red", "blue"], "labels": {"red": "Crimson"}, "pick": "blue"})
    );
}

#[test]
fn self_selects_the_innermost_value() {
    let json = eval_json(
        r"
        let Root = self
        a: 1
        b: {a: 2, c: self.a, d: Root.a}
        f: [self[1], a+2, __self[0], {a: 4, c: self.a}]
        x: {self: {a: 5}, a: 6, c: self.a, d: __self.a}
        #Schema: {a: int, b: self.a}
        inst: #Schema & {a: 7}
    ",
    );
    assert_eq!(json["b"], serde_json::json!({"a": 2, "c": 2, "d": 1}));
    assert_eq!(json["f"], serde_json::json!([3, 3, 3, {"a": 4, "c": 4}]));
    assert_eq!(json["x"]["c"], 5);
    assert_eq!(json["x"]["d"], 6);
    assert_eq!(json["inst"]["b"], 7);
}

#[test]
fn recursive_discriminators_and_structural_self_cycles() {
    // cue-lang/cue#4377. A required definition can eliminate a branch
    // before the recursive selector in that branch is visited.
    let json = eval_json(
        r#"
        #T: {
            let F = self
            {#type!: "leaf", out: {}} |
            {#type!: ["list", _], out: items: (#T & {#type: F.#type[1]}).out} |
            {#type!: ["other", _], out: other: (#T & {#type: F.#type[1]}).out}
        }
        out: (#T & {#type: ["list", ["other", "leaf"]]}).out
    "#,
    );
    assert_eq!(json["out"], serde_json::json!({"items": {"other": {}}}));

    // cue-lang/cue#3364. Copying the original struct cannot make the
    // back-reference acyclic.
    for source in [
        "x: self & {a: 1}",
        "x: [1, self]",
        "out: _t.out\n_t: {repeater: {let L = self, L.a}, data: {let M = self, a: a: M}, out: repeater & data}",
    ] {
        let out = eval_src(source);
        assert!(
            out.value
                .collect_errors()
                .iter()
                .any(|e| e.kind == BottomKind::StructuralCycle),
            "{source}"
        );
    }
}

#[test]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn self_referential_let_uses_the_known_field() {
    // cue-lang/cue#2766. Re-expanding the let used to overflow the stack.
    for source in [
        "p: {let P = {p}, x: _, P.x}",
        "p~(S): {let P = {S}, x: _, P.x}",
        "#P: {let L = {#P}, x: _, L.x}\np: #P",
    ] {
        let out = eval_src(source);
        let p = out.value.lookup_field("p").unwrap();
        assert_eq!(p.kind(), ValueKind::Struct, "{source}");
        assert_eq!(p.lookup_field("x").unwrap().kind(), ValueKind::Top);
        assert!(export_json(&out.value).is_err());
    }
    let known = eval_json("p: {let P = {p}, x: 42, y: P.x}");
    assert_eq!(known["p"], serde_json::json!({"x": 42, "y": 42}));
    let conflict = eval_src("p: {let P = {p}, x: 42, P.x}");
    assert_eq!(
        conflict.value.lookup_field("p").unwrap().kind(),
        ValueKind::Bottom
    );
}

#[test]
fn closed_embedding_cycles_share_only_admitted_fields() {
    // cue-lang/cue#4006. Each traversal used to create another closed set.
    let eval = |source: &str| {
        CueEvaluator::new()
            .eval_source(source, &EvalOptions::new().with_language_version("v0.18.0"))
            .unwrap()
    };
    for (source, expected) in [
        (
            "#A: {#B, x: int}\n#B: {#A}\n#C: #A & {}\nout: #C & #B & {x: 1}",
            serde_json::json!({"x": 1}),
        ),
        (
            "#A: {#B, x: 1}\n#B: {#A, if true {y: 2}}\nout: #A",
            serde_json::json!({"x": 1, "y": 2}),
        ),
        (
            "#A: {#B, x: 1}\n#B: {#C, y: 2}\n#C: {#A, z: 3}\nout: #C & #A & #B",
            serde_json::json!({"x": 1, "y": 2, "z": 3}),
        ),
    ] {
        let out = eval(source);
        let json = export_json(&out.value).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&json).unwrap()["out"],
            expected
        );
    }
    for expr in ["#A & {extra: 3}", "{#A, extra: 3}"] {
        let out = eval(&format!("#A: {{#B, x: 1}}\n#B: {{#A, y: 2}}\nout: {expr}"));
        assert!(
            out.value
                .collect_errors()
                .iter()
                .any(|e| e.kind == BottomKind::NotAllowedField),
            "{expr}"
        );
    }
}

#[test]
fn cycles_and_recursive_optional_schemas() {
    let ref_cyc = eval_src("a: b, b: a");
    assert_eq!(
        ref_cyc
            .value
            .lookup_field("a")
            .unwrap()
            .bottom_info()
            .unwrap()
            .kind,
        BottomKind::Cycle
    );

    let struct_cyc = eval_src("a: { b: a }");
    let errs = struct_cyc.value.collect_errors();
    assert!(
        errs.iter().any(|e| e.kind == BottomKind::StructuralCycle),
        "expected StructuralCycle, got {errs:?}"
    );

    let list_ok = eval_json(
        r"
        #List: { head: int, tail?: #List }
        x: #List & { head: 1, tail: { head: 2, tail: { head: 3 } } }
        ",
    );
    assert_eq!(
        list_ok["x"],
        serde_json::json!({"head": 1, "tail": {"head": 2, "tail": {"head": 3}}})
    );
}

#[test]
fn stdlib_universe_and_custom_comparator_sort() {
    let j = eval_json(
        r#"
        import "strings"
        import "list"
        import "encoding/json"
        import "net"
        import "math"

        title: strings.ToTitle("hello")
        joined: strings.Join(["a", "b"], "-")
        sorted_asc: list.Sort([3, 1, 2], list.Ascending)
        sorted_custom: list.Sort(
            [{name: "b", p: 2}, {name: "a", p: 1}],
            {x: _, y: _, less: x.p < y.p}
        )
        uniq: [1, 2, 3] & list.UniqueItems()
        ip_ok: "127.0.0.1" & net.IP
        jstr: json.Marshal({a: 1})
        e_div: div(7, 2)
        e_mod: mod(-7, 2)
        pi_check: math.Pi > 3.14
        u_and: and([{a: 1}, {b: 2}])
        u_or: or(["x", "y"]) & "y"
        "#,
    );
    assert_eq!(j["title"], serde_json::json!("Hello"));
    assert_eq!(j["joined"], serde_json::json!("a-b"));
    assert_eq!(j["sorted_asc"], serde_json::json!([1, 2, 3]));
    assert_eq!(
        j["sorted_custom"],
        serde_json::json!([{"name": "a", "p": 1}, {"name": "b", "p": 2}])
    );
    assert_eq!(j["uniq"], serde_json::json!([1, 2, 3]));
    assert_eq!(j["ip_ok"], serde_json::json!("127.0.0.1"));
    assert_eq!(j["jstr"], serde_json::json!("{\"a\":1}"));
    assert_eq!(j["e_div"], serde_json::json!(3));
    assert_eq!(j["e_mod"], serde_json::json!(1));
    assert_eq!(j["pi_check"], serde_json::json!(true));
    assert_eq!(j["u_and"], serde_json::json!({"a": 1, "b": 2}));
    assert_eq!(j["u_or"], serde_json::json!("y"));
}

#[test]
fn tags_build_filtering_expr_selection_and_exporters() {
    let root = Path::new("/proj");
    let make_fs = || {
        let fs = MemoryFileSystem::new();
        fs.add_dir(root);
        fs.add_file(
            root.join("base.cue"),
            br"
            package app
            env: string @tag(env,short=prod|staging)
            port: int @tag(port,type=int)
            debug: bool @tag(debug,type=bool)
            cfg: {
                environment: env
                listen: port
                isDebug: debug
            }
            ",
        );
        fs.add_file(
            root.join("prod.cue"),
            br#"
            @if(prod)
            package app
            extra: "prod-only"
            "#,
        );
        fs
    };

    let opts = EvalOptions::new()
        .with_tag("prod")
        .with_tag("port=8080")
        .with_tag("debug");

    let out = CueEvaluator::new()
        .eval_fs(CueEvaluatorEvalFsArgs {
            fs: make_fs(),
            work_dir: root,
            targets: &["."],
            options: &opts,
        })
        .unwrap();
    let json: serde_json::Value = serde_json::from_str(&export_json(&out.value).unwrap()).unwrap();
    assert_eq!(
        json["cfg"],
        serde_json::json!({"environment": "prod", "listen": 8080, "isDebug": true})
    );
    assert_eq!(json["extra"], serde_json::json!("prod-only"));

    // Export YAML and CUE through ValueView with zero cloning
    let yaml = export_yaml(&out.value).unwrap();
    assert!(yaml.contains("listen: 8080"));
    let cue_txt = export_cue(&out.value).unwrap();
    assert!(cue_txt.contains("8080"));

    // `-e` expression selection (must produce zero diagnostics)
    let expr_opts = opts.clone().with_expr("cfg.listen");
    let expr_out = CueEvaluator::new()
        .eval_fs(CueEvaluatorEvalFsArgs {
            fs: make_fs(),
            work_dir: root,
            targets: &["."],
            options: &expr_opts,
        })
        .unwrap();
    assert!(
        expr_out.diagnostics.is_empty(),
        "unexpected diagnostics on -e expr eval: {:?}",
        expr_out.diagnostics
    );
    let expr_json: serde_json::Value =
        serde_json::from_str(&export_json(&expr_out.value).unwrap()).unwrap();
    assert_eq!(expr_json, serde_json::json!(8080));
}

#[test]
fn subsumption_lattice_relations() {
    let arena = EvalArena::new();
    let sub = CueSubsumer;

    assert!(sub.subsumes(
        &VertexValue::int(1i64.into()),
        &VertexValue::int_type(),
        &arena
    ));
    assert!(sub.subsumes(
        &VertexValue::int_type(),
        &VertexValue::number_type(),
        &arena
    ));
    assert!(sub.subsumes(
        &VertexValue::float_type(),
        &VertexValue::number_type(),
        &arena
    ));
    assert!(!sub.subsumes(&VertexValue::int_type(), &VertexValue::float_type(), &arena));
    assert!(!sub.subsumes(
        &VertexValue::number_type(),
        &VertexValue::int_type(),
        &arena
    ));
    assert!(sub.subsumes(&VertexValue::Top, &VertexValue::Top, &arena));
    assert!(!sub.subsumes(&VertexValue::Top, &VertexValue::int_type(), &arena));
}

#[test]
fn task_sequences_repro() {
    let j = eval_json(
        r#"
        #Task: {
            type?: _|_
            command?: string
            _cuenvSelf: string | *""
        }
        #TaskGroup: {
            type: "group"
            _cuenvSelf: string | *""
        }
        #TaskSequence: [...(#Task | #TaskGroup | #TaskSequence)]
        #Project: {
            tasks?: [string]~(k,_): ((#Task | #TaskGroup) & { _cuenvSelf: k }) | (#TaskSequence & [...({_cuenvSelf?: string, ...} | [...])])
        }
        #Project
        let _t = tasks
        tasks: {
            build: #Task & { command: "echo" }
            checks: [_t.build, _t.build]
            release: [_t.checks, _t.build]
        }
        "#,
    );
    assert_eq!(j["tasks"]["build"]["command"], serde_json::json!("echo"));
}

#[test]
fn milestone_a_closedness_comprehensions_lists_and_imports() {
    // 1. Nested `for` comprehensions inside a closed `#Def` (including dynamic keys inside `#Def`)
    let j1 = eval_json(
        r#"
        #Base: {
            items: [...{ name: string, val: int }]
            if true {
                for it in items {
                    (it.name): it.val
                }
            }
        }
        out: #Base & {
            items: [{ name: "a", val: 1 }, { name: "b", val: 2 }]
        }
        "#,
    );
    assert_eq!(j1["out"]["a"], serde_json::json!(1));
    assert_eq!(j1["out"]["b"], serde_json::json!(2));

    // 2. PostfixOpen (`#Base...`) inside a `#Def` with sibling comprehension + external rejection
    let j2 = eval_json(
        r"
        #Base: { a: int, sub: { x: int } }
        #Outer: {
            #Base...
            a: int
            if a > 0 {
                sub: extra: 3
            }
        }
        ok: #Outer & { a: 1, sub: x: 2 }
        ",
    );
    assert_eq!(j2["ok"]["sub"]["extra"], serde_json::json!(3));
    let bad2 = eval_src(
        r"
        #Base: { a: int, sub: { x: int } }
        #Outer: { #Base..., a: int }
        bad: #Outer & { a: 1, sub: { x: 2, bogus: 4 } }
        ",
    );
    assert!(
        bad2.value
            .collect_errors()
            .iter()
            .any(|e| e.kind == BottomKind::NotAllowedField),
        "expected NotAllowedField on re-closed PostfixOpen child, got {:?}",
        bad2.value.collect_errors()
    );

    // 3. Required field (`!`) tested against `!= _|_`
    let cfg_def = eval_src(
        r#"
        #Cfg: {
            state!: { backend?: string }
            if state != _|_ {
                _bad: error("should not trigger when state is omitted")
            }
        }
        "#,
    );
    assert!(
        cfg_def.value.collect_errors().is_empty(),
        "unexpected error on #Cfg: {:?}",
        cfg_def.value.collect_errors()
    );
    let j3 = eval_json(
        r#"
        #Cfg: {
            state!: { backend?: string }
            if state != _|_ {
                ok: true
            }
        }
        hasState: (#Cfg & { state: { backend: "s3" } }).state.backend
        "#,
    );
    assert_eq!(j3["hasState"], serde_json::json!("s3"));

    // 4. Self-referencing task sequence pipeline + TaskSequence project stamping
    let j4 = eval_json(
        r#"
        #Task: {
            _cuenvProject: string | *""
            _cuenvSelf: string | *""
            cmd: string
            args?: [...string]
            cuenvRef: {
                kind: "task"
                project: _cuenvProject
            }
            stdout: {
                project: _cuenvProject
                from: _cuenvSelf
            }
        }
        #TaskSequence: [...(#Task | #TaskSequence)]
        #Project: {
            name!: string
            tasks?: [string]~(k,_): (#Task & { _cuenvProject: name, _cuenvSelf: k }) | (#TaskSequence & [...({_cuenvProject: name, _cuenvSelf: k, ...} | [...])])
        }
        #Project
        name: "demo"
        tasks: {
            pipeline: #TaskSequence & [
                #Task & { cmd: "echo" },
                #Task & { cmd: "cat", args: [pipeline[0].stdout.project] },
            ]
        }
        "#,
    );
    assert_eq!(
        j4["tasks"]["pipeline"][0]["cuenvRef"]["project"],
        serde_json::json!("demo")
    );
    assert_eq!(
        j4["tasks"]["pipeline"][1]["args"],
        serde_json::json!(["demo"])
    );

    // 5. `for`-comprehension dynamic fields export after static and `if` fields
    let j5 = eval_json(
        r#"
        import "encoding/json"
        #S: {
            x?: int
            deps: {
                if true { "@p": 1, "z": 2 }
                if true { "@a": 3, "g": 4 }
                for k, v in { "@r": 5 } { (k): v }
            }
            devs: {
                "@b": 1
                "w": 2
                for k, v in { "m": 3 } { (k): v }
            }
        }
        s: #S & { x: 1 }
        out_deps: json.Marshal(s.deps)
        out_devs: json.Marshal(s.devs)
        "#,
    );
    assert_eq!(
        j5["out_deps"],
        serde_json::json!(r#"{"@a":3,"@p":1,"g":4,"z":2,"@r":5}"#)
    );
    assert_eq!(j5["out_devs"], serde_json::json!(r#"{"@b":1,"w":2,"m":3}"#));

    // 6. Qualified package import (`import "example.com/mod/sub:custompkg"`)
    let root = Path::new("/qualified_import_test");
    let fs = MemoryFileSystem::new();
    fs.add_dir(root);
    fs.add_dir(root.join("cue.mod"));
    fs.add_dir(root.join("sub"));
    fs.add_file(
        root.join("cue.mod/module.cue"),
        b"module: \"example.com/mod\"\nlanguage: version: \"v0.9.0\"\n",
    );
    fs.add_file(root.join("sub/defs.cue"), b"package custompkg\n#Val: 42\n");
    fs.add_file(
        root.join("main.cue"),
        b"package main\nimport \"example.com/mod/sub:custompkg\"\nout: custompkg.#Val\n",
    );
    let out6 = CueEvaluator::new()
        .eval_fs(CueEvaluatorEvalFsArgs {
            fs,
            work_dir: root,
            targets: &["."],
            options: &EvalOptions::default(),
        })
        .unwrap();
    let j6: serde_json::Value = serde_json::from_str(&export_json(&out6.value).unwrap()).unwrap();
    assert_eq!(j6["out"], serde_json::json!(42));
}

#[test]
fn milestone_b_cycles_disjunctions_equality_and_interpolation() {
    // 1. Structural self-embedding cycle (`e2`) & recursive list cycle (`a1`) terminate cleanly without hanging
    let cyc_e2 = eval_src(
        r"
        e2: {
            a: { a }
            a: { c: a }
        }
        ",
    );
    assert_ne!(
        cyc_e2.value.collect_errors(),
        [] as [rscue_core::BottomInfo<'_>; 0]
    );

    let cyc_list = eval_src(
        r"
        a1: { f: [f] }
        ",
    );
    assert!(
        cyc_list
            .value
            .collect_errors()
            .iter()
            .any(|e| e.kind == BottomKind::StructuralCycle)
    );

    // 2. Partial-value self-referential slice (`issue494` `a.ben`) converges cleanly
    let j_494 = eval_json(
        r"
        _Q: [{pos: 0}, {pos: 1}]
        a: [rn=string]: _Q[0:len(a[rn])]
        a: ben: [{}]
        ",
    );
    assert_eq!(j_494["a"]["ben"], serde_json::json!([{"pos": 0}]));

    // 3. Resolved mutual reference cycles (`eval/cycles_ref`, `basicrewrite/019`, `cycle/builtins`)
    let j_cyc = eval_json(
        r"
        a: b + 100
        b: a - 100
        a: 200
        c: d & { b: 2 }
        d: e
        e: { a: 1 }
        e: c
        s1: s2 & { a: 1 }
        s2: s3 & { b: 2 }
        s3: s1 & { c: 3 }
        ",
    );
    assert_eq!(j_cyc["a"], serde_json::json!(200));
    assert_eq!(j_cyc["b"], serde_json::json!(100));
    assert_eq!(j_cyc["c"], serde_json::json!({"a": 1, "b": 2}));
    assert_eq!(j_cyc["d"], serde_json::json!({"a": 1, "b": 2}));
    assert_eq!(j_cyc["e"], serde_json::json!({"a": 1, "b": 2}));
    assert_eq!(j_cyc["s1"], serde_json::json!({"a": 1, "b": 2, "c": 3}));
    assert_eq!(j_cyc["s2"], serde_json::json!({"a": 1, "b": 2, "c": 3}));
    assert_eq!(j_cyc["s3"], serde_json::json!({"a": 1, "b": 2, "c": 3}));

    let j_builtin_cyc = eval_json(
        r##"
        import "regexp"
        Y: {
            #components: regexp.FindNamedSubmatch(#"^(?P<host>[[:alnum:].]+)$"#, X)
            host: #components.host
        }
        X: Y.host
        X: "example.com"
        "##,
    );
    assert_eq!(j_builtin_cyc["X"], serde_json::json!("example.com"));
    assert_eq!(j_builtin_cyc["Y"]["host"], serde_json::json!("example.com"));

    // 4. Embedded disjunction defaults preserved in comprehension yields (`fulleval/053_issue312`)
    let j_53 = eval_json(
        r"
        for x in [1] {
            *close({}) | {[_]: null}
        }
        ",
    );
    assert_eq!(j_53, serde_json::json!({}));

    // 5. Open untyped list equality (`lists/021_list_equality`)
    let j_eq = eval_json(
        r"
        eq1: [...] == []
        eq5: [1, ...] == [1]
        feq1: [...] == [1]
        ne1: [...] != []
        ",
    );
    assert_eq!(j_eq["eq1"], serde_json::json!(true));
    assert_eq!(j_eq["eq5"], serde_json::json!(true));
    assert_eq!(j_eq["feq1"], serde_json::json!(false));
    assert_eq!(j_eq["ne1"], serde_json::json!(false));

    // 6. String interpolation: contiguous invalid UTF-8 run replacement + scientific float (`interpolation/scalars`)
    let j_interp = eval_json(
        r#"
        b1: 'a\xED\x95a'
        b2: 'a\x80\x95a'
        s1: "\(b1)"
        s2: "\(b2)"
        n2: "\(1e2)"
        "#,
    );
    assert_eq!(j_interp["s1"], serde_json::json!("a\u{FFFD}a"));
    assert_eq!(j_interp["s2"], serde_json::json!("a\u{FFFD}a"));
    assert_eq!(j_interp["n2"], serde_json::json!("1E+2"));

    // 7. `and([...])` surfaces `#Def` conflict on embedded scalar structs (`builtins/and`)
    let and_conflict = eval_src("embed: and([{2, #x: 1}, {2, #x: 2}])");
    assert!(
        and_conflict
            .value
            .collect_errors()
            .iter()
            .any(|e| e.kind == BottomKind::Conflict),
        "expected Conflict inside embedded scalar #x, got {:?}",
        and_conflict.value.collect_errors()
    );

    // 8. Undefined regular selector field inside interpolation & closed structs (`fulleval/055_issue318`)
    let bad_sel = eval_src(
        r#"
        #T: {
            arg: x: string
            out1: "\(arg.x) \(arg.y)"
            out2: "\(arg.y)"
            vy: arg.y
        }
        "#,
    );
    assert!(
        export_json(&bad_sel.value).is_err(),
        "expected export_json to fail on #T.out1/#T.vy undefined field 'y'"
    );

    // 9. Disjunction-valued #Definitions closing & identical pattern-bearing arm deduplication
    let j_036 = eval_json(
        r"
        #d1: { a?: 2, b: 4 } | { a?: 3, c: 5 }
        v1: #d1 & { a?: 3, b: 4 }
        ",
    );
    assert_eq!(j_036["v1"], serde_json::json!({"b": 4}));

    let j_493 = eval_json(
        r"
        #Artifact: { body: _, other: [string]: int }
        #App: #Artifact
        #Atom: #Artifact
        #Both: #App | #Atom
        t1: #Both & { body: 3 }
        ",
    );
    assert_eq!(j_493["t1"], serde_json::json!({"body": 3, "other": {}}));

    // 10. Structural cycle inside #Definition disjunction arm prunes cleanly (`export/027`, `export/030`)
    let j_027 = eval_json(
        r"
        {
            #Foo: {
                #Bar: #Foo | string
            }
        }
        ",
    );
    assert_eq!(j_027, serde_json::json!({}));

    let j_030 = eval_json(
        r##"
        {
            #Foo: {
                sgl: #Bar
                ref: null | #Foo
                ext: #Bar | null
                ref: null | #Foo
                ref2: null | #Foo.sgl
                ...
            }
            #Foo: {
                "#Foo": 2
                ...
            }
            #Bar: string
        }
        "##,
    );
    assert_eq!(j_030, serde_json::json!({}));

    // 11. Bottom-testing comprehension chain on pattern-closed #Definition (`comprehensions/issue287`)
    let j_287 = eval_json(
        r#"
        if #E["x"] != _|_ { #E: y: true }
        if #E["y"] != _|_ { z: true }
        #E: [_]: bool
        #E: x: true
        "#,
    );
    assert_eq!(j_287, serde_json::json!({"z": true}));

    // 12. Cyclic comprehension-guarded regexp resolution (`cycle/compbottom` simple.p2 & medium.p2)
    let j_compbot = eval_json(
        r##"
        import "regexp"
        #message: #"^(message: (?P<message>.*))?$"#
        p2: {
            #aux: {
                if Y.message == _|_ { message: "" }
                if Y.message != _|_ { message: "message: " + Y.message }
            }
            X: "message: hello"
            Y: regexp.FindNamedSubmatch(#message, X)
            X: #aux.message
        }
        "##,
    );
    assert_eq!(j_compbot["p2"]["X"], serde_json::json!("message: hello"));

    // 13. v0.18.0 language_version disallows embedding siblings inside closed #Defs (`export/023`)
    let v18_emb = CueEvaluator::new()
        .eval_source(
            r"
            #emb: { a: 1 }
            #def: { #emb, b: 2 }
            ",
            &EvalOptions::default().with_language_version("v0.18.0"),
        )
        .unwrap();
    assert!(
        v18_emb
            .value
            .collect_errors()
            .iter()
            .any(|e| e.kind == BottomKind::NotAllowedField),
        "expected NotAllowedField under v0.18.0, got {:?}",
        v18_emb.value.collect_errors()
    );

    // 14. Mutual-exclusion optional-bottom `#Task` resolves cleanly when `command` is concrete
    let j_task = eval_json(
        r#"
        #Task: {
            command?: string
            args?:    [...string]
            script?:  string
            ({command!: string, script?: _|_} | {script!: string, command?: _|_})
        }
        #TaskGroup: { type: "group" }
        #TaskSequence: [...(#Task | #TaskGroup | #TaskSequence)]
        #Project: {
            tasks?: [n=string]: ((#Task | #TaskGroup) & { _self?: n }) | #TaskSequence
        }
        #Script: #Task & {
            _script: string
            command: "env"
            if true { args: ["-u", _script] }
        }
        sub: tasks: x: #Script & { _script: "a.sh" }
        out: #Project & { tasks: sub.tasks }
        "#,
    );
    assert_eq!(
        j_task["out"]["tasks"]["x"]["command"],
        serde_json::json!("env")
    );
}

#[test]
fn deep_acyclic_chains_and_true_cycle_separation() {
    use std::fmt::Write as _;

    // #4512 fan-in DAG (d=40): 2^40 paths if not shared
    let mut fanin = String::from(
        "#T: {cmd: string, deps?: [...#T]}\ntasks: [string]: #T\ntasks: {\n\ta0: {cmd: \"x\"}\n\tb0: {cmd: \"x\"}\n",
    );
    for i in 1..=40 {
        let prev = i - 1;
        let _ = writeln!(fanin, "\ta{i}: {{cmd: \"x\", deps: [a{prev}, b{prev}]}}");
        let _ = writeln!(fanin, "\tb{i}: {{cmd: \"x\", deps: [a{prev}, b{prev}]}}");
    }
    fanin.push_str("}\n");
    let out_fanin = eval_src(&fanin);
    assert_eq!(
        out_fanin.value.collect_errors(),
        [] as [rscue_core::BottomInfo<'_>; 0]
    );
    assert!(out_fanin.value.is_concrete());

    // #4512 embedded disjunction chain (d=40)
    let mut embedded = String::from(
        "#T: {\n\tcmd?: string\n\tscript?: string\n\t({cmd!: string, script?: _|_} | {script!: string, cmd?: _|_})\n\tdeps?: [...#T]\n}\ntasks: [string]: #T\ntasks: {\n\tn0: {cmd: \"x\"}\n",
    );
    for i in 1..=40 {
        let prev = i - 1;
        let _ = writeln!(embedded, "\tn{i}: {{cmd: \"x\", deps: [n{prev}]}}");
    }
    embedded.push_str("}\n");
    let out_embedded = eval_src(&embedded);
    assert_eq!(
        out_embedded.value.collect_errors(),
        [] as [rscue_core::BottomInfo<'_>; 0]
    );

    // #4512 union chain (d=30) + invalid negative rejections
    let mut union_src = String::from(
        "#Task: {\n\ttype?: _|_\n\tcmd?: string\n\tscript?: string\n\t({cmd!: string, script?: _|_} | {script!: string, cmd?: _|_})\n\tenv?: [string]: string | {secret: string}\n\tdeps?: [...#Node]\n}\n#Group: {\n\ttype: \"group\"\n\tdeps?: [...#Node]\n\t[!~\"^(type|deps)$\"]: #Task | #Group\n}\n#Sequence: [...#Node]\n#Node: #Task | #Group | #Sequence\ntasks: [string]: ((#Task | #Group) & {_kind: \"task\"}) | #Sequence\ntasks: {\n\tn0: {cmd: \"x\"}\n",
    );
    for i in 1..=30 {
        let prev = i - 1;
        let _ = writeln!(union_src, "\tn{i}: {{cmd: \"x\", deps: [n{prev}]}}");
    }
    union_src.push_str("}\n");
    let out_union = eval_src(&union_src);
    assert_eq!(
        out_union.value.collect_errors(),
        [] as [rscue_core::BottomInfo<'_>; 0]
    );

    let bad_dep = eval_src(
        r#"
        #Task: {
            type?: _|_
            cmd?: string
            script?: string
            ({cmd!: string, script?: _|_} | {script!: string, cmd?: _|_})
            deps?: [...#Node]
        }
        #Group: { type: "group", deps?: [...#Node] }
        #Sequence: [...#Node]
        #Node: #Task | #Group | #Sequence
        tasks: [string]: ((#Task | #Group) & {_kind: "task"}) | #Sequence
        tasks: {
            n0: {cmd: "x"}
            n1: {cmd: "x", deps: [n0, {bad: 1}]}
        }
        "#,
    );
    assert!(export_json(&bad_dep.value).is_err());

    let bad_conflict = eval_src(
        r#"
        #Task: {
            type?: _|_
            cmd?: string
            script?: string
            ({cmd!: string, script?: _|_} | {script!: string, cmd?: _|_})
            deps?: [...#Node]
        }
        #Group: { type: "group", deps?: [...#Node] }
        #Sequence: [...#Node]
        #Node: #Task | #Group | #Sequence
        tasks: [string]: ((#Task | #Group) & {_kind: "task"}) | #Sequence
        tasks: {
            n0: {cmd: "x"}
            n1: {cmd: "x", deps: [n0, {cmd: "x", script: "y"}]}
        }
        "#,
    );
    assert_ne!(
        bad_conflict.value.collect_errors(),
        [] as [rscue_core::BottomInfo<'_>; 0]
    );

    let bad_group_field = eval_src(
        r#"
        #Task: {
            type?: _|_
            cmd?: string
            script?: string
            ({cmd!: string, script?: _|_} | {script!: string, cmd?: _|_})
            deps?: [...#Node]
        }
        #Group: { type: "group", deps?: [...#Node] }
        #Sequence: [...#Node]
        #Node: #Task | #Group | #Sequence
        tasks: [string]: ((#Task | #Group) & {_kind: "task"}) | #Sequence
        tasks: {
            n0: {cmd: "x"}
            n1: {cmd: "x", deps: [n0, {type: "group", bad: 1}]}
        }
        "#,
    );
    assert_ne!(
        bad_group_field.value.collect_errors(),
        [] as [rscue_core::BottomInfo<'_>; 0]
    );

    // #4513 forward order at d=50 and d=100
    for d in [50usize, 100] {
        let mut s4513 = format!(
            "#Task: {{\n\tcmd?: string\n\tscript?: string\n\t({{cmd!: string, script?: _|_}} | {{script!: string, cmd?: _|_}})\n\tdeps?: [...]\n}}\n#Group: {{type: \"group\", deps?: [...]}}\n#Project: close({{\n\tpipelines?: [string]: close({{tasks?: [...]}})\n\ttasks?: [string]: #Task | #Group\n}})\np: #Project & {{\n\tpipelines: main: \"tasks\": [tasks.n{d}]\n\ttasks: {{\n\t\tn0: {{cmd: \"x\"}}\n"
        );
        for i in 1..=d {
            let prev = i - 1;
            let _ = writeln!(s4513, "\t\tn{i}: {{cmd: \"x\", deps: [n{prev}]}}");
        }
        s4513.push_str("\t}\n}\n");
        let out = eval_src(&s4513);
        assert_eq!(
            out.value.collect_errors(),
            [] as [rscue_core::BottomInfo<'_>; 0]
        );
    }

    // #4540 inline-rev at d=100
    let mut s4540 = String::from(
        "package cuenv\n#Task: {cmd: string, deps?: [...#Node]}\n#Group: {type: \"group\"}\n#Node: #Task | #Group\ntasks: [string]: (#Task | #Group)\ntasks: {\n",
    );
    for i in (1..=100).rev() {
        let prev = i - 1;
        let _ = writeln!(s4540, "\tn{i}: {{cmd: \"x\", deps: [n{prev}]}}");
    }
    s4540.push_str("\tn0: {cmd: \"x\"}\n}\n");
    let out_4540 = eval_src(&s4540);
    assert_eq!(
        out_4540.value.collect_errors(),
        [] as [rscue_core::BottomInfo<'_>; 0]
    );

    // True structural cycles still detected promptly
    let cyc_out = eval_src(
        r"
        #list: {
            tail: #list
            if tail != null {
                sum: tail.sum
            }
        }
        list1: #list
        list1: {
            tail: {
                tail: {}
            }
        }
        ",
    );
    assert!(
        cyc_out
            .value
            .collect_errors()
            .iter()
            .any(|e| e.kind == BottomKind::StructuralCycle)
    );

    let same_def_unroll_out = eval_src(
        r"
        _Q: [{pos: 0}, {pos: 1}]
        #d: [rn=string]: [...{pos: uint}] & _Q[0:len(#d[rn])]
        #d: ben: [{}]
        d: #d
        ",
    );
    assert!(
        same_def_unroll_out
            .value
            .collect_errors()
            .iter()
            .any(|e| e.kind == BottomKind::StructuralCycle)
    );

    // Mutual cyclic disjunction terminates rapidly without overflowing stack
    let mutual_disj_out = eval_src(
        r"
        b1: (*0 | 1) & b2
        b2: (0 | *1) & b1
        ",
    );
    assert!(export_json(&mutual_disj_out.value).is_err());
}

#[test]
fn cuenv_compat_regressions_bugs_1_to_4() {
    // Bug #1: Nested disjunction inside a list element referencing a sibling element
    // must not leave stale `current_eval_vertex` corrupting `speculative_redirects`.
    let bug1 = eval_json(
        r#"
        #Task: { command!: string }
        #TaskGroup: { type: "group", tasks: [...(#Task | #TaskGroup | #TaskSequence)] }
        #TaskSequence: [...(#Task | #TaskGroup | #TaskSequence)]
        tasks: [string]: (#Task | #TaskGroup) | #TaskSequence
        tasks: {
            pipeline: [
                { command: "echo first" },
                { command: "echo \(pipeline[0].command)" },
            ]
        }
        "#,
    );
    assert_eq!(
        bug1["tasks"]["pipeline"][1]["command"],
        serde_json::json!("echo echo first")
    );

    // Bug #2: Closed definition refining a referenced/imported definition through a nested
    // list/struct keeps outer closedness as OR while preserving inner `#Task2` closedness.
    let bug2_ok = eval_json(
        r#"
        #Task2: { with?: { [string]: string } }
        #A2: { tasks: [...#Task2] }
        #B2: #A2 & { tasks: [{ with: { name: "x" } }] }
        out2: #B2 & { tasks: [{ with: { other: "y" } }] }
        "#,
    );
    assert_eq!(
        bug2_ok["out2"]["tasks"][0]["with"],
        serde_json::json!({"name": "x", "other": "y"})
    );

    // Tight nested schema without pattern constraint still rejects disallowed fields.
    let bug2_bad_nested = eval_src(
        r#"
        #Task2: { with?: { name?: string, other?: string } }
        #A2: { tasks: [...#Task2] }
        #B2: #A2 & { tasks: [{ with: { name: "x" } }] }
        out3: #B2 & { tasks: [{ with: { nope: "z" } }] }
        "#,
    );
    assert!(
        bug2_bad_nested
            .value
            .collect_errors()
            .iter()
            .any(|e| e.kind == BottomKind::NotAllowedField),
        "expected NotAllowedField for out3: {:?}",
        bug2_bad_nested.value.collect_errors()
    );

    // Direct `#Cfg` refinement without `...` still rejects extra sibling fields on closed sub-structs.
    let bug2_bad_cfg = eval_src(
        r"
        #Cfg: { _u: { a: 1 } }
        #Infra: #Cfg & { _u: { b: 2 } }
        out: #Infra
        ",
    );
    assert!(
        bug2_bad_cfg
            .value
            .collect_errors()
            .iter()
            .any(|e| e.kind == BottomKind::NotAllowedField),
        "expected NotAllowedField for #Infra: {:?}",
        bug2_bad_cfg.value.collect_errors()
    );

    // Bug #3A: Comprehension inside a closed definition shares `closed_group` with a `PostfixOpened` embedding.
    let bug3a_ok = eval_json(
        r"
        #Cfg: { _u: { if false { a: 1 } } }
        #Infra: {
            #Cfg...
            if true {
                _u: b: 2
            }
        }
        out: #Infra
        ",
    );
    assert_eq!(bug3a_ok["out"], serde_json::json!({}));

    let bug3a_bad = eval_src(
        r"
        #Cfg: { _u: { if false { a: 1 } } }
        #Infra: {
            #Cfg...
            if true {
                _u: b: 2
            }
        }
        out: #Infra & { _u: bogus: 3 }
        ",
    );
    assert!(
        bug3a_bad
            .value
            .collect_errors()
            .iter()
            .any(|e| e.kind == BottomKind::NotAllowedField),
        "expected NotAllowedField on external _u field: {:?}",
        bug3a_bad.value.collect_errors()
    );

    // Bug #3B (part 1): Failing `if` guard on struct with an existing field error preserves the field error path.
    let bug3b_guard = eval_src(
        r#"
        #S3State: {
            addressing: "path-style" | "virtual-hosted"
            if addressing == "virtual-hosted" {
                bucket!: string
            }
        }
        s: #S3State & { addressing: "dns" }
        "#,
    );
    assert!(
        export_json(&bug3b_guard.value)
            .unwrap_err()
            .to_string()
            .contains("s.addressing"),
        "expected s.addressing field error, got {:?} / errors {:?}",
        export_json(&bug3b_guard.value),
        bug3b_guard.value.collect_errors()
    );

    // Bug #3B (part 2): Empty disjunction reports deepest failing branch path rather than shallowest branch conflict.
    let bug3b_disj = eval_src(
        r#"
        #Policy: {
            allowInfrastructure?: [..."plan" | "apply"]
        }
        #WithPolicies: {
            value!: string
            policies?: [...#Policy]
        }
        #EnvVar: string | #WithPolicies
        env: {
            TOKEN: #EnvVar & { value: "x", policies: [{ allowInfrastucture: ["plan"] }] }
        }
        "#,
    );
    let disj_errs = bug3b_disj.value.collect_errors();
    let msg_text: String = disj_errs
        .iter()
        .map(|e| e.message.as_ref())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        msg_text.contains("policies[0].allowInfrastucture"),
        "expected deepest branch error path policies[0].allowInfrastucture, got: {msg_text}"
    );
}
