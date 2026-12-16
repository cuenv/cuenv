//! Expectations recorded from Go CUE v0.18.0's `cue mod tidy`.
#![expect(
    clippy::expect_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]
use std::fmt::Write as _;
use std::path::Path;

use rscue_loader::{CueModFileParser, ModFileParser};

fn check(source: &str, expected: &str) {
    let error = CueModFileParser
        .parse_non_strict(Path::new("cue.mod/module.cue"), source)
        .expect_err(source);
    assert_eq!(error.to_string(), expected, "{source}");
}

#[test]
fn preserves_regular_labels_before_optional_or_hidden_labels() {
    let header = "module: \"example.com/a@v0\"\nlanguage: version: \"v0.18.0\"\n";
    let path = Path::new("cue.mod/module.cue");
    for (body, formatted) in [
        ("a?: b: 1", "custom: x:         {}"),
        ("a: _b: c: 1", "custom: x: a: {}"),
        ("a: b?: 1\n\ta: c: 2", "custom: x: a: c: 2"),
        ("a: b!: 1\n\ta: b: 1", "custom: x: a: b: 1"),
    ] {
        let source = format!("{header}custom: x: {{\n\t{body}\n}}\n");
        let file = CueModFileParser.parse_non_strict(path, &source).unwrap();
        assert_eq!(file.format(), format!("{header}{formatted}\n"), "{body}");
    }
    check(
        &format!("{header}custom: x: {{\n\ta: b!: 1\n}}\n"),
        "custom.x.a.b: invalid module file value: field is required but not present:\n    cue.mod/module.cue:4:5",
    );
    check(
        &format!("{header}custom: x: y: {{\n\ta: b?: 1\n\t1\n}}\n"),
        "custom.x.y: invalid module file syntax: conflicting values {a:{b?:1},1} and 1 (mismatched types struct and int):\n    cue.mod/module.cue:3:15\n    cue.mod/module.cue:5:2",
    );
    check(
        &format!("{header}custom: x: {{a: b?: 1, a: b: 2}}\n"),
        "custom.x.a.b: invalid module file syntax: conflicting values 2 and 1:\n    cue.mod/module.cue:3:20\n    cue.mod/module.cue:3:29",
    );
    check(
        &format!("{header}custom: x: {{a: b?: 1, a: 2}}\n"),
        "custom.x.a: invalid module file syntax: conflicting values {b?:1} and 2 (mismatched types struct and int):\n    cue.mod/module.cue:3:16\n    cue.mod/module.cue:3:26",
    );
}

#[test]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn duplicate_fields_report_go_conflicts() {
    let header = "module: \"example.com/a@v0\"\nlanguage: version: \"v0.18.0\"\n";
    for (body, field, message, positions) in [
        (
            "custom: x: 1\ncustom: x: 2",
            "custom.x",
            "conflicting values 2 and 1",
            &["3:12", "4:12"][..],
        ),
        (
            "custom: x: 1\ncustom: x: \"a\"",
            "custom.x",
            "conflicting values 1 and \"a\" (mismatched types int and string)",
            &["3:12", "4:12"],
        ),
        (
            "custom: x: {a: 1}\ncustom: x: 1",
            "custom.x",
            "conflicting values {a:1} and 1 (mismatched types struct and int)",
            &["3:12", "4:12"],
        ),
        (
            "custom: x: 1\ncustom: x: a: 1",
            "custom.x",
            "conflicting values 1 and {a:1} (mismatched types int and struct)",
            &["3:12", "4:12"],
        ),
        (
            "custom: x: [1]\ncustom: x: [1, 2]",
            "custom.x",
            "incompatible list lengths (1 and 2)",
            &["4:12"],
        ),
        (
            "custom: x: [{a: 1}]\ncustom: x: [{a: 2}]",
            "custom.x.0.a",
            "conflicting values 2 and 1",
            &["3:17", "4:17"],
        ),
        (
            "custom: x: a: 1\ncustom: x: a: 2",
            "custom.x.a",
            "conflicting values 2 and 1",
            &["3:15", "4:15"],
        ),
        (
            "module: \"example.com/b@v0\"",
            "module",
            "conflicting values \"example.com/b@v0\" and \"example.com/a@v0\"",
            &["1:9", "3:9"],
        ),
        (
            "deps: \"example.com/dep@v0\": v: \"v0.0.1\"\ndeps: \"example.com/dep@v0\": v: \"v0.0.2\"",
            "deps.\"example.com/dep@v0\".v",
            "conflicting values \"v0.0.2\" and \"v0.0.1\"",
            &["3:32", "4:32"],
        ),
        (
            "custom: x: {a: 1, {a: 2}}",
            "custom.x.a",
            "conflicting values 2 and 1",
            &["3:16", "3:23"],
        ),
        (
            "custom: x: {z: 1, a: 1, a: 3, z: 2}",
            "custom.x.z",
            "conflicting values 2 and 1",
            &["3:16", "3:34"],
        ),
    ] {
        let mut expected = format!("{field}: invalid module file syntax: {message}:");
        for position in positions {
            let _ = write!(expected, "\n    cue.mod/module.cue:{position}");
        }
        check(&format!("{header}{body}\n"), &expected);
    }
}

#[test]
fn duplicate_fields_preserve_go_conflict_order() {
    let header = "module: \"example.com/a@v0\"\nlanguage: version: \"v0.18.0\"\n";
    check(
        &format!("{header}custom: x: {{a: b?: 1, a: b?: 2, a: b: 3}}\n"),
        "custom.x.a.b: invalid module file syntax: conflicting values 2 and 1:
    cue.mod/module.cue:3:20
    cue.mod/module.cue:3:30
custom.x.a.b: invalid module file syntax: conflicting values 3 and 1:
    cue.mod/module.cue:3:20
    cue.mod/module.cue:3:39",
    );
    check(
        &format!("{header}custom: x: {{a: 1, a: 2, a: \"x\", a: 3}}\n"),
        "custom.x.a: invalid module file syntax: conflicting values 1 and \"x\" (mismatched types int and string):
    cue.mod/module.cue:3:16
    cue.mod/module.cue:3:28
custom.x.a: invalid module file syntax: conflicting values 2 and 1:
    cue.mod/module.cue:3:16
    cue.mod/module.cue:3:22",
    );
    check(
        &format!("{header}custom: x: {{a: [1,2], a: [3]}}\n"),
        "custom.x.a.0: invalid module file syntax: conflicting values 3 and 1:
    cue.mod/module.cue:3:17
    cue.mod/module.cue:3:27
custom.x.a: invalid module file syntax: incompatible list lengths (1 and 2):
    cue.mod/module.cue:3:26",
    );
}

#[test]
fn rejects_invalid_custom_data_like_go() {
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: 42
"#,
        r#"custom: conflicting values 42 and {[(#Module|"legacy")]:{[_]:_}} (mismatched types int and struct):
    cue.mod/module.cue:3:9
    cuelang.org/go/mod/modfile/schema.cue:95:12"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: "tool.example/x": false
"#,
        r#"custom."tool.example/x": conflicting values false and {[_]:_} (mismatched types bool and struct):
    cue.mod/module.cue:3:27
    cuelang.org/go/mod/modfile/schema.cue:95:34"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {#def: 1}
"#,
        r"invalid module file syntax: definitions not allowed in data mode:
    cue.mod/module.cue:3:13",
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {_#def: 1}
"#,
        r"invalid module file syntax: definitions not allowed in data mode:
    cue.mod/module.cue:3:13",
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {l: [1, ...]}
"#,
        r"invalid module file syntax: ellipsis not allowed in data mode:
    cue.mod/module.cue:3:20",
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {l: [1, ...int]}
"#,
        r"invalid module file syntax: ellipsis not allowed in data mode:
    cue.mod/module.cue:3:20",
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {...}
"#,
        r"invalid module file syntax: ellipsis not allowed in data mode:
    cue.mod/module.cue:3:13",
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {first: x, second: y.z}
"#,
        r"invalid module file syntax: references not allowed in data mode:
    cue.mod/module.cue:3:20
invalid module file syntax: references not allowed in data mode:
    cue.mod/module.cue:3:31",
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {x: 1 + 2}
"#,
        r"invalid module file syntax: expressions not allowed in data mode:
    cue.mod/module.cue:3:16",
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {x: [for v in [1] {v}]}
"#,
        r"invalid module file syntax: expressions not allowed in data mode:
    cue.mod/module.cue:3:17",
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: close({x: 1})
"#,
        r"invalid module file syntax: expressions not allowed in data mode:
    cue.mod/module.cue:3:12",
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: #{x: 1}
"#,
        r"invalid module file syntax: closed literals require @experiment(openlists):
    cue.mod/module.cue:3:12",
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {x: (1)}
"#,
        r"invalid module file syntax: expressions not allowed in data mode:
    cue.mod/module.cue:3:16",
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {[string]: 1}
"#,
        r"invalid module file syntax: optional fields not allowed in data mode:
    cue.mod/module.cue:3:13",
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {let z = 1, x: z}
"#,
        r"invalid module file syntax: references not allowed in data mode:
    cue.mod/module.cue:3:13
invalid module file syntax: references not allowed in data mode:
    cue.mod/module.cue:3:27",
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {x: "\(1)"}
"#,
        r"invalid module file syntax: expressions not allowed in data mode:
    cue.mod/module.cue:3:16",
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {x: _|_}
"#,
        r"invalid module file syntax: explicit error (_|_ literal) in source:
    cue.mod/module.cue:3:16",
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {x!: 1}
"#,
        r"custom.a.x: invalid module file value: field is required but not present:
    cue.mod/module.cue:3:13",
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {l: [{x!: 1}]}
"#,
        r"custom.a.l.0.x: invalid module file value: field is required but not present:
    cue.mod/module.cue:3:18",
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {x: -true}
"#,
        r"custom.a.x: invalid module file syntax: invalid operation -true (- bool):
    cue.mod/module.cue:3:16",
    );
}

#[test]
fn reports_common_syntax_errors_like_go() {
    check(
        r"this is not CUE {{{
",
        r"invalid module file syntax: expected label or ':', found 'IDENT' is:
    cue.mod/module.cue:1:6",
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
deps:
"#,
        r"invalid module file syntax: expected operand, found 'EOF':
    cue.mod/module.cue:3:7",
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: {
"#,
        r"invalid module file syntax: expected '}', found 'EOF':
    cue.mod/module.cue:3:11",
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {x: 1 y: 2}
"#,
        r"invalid module file syntax: missing ',' in struct literal:
    cue.mod/module.cue:3:18",
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {x: "foo
"#,
        r"invalid module file syntax: string literal not terminated:
    cue.mod/module.cue:3:16",
    );
}

#[test]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "CUE struct literals such as `{v:42}` are the fixture input, not format strings"
)]
fn reports_common_schema_errors_like_go() {
    check(
        r#"module: 123
language: version: "v0.18.0"
"#,
        r#"module: 2 errors in empty disjunction:
module: conflicting values 123 and "" (mismatched types int and string):
    cue.mod/module.cue:1:9
    cuelang.org/go/mod/modfile/schema.cue:72:22
module: conflicting values 123 and string (mismatched types int and string):
    cue.mod/module.cue:1:9
    cuelang.org/go/mod/modfile/schema.cue:72:12
    cuelang.org/go/mod/modfile/schema.cue:128:12"#,
    );
    check(
        r#"module: "test.example/root"
language: 123
"#,
        r"language: cannot determine language version: cannot use value 123 (type int) as struct:
    cue.mod/module.cue:2:11",
    );
    check(
        r#"module: "test.example/root"
language: version: 123
"#,
        r"language.version: cannot determine language version: cannot use value 123 (type int) as string:
    cue.mod/module.cue:2:20",
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
deps: false
"#,
        r"deps: conflicting values false and {[#Module]:#Dep} (mismatched types bool and struct):
    cue.mod/module.cue:3:7
    cuelang.org/go/mod/modfile/schema.cue:89:10",
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
deps: "dep.example/c": 1
"#,
        r#"deps."dep.example/c": conflicting values 1 and {v?:(#Semver|null),default?:bool,replaceWith?:string} (mismatched types int and struct):
    cue.mod/module.cue:3:24
    cuelang.org/go/mod/modfile/schema.cue:89:21
    cuelang.org/go/mod/modfile/schema.cue:97:9"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
deps: "dep.example/c": {v:"v0.1.0",default:0}
"#,
        r#"deps."dep.example/c".default: conflicting values 0 and bool (mismatched types int and bool):
    cue.mod/module.cue:3:44
    cuelang.org/go/mod/modfile/schema.cue:89:21
    cuelang.org/go/mod/modfile/schema.cue:110:14"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
deps: "dep.example/c": {v:"v0.1.0",replaceWith:false}
"#,
        r#"deps."dep.example/c".replaceWith: conflicting values false and string (mismatched types bool and string):
    cue.mod/module.cue:3:48
    cuelang.org/go/mod/modfile/schema.cue:89:21
    cuelang.org/go/mod/modfile/schema.cue:122:18"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
deps: "dep.example/c": {v:42}
"#,
        r#"deps."dep.example/c".v: 2 errors in empty disjunction:
deps."dep.example/c".v: conflicting values 42 and =~"." (mismatched types int and string):
    cue.mod/module.cue:3:27
    cuelang.org/go/mod/modfile/schema.cue:89:21
    cuelang.org/go/mod/modfile/schema.cue:103:8
    cuelang.org/go/mod/modfile/schema.cue:131:12
deps."dep.example/c".v: conflicting values 42 and null (mismatched types int and null):
    cue.mod/module.cue:3:27
    cuelang.org/go/mod/modfile/schema.cue:89:21
    cuelang.org/go/mod/modfile/schema.cue:103:18"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
source: true
"#,
        r#"source: conflicting values true and {kind!:("self"|"git")} (mismatched types bool and struct):
    cue.mod/module.cue:3:9
    cuelang.org/go/mod/modfile/schema.cue:83:12
    cuelang.org/go/mod/modfile/schema.cue:155:11"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
source: kind: 4
"#,
        r#"source.kind: 2 errors in empty disjunction:
source.kind: conflicting values 4 and "git" (mismatched types int and string):
    cue.mod/module.cue:3:15
    cuelang.org/go/mod/modfile/schema.cue:83:12
    cuelang.org/go/mod/modfile/schema.cue:166:19
source.kind: conflicting values 4 and "self" (mismatched types int and string):
    cue.mod/module.cue:3:15
    cuelang.org/go/mod/modfile/schema.cue:83:12
    cuelang.org/go/mod/modfile/schema.cue:166:10"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
description: {}
"#,
        r"description: conflicting values {} and string (mismatched types struct and string):
    cue.mod/module.cue:3:14
    cuelang.org/go/mod/modfile/schema.cue:86:17",
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
unknown: true
"#,
        r"unknown: field not allowed:
    cue.mod/module.cue:3:1",
    );
    check(
        r#"module: "local"
language: version: "v0.18.0"
"#,
        r#"invalid module file cue.mod/module.cue: module path "local" is not valid: missing dot in first path element"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
deps: "dep.example/c": v:"garbage"
"#,
        r#"invalid module file cue.mod/module.cue: cannot make version from module "dep.example/c", version "garbage": version "garbage" (of module "dep.example/c") is not well formed"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.7.0"
"#,
        r#"cannot find schema suitable for reading module file with language version "v0.7.0""#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.19.0"
"#,
        r#"language version "v0.19.0" declared in module.cue is too new for current language version "v0.18.0""#,
    );
}

#[test]
fn orders_mirrored_module_conflict_positions_by_filename() {
    let source = r#"module: "example.com/bad14@v0"
language: version: "v0.9.0"
custom: foo: 1
source: kind: "git"
"#;
    let path = Path::new("example.com/bad14@v0.0.1/cue.mod/module.cue");
    let error = CueModFileParser.parse_strict(path, source).unwrap_err();
    assert_eq!(
        error.to_string(),
        concat!(
            "custom.foo: conflicting values 1 and {[_]:_} (mismatched types int and struct):\n",
            "    cuelang.org/go/mod/modfile/schema.cue:95:34\n",
            "    example.com/bad14@v0.0.1/cue.mod/module.cue:3:14",
        )
    );
}

#[test]
fn package_loader_reader_rejects_invalid_custom_data() {
    let path = Path::new("cue.mod/module.cue");
    let header = "module: \"test.example/root\"\nlanguage: version: \"v0.18.0\"\n";
    for (custom, expected) in [
        (
            "custom: a: {l: [1, ...]}",
            "invalid module file syntax: ellipsis not allowed in data mode:\n    cue.mod/module.cue:3:20",
        ),
        (
            "custom: a: false",
            "custom.a: conflicting values false and {[_]:_} (mismatched types bool and struct):\n    cue.mod/module.cue:3:12\n    cuelang.org/go/mod/modfile/schema.cue:95:34",
        ),
    ] {
        let source = format!("{header}{custom}\n");
        assert_eq!(
            CueModFileParser
                .parse_mod_file(path, &source)
                .unwrap_err()
                .to_string(),
            expected
        );
    }
}
