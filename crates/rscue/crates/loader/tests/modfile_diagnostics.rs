//! Expectations recorded from Go CUE v0.18.0's `cue mod tidy`.
use std::path::Path;

use rscue_loader::{CueModFileParser, ModFileParser};

fn check(source: &str, expected: &str) {
    let error = CueModFileParser
        .parse_non_strict(Path::new("cue.mod/module.cue"), source)
        .expect_err(source);
    assert_eq!(error.to_string(), expected, "{source}");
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
        r#"invalid module file syntax: definitions not allowed in data mode:
    cue.mod/module.cue:3:13"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {_#def: 1}
"#,
        r#"invalid module file syntax: definitions not allowed in data mode:
    cue.mod/module.cue:3:13"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {l: [1, ...]}
"#,
        r#"invalid module file syntax: ellipsis not allowed in data mode:
    cue.mod/module.cue:3:20"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {l: [1, ...int]}
"#,
        r#"invalid module file syntax: ellipsis not allowed in data mode:
    cue.mod/module.cue:3:20"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {...}
"#,
        r#"invalid module file syntax: ellipsis not allowed in data mode:
    cue.mod/module.cue:3:13"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {first: x, second: y.z}
"#,
        r#"invalid module file syntax: references not allowed in data mode:
    cue.mod/module.cue:3:20
invalid module file syntax: references not allowed in data mode:
    cue.mod/module.cue:3:31"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {x: 1 + 2}
"#,
        r#"invalid module file syntax: expressions not allowed in data mode:
    cue.mod/module.cue:3:16"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {x: [for v in [1] {v}]}
"#,
        r#"invalid module file syntax: expressions not allowed in data mode:
    cue.mod/module.cue:3:17"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: close({x: 1})
"#,
        r#"invalid module file syntax: expressions not allowed in data mode:
    cue.mod/module.cue:3:12"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: #{x: 1}
"#,
        r#"invalid module file syntax: closed literals require @experiment(openlists):
    cue.mod/module.cue:3:12"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {x: (1)}
"#,
        r#"invalid module file syntax: expressions not allowed in data mode:
    cue.mod/module.cue:3:16"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {[string]: 1}
"#,
        r#"invalid module file syntax: optional fields not allowed in data mode:
    cue.mod/module.cue:3:13"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {let z = 1, x: z}
"#,
        r#"invalid module file syntax: references not allowed in data mode:
    cue.mod/module.cue:3:13
invalid module file syntax: references not allowed in data mode:
    cue.mod/module.cue:3:27"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {x: "\(1)"}
"#,
        r#"invalid module file syntax: expressions not allowed in data mode:
    cue.mod/module.cue:3:16"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {x: _|_}
"#,
        r#"invalid module file syntax: explicit error (_|_ literal) in source:
    cue.mod/module.cue:3:16"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {x!: 1}
"#,
        r#"custom.a.x: invalid module file value: field is required but not present:
    cue.mod/module.cue:3:13"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {l: [{x!: 1}]}
"#,
        r#"custom.a.l.0.x: invalid module file value: field is required but not present:
    cue.mod/module.cue:3:18"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {x: -true}
"#,
        r#"custom.a.x: invalid module file syntax: invalid operation -true (- bool):
    cue.mod/module.cue:3:16"#,
    );
}

#[test]
fn reports_common_syntax_errors_like_go() {
    check(
        r#"this is not CUE {{{
"#,
        r#"invalid module file syntax: expected label or ':', found 'IDENT' is:
    cue.mod/module.cue:1:6"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
deps:
"#,
        r#"invalid module file syntax: expected operand, found 'EOF':
    cue.mod/module.cue:3:7"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: {
"#,
        r#"invalid module file syntax: expected '}', found 'EOF':
    cue.mod/module.cue:3:11"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {x: 1 y: 2}
"#,
        r#"invalid module file syntax: missing ',' in struct literal:
    cue.mod/module.cue:3:18"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
custom: a: {x: "foo
"#,
        r#"invalid module file syntax: string literal not terminated:
    cue.mod/module.cue:3:16"#,
    );
}

#[test]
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
        r#"language: cannot determine language version: cannot use value 123 (type int) as struct:
    cue.mod/module.cue:2:11"#,
    );
    check(
        r#"module: "test.example/root"
language: version: 123
"#,
        r#"language.version: cannot determine language version: cannot use value 123 (type int) as string:
    cue.mod/module.cue:2:20"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
deps: false
"#,
        r#"deps: conflicting values false and {[#Module]:#Dep} (mismatched types bool and struct):
    cue.mod/module.cue:3:7
    cuelang.org/go/mod/modfile/schema.cue:89:10"#,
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
        r#"description: conflicting values {} and string (mismatched types struct and string):
    cue.mod/module.cue:3:14
    cuelang.org/go/mod/modfile/schema.cue:86:17"#,
    );
    check(
        r#"module: "test.example/root"
language: version: "v0.18.0"
unknown: true
"#,
        r#"unknown: field not allowed:
    cue.mod/module.cue:3:1"#,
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
