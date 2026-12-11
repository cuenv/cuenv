use rescue_core::{BottomKind, MemoryFileSystem, ValueKind, ValueView};
use rescue_eval::{
    CueEvaluator, CueSubsumer, EvalArena, EvalOptions, Subsumer, VertexValue, translate_re2_pattern,
};
use rescue_export::{export_cue, export_json, export_yaml};
use std::path::Path;

fn eval_src(src: &str) -> rescue_eval::EvalOutput {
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
            &EvalOptions::default().with_promote_float_bounds(true),
        )
        .unwrap();
    let x_spec = out_spec.value.lookup_field("x").unwrap();
    assert_eq!(x_spec.kind(), ValueKind::Float);
}

#[test]
fn disjunctions_defaults_and_rules_u0_to_m3() {
    let j = eval_json(
        r#"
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
        "#,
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

    // Closedness errors
    for bad in [
        "#A: { a: int }, x: #A & { a: 1, extra: 2 }",
        "x: close({ a: int }) & { a: 1, extra: 2 }",
        "#A: { a: int }, emb: { #A, b: 1 }, bad: emb & { extra: 2 }",
        "#Base: { a: int, sub: { x: int } }, bad: { #Base..., a: 1, sub: { x: 2, extra: 3 } }",
    ] {
        let out = eval_src(bad);
        assert!(
            out.value.collect_errors().iter().any(|e| e.kind == BottomKind::NotAllowedField),
            "expected NotAllowedField for {bad}, got {:?}",
            out.value.collect_errors()
        );
    }

    // Hidden fields exempt from closedness
    let hid_ok = eval_json("#A: { a: int }, x: #A & { a: 1, _h: 99 }");
    assert_eq!(hid_ok["x"], serde_json::json!({"a": 1}));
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
    assert_eq!(j["try_opt"]["empty_for"], serde_json::json!({"val": "empty"}));
    assert_eq!(j["pat"], serde_json::json!({"num_a": 10, "num_b": 20}));
    assert_eq!(
        j["alias_pat"],
        serde_json::json!({"options": ["red", "blue"], "labels": {"red": "Crimson"}, "pick": "blue"})
    );
}

#[test]
fn cycles_and_recursive_optional_schemas() {
    let ref_cyc = eval_src("a: b, b: a");
    assert_eq!(
        ref_cyc.value.lookup_field("a").unwrap().bottom_info().unwrap().kind,
        BottomKind::Cycle
    );

    let struct_cyc = eval_src("a: { b: a }");
    let errs = struct_cyc.value.collect_errors();
    assert!(
        errs.iter().any(|e| e.kind == BottomKind::StructuralCycle),
        "expected StructuralCycle, got {errs:?}"
    );

    let list_ok = eval_json(
        r#"
        #List: { head: int, tail?: #List }
        x: #List & { head: 1, tail: { head: 2, tail: { head: 3 } } }
        "#,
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
            br#"
            package app
            env: string @tag(env,short=prod|staging)
            port: int @tag(port,type=int)
            debug: bool @tag(debug,type=bool)
            cfg: {
                environment: env
                listen: port
                isDebug: debug
            }
            "#,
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

    let out = CueEvaluator::new().eval_fs(make_fs(), root, &["."], &opts).unwrap();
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

    // `-e` expression selection
    let expr_opts = opts.clone().with_expr("cfg.listen");
    let expr_out = CueEvaluator::new().eval_fs(make_fs(), root, &["."], &expr_opts).unwrap();
    let expr_json: serde_json::Value =
        serde_json::from_str(&export_json(&expr_out.value).unwrap()).unwrap();
    assert_eq!(expr_json, serde_json::json!(8080));
}

#[test]
fn subsumption_lattice_relations() {
    let arena = EvalArena::new();
    let sub = CueSubsumer;

    assert!(sub.subsumes(&VertexValue::int(1i64.into()), &VertexValue::int_type(), &arena));
    assert!(sub.subsumes(&VertexValue::int_type(), &VertexValue::number_type(), &arena));
    assert!(sub.subsumes(&VertexValue::float_type(), &VertexValue::number_type(), &arena));
    assert!(!sub.subsumes(&VertexValue::int_type(), &VertexValue::float_type(), &arena));
    assert!(!sub.subsumes(&VertexValue::number_type(), &VertexValue::int_type(), &arena));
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
