//! Tests.
#![expect(
    clippy::panic,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]
use rscue_core::{
    Arena, AttrTarget, BoundOp, CueInt, DiagnosticSink, FileId, FxInterner, Interner, LabelKind,
    PkgId, Span, VecDiagnosticSink, parse_cue_float,
};
use rscue_hir::compile::CompilerCompileFileArgs;
use rscue_hir::scope::{
    ScopeResolverDeclareAliasArgs, ScopeResolverDeclareLetArgs, ScopeResolverMarkFileFieldArgs,
};
use rscue_hir::visit::{HirVisitor, walk_expr, walk_field, walk_struct};
use rscue_hir::{
    CompileExprArgs, CompileFileArgs, Compiler, CompilerConfig, CueCompiler, CueScopeResolver,
    E_DUPLICATE_BINDING, E_FIELD_ALIAS_CONFLICT, E_INVALID_BINDING, E_MISPLACED_DEFAULT,
    E_PACKAGE_MISMATCH, E_PATTERN_SELF_REF, E_UNBOUND_IDENT, E_UNKNOWN_RESERVED_IDENT,
    HirAliasTarget, HirArena, HirBinaryOp, HirClause, HirExpr, HirExprId, HirFieldId,
    HirInterpPart, HirPackageId, HirStructId, HirUnaryOp, ParsedFile, ResolvedRef, ScopeKind,
    ScopeResolver, UniverseSymbol, compile_expr, compile_file, compile_package,
};
use rscue_parser::{AstArena, FallbackKind, FieldConstraint, parse_expr, parse_file};
use std::fmt::Write as _;

fn compile_single(src: &str) -> (HirPackageId, HirArena, VecDiagnosticSink) {
    let mut diags = VecDiagnosticSink::new();
    let (file, ast) = parse_file(FileId::new(0), src, &mut diags);
    assert!(
        !diags.has_errors(),
        "unexpected parse errors: {:?}",
        diags.diagnostics()
    );
    let (pkg_id, hir) = compile_file(CompileFileArgs {
        file: &file,
        ast: &ast,
        pkg_id: PkgId::new(1),
        diags: &mut diags,
    });
    (pkg_id, hir, diags)
}

struct FindFieldArgs<'a0, 'a> {
    hir: &'a HirArena,
    st_id: HirStructId,
    name: &'a0 str,
    kind: LabelKind,
}

fn find_field<'a>(
    FindFieldArgs {
        hir,
        st_id,
        name,
        kind,
    }: FindFieldArgs<'_, 'a>,
) -> &'a rscue_hir::HirField {
    let st = hir.hir_struct(st_id);
    for &fid in hir.field_list(st.fields) {
        let f = hir.field(fid);
        if hir.label(f.label) == name && hir.interner().label_kind(f.label) == kind {
            return f;
        }
    }
    panic!("field '{name}' ({kind:?}) not found in struct");
}

#[test]
#[expect(
    clippy::similar_names,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn multi_file_package_hidden_scoping_and_file_vs_package_blocks() {
    let src1 = r#"
@extern(embed)
@custom(shared)
package demo

import "strings"
import c "example.com/pkg:custom_pkg"

let _fileOnly = "secret"
tasks~LocalAlias: { a: 1 }

out1: strings.ToUpper(_fileOnly)
out2: siblingPublic + _sharedHidden + _#HiddenDef + LocalAlias.a
ext: c.#Type
_fromFile1: 10
"#;

    let src2 = r#"
@extern(embed)
package demo

let _fileOnly = "different_file_let"
siblingPublic: 20
_sharedHidden: 30
_#HiddenDef: 40
tasks: { b: 2 }

// `strings` is NOT imported in file 2; declaring field `strings` is legal here and
// resolves in package scope, while `_fromFile1` from sibling file 1 is visible!
strings: 99
useStringsField: strings + _fromFile1 + _fileOnly_via_let
let _fileOnly_via_let = 1
"#;

    let mut diags = VecDiagnosticSink::new();
    let (f1, ast1) = parse_file(FileId::new(0), src1, &mut diags);
    let (f2, ast2) = parse_file(FileId::new(1), src2, &mut diags);
    assert!(
        !diags.has_errors(),
        "parse errors: {:?}",
        diags.diagnostics()
    );

    let pkg_a = PkgId::new(7);
    let (pkg_id, hir) = compile_package(
        &[ParsedFile::new(&f1, &ast1), ParsedFile::new(&f2, &ast2)],
        pkg_a,
        &mut diags,
    );
    assert!(
        !diags.has_errors(),
        "unexpected HIR errors: {:?}",
        diags.diagnostics()
    );

    let pkg = hir.package(pkg_id);
    assert_eq!(pkg.pkg_id, pkg_a);
    assert_eq!(pkg.package_name.map(|s| hir.str(s)), Some("demo"));
    assert_eq!(hir.module_list(pkg.modules).len(), 2);

    // `@extern(embed)` appeared in both files -> deduplicated to 1 on package; `@custom(shared)` kept.
    let pkg_attrs = hir.attr_list(pkg.attrs);
    assert_eq!(pkg_attrs.len(), 2);
    assert_eq!(hir.attr(pkg_attrs[0]).dedup_key(&hir), "@extern(embed)");
    assert_eq!(hir.attr(pkg_attrs[0]).target, AttrTarget::Package);
    assert_eq!(hir.attr(pkg_attrs[1]).dedup_key(&hir), "@custom(shared)");

    // Imports in file 1 (`strings` and `c`)
    let mod0 = hir.module(hir.module_list(pkg.modules)[0]);
    let imps0 = hir.imports(mod0.imports);
    assert_eq!(imps0.len(), 2);
    assert_eq!(imps0[0].file_id, FileId::new(0));
    assert_eq!(hir.str(imps0[0].alias_or_pkg_name), "strings");
    assert_eq!(hir.str(imps0[0].import_path), "strings");
    assert_eq!(imps0[0].pkg_qualifier, None);
    assert_eq!(hir.str(imps0[1].alias_or_pkg_name), "c");
    assert_eq!(hir.str(imps0[1].import_path), "example.com/pkg");
    assert_eq!(
        imps0[1].pkg_qualifier.map(|q| hir.str(q)),
        Some("custom_pkg")
    );

    let mod1 = hir.module(hir.module_list(pkg.modules)[1]);
    assert!(mod1.imports.is_empty());

    // Hidden fields in pkg_a share LabelId across files, distinct from pkg_b.
    let hidden_f = find_field(FindFieldArgs {
        hir: &hir,
        st_id: pkg.root_struct,
        name: "_sharedHidden",
        kind: LabelKind::Hidden,
    });
    assert_eq!(hir.interner().label_pkg(hidden_f.label), Some(pkg_a));
    let hidden_def = find_field(FindFieldArgs {
        hir: &hir,
        st_id: pkg.root_struct,
        name: "_#HiddenDef",
        kind: LabelKind::HiddenDefinition,
    });
    assert_eq!(hir.interner().label_pkg(hidden_def.label), Some(pkg_a));

    let pkg_b = PkgId::new(8);
    let src_b = "package other\n_sharedHidden: 1\n";
    let (fb, astb) = parse_file(FileId::new(2), src_b, &mut diags);
    let (pkg_b_hir_id, hir_b) = compile_file(CompileFileArgs {
        file: &fb,
        ast: &astb,
        pkg_id: pkg_b,
        diags: &mut diags,
    });
    assert!(!diags.has_errors());
    let hidden_b = find_field(FindFieldArgs {
        hir: &hir_b,
        st_id: hir_b.package(pkg_b_hir_id).root_struct,
        name: "_sharedHidden",
        kind: LabelKind::Hidden,
    });
    assert_eq!(hir_b.interner().label_pkg(hidden_b.label), Some(pkg_b));

    // Verify `out1` in file 1 resolved `strings` to Import { import_id: 0 } and `_fileOnly` to Let { depth: 0, slot: 0 }
    let out1 = find_field(FindFieldArgs {
        hir: &hir,
        st_id: pkg.root_struct,
        name: "out1",
        kind: LabelKind::Regular,
    });
    let out1_val = hir.field_conjunct(out1.conjuncts.start).value;
    let HirExpr::Call { func, args, .. } = hir.expr(out1_val) else {
        panic!("expected Call");
    };
    let HirExpr::Selector { base, .. } = hir.expr(*func) else {
        panic!("expected Selector");
    };
    assert!(matches!(
        hir.expr(*base),
        HirExpr::Ref {
            reference: ResolvedRef::Import { import_id: 0 },
            ..
        }
    ));
    let arg0 = hir.expr_list(*args)[0];
    assert!(matches!(
        hir.expr(arg0),
        HirExpr::Ref {
            reference: ResolvedRef::Let { depth: 0, slot: 0 },
            ..
        }
    ));

    // Verify `useStringsField` in file 2 resolved `strings` to Field (NOT file 1's import!)
    // and `_fileOnly_via_let` got slot 2 (distinct from file 1's slots 0 and 1!).
    let root_st = hir.hir_struct(pkg.root_struct);
    assert_eq!(root_st.lets.len(), 3); // file1's _fileOnly, file2's _fileOnly, file2's _fileOnly_via_let
    let usf = find_field(FindFieldArgs {
        hir: &hir,
        st_id: pkg.root_struct,
        name: "useStringsField",
        kind: LabelKind::Regular,
    });
    let usf_val = hir.field_conjunct(usf.conjuncts.start).value;
    let HirExpr::Binary {
        op: HirBinaryOp::Add,
        lhs,
        rhs,
        ..
    } = hir.expr(usf_val)
    else {
        panic!("expected Add");
    };
    assert!(matches!(
        hir.expr(*rhs),
        HirExpr::Ref {
            reference: ResolvedRef::Let { depth: 0, slot: 2 },
            ..
        }
    ));
    let HirExpr::Binary {
        lhs: s_ref,
        rhs: f1_ref,
        ..
    } = hir.expr(*lhs)
    else {
        panic!("expected inner Add");
    };
    assert!(matches!(
        hir.expr(*s_ref),
        HirExpr::Ref {
            reference: ResolvedRef::Field { depth: 0, .. },
            ..
        }
    ));
    assert!(matches!(
        hir.expr(*f1_ref),
        HirExpr::Ref {
            reference: ResolvedRef::Field { depth: 0, .. },
            ..
        }
    ));

    // Verify file-scoped import from file 1 is NOT visible in file 2!
    let bad_f2 = "package demo\nx: strings.ToUpper(\"hi\")\n";
    let mut bad_diags = VecDiagnosticSink::new();
    let (bf1, bast1) = parse_file(FileId::new(0), src1, &mut bad_diags);
    let (bf2, bast2) = parse_file(FileId::new(1), bad_f2, &mut bad_diags);
    let _ = compile_package(
        &[ParsedFile::new(&bf1, &bast1), ParsedFile::new(&bf2, &bast2)],
        PkgId::new(9),
        &mut bad_diags,
    );
    assert!(bad_diags.has_errors());
    assert_eq!(
        bad_diags.diagnostics()[0].code.as_deref(),
        Some(E_UNBOUND_IDENT)
    );
}

#[test]
fn lexical_shadowing_keywords_string_labels_and_universe_double_underscore() {
    let src = r#"
package scoping

// Keywords and values as field labels
if: 1
for: 2
in: 3
let: 4
package: 5
import: 6
null: 7
true: 8
false: 9
kwUse: if + for + in + let + package + import
valUse: [null, true, false]
selNull: self.null
self: { null: 100 }

// Shadow universe `len` and `int` with fields, then bypass via `__len` and `__int`!
len: 10
int: 20
shadowed: len + int
builtins: __len([1, 2, 3])
typed: __int & >0
u128: __uint128
errBuiltin: __error("boom")

// Shadow outer field with inner `let`, comprehension binders, and `let x = x + 1`!
x: 1
let y = 10
nested: {
    x: 2
    let y = y + 5
    z: x + y
    comp: [
        for k, v in items
        if v > 0
        let x = v * 2
        try ok = v {
            k: k
            x: x
            ok: ok
        } else {
            k: "fallback"
            outerX: x
        },
    ]
    items: [1, 2]
}

// String label does NOT bind in scope, so `let strOnly = ...` is legal and resolves to Let!
"strOnly": 100
let strOnly = 200
useStrOnly: strOnly
"#;

    let (pkg_id, hir, diags) = compile_single(src);
    assert!(
        !diags.has_errors(),
        "unexpected errors: {:?}",
        diags.diagnostics()
    );
    let root = hir.package(pkg_id).root_struct;

    // `builtins` calls UniverseSymbol::Len
    let builtins_f = find_field(FindFieldArgs {
        hir: &hir,
        st_id: root,
        name: "builtins",
        kind: LabelKind::Regular,
    });
    let builtins_val = hir.field_conjunct(builtins_f.conjuncts.start).value;
    let HirExpr::Call { func, .. } = hir.expr(builtins_val) else {
        panic!("expected Call");
    };
    assert!(matches!(
        hir.expr(*func),
        HirExpr::Ref {
            reference: ResolvedRef::Universe(UniverseSymbol::Len),
            ..
        }
    ));

    // `typed` uses UniverseSymbol::Int
    let typed_f = find_field(FindFieldArgs {
        hir: &hir,
        st_id: root,
        name: "typed",
        kind: LabelKind::Regular,
    });
    let typed_val = hir.field_conjunct(typed_f.conjuncts.start).value;
    let HirExpr::Binary { lhs, .. } = hir.expr(typed_val) else {
        panic!("expected &");
    };
    assert!(matches!(
        hir.expr(*lhs),
        HirExpr::Ref {
            reference: ResolvedRef::Universe(UniverseSymbol::Int),
            ..
        }
    ));

    // `u128` uses UniverseSymbol::Uint128; `errBuiltin` uses UniverseSymbol::Error
    let u128_f = find_field(FindFieldArgs {
        hir: &hir,
        st_id: root,
        name: "u128",
        kind: LabelKind::Regular,
    });
    assert!(matches!(
        hir.expr(hir.field_conjunct(u128_f.conjuncts.start).value),
        HirExpr::Ref {
            reference: ResolvedRef::Universe(UniverseSymbol::Uint128),
            ..
        }
    ));
    let err_f = find_field(FindFieldArgs {
        hir: &hir,
        st_id: root,
        name: "errBuiltin",
        kind: LabelKind::Regular,
    });
    let HirExpr::Call { func: err_fn, .. } =
        hir.expr(hir.field_conjunct(err_f.conjuncts.start).value)
    else {
        panic!("expected call");
    };
    assert!(matches!(
        hir.expr(*err_fn),
        HirExpr::Ref {
            reference: ResolvedRef::Universe(UniverseSymbol::Error),
            ..
        }
    ));

    // `shadowed: len + int` resolved both to Field (depth 0), NOT Universe!
    let sh_f = find_field(FindFieldArgs {
        hir: &hir,
        st_id: root,
        name: "shadowed",
        kind: LabelKind::Regular,
    });
    let HirExpr::Binary {
        lhs: l_ref,
        rhs: i_ref,
        ..
    } = hir.expr(hir.field_conjunct(sh_f.conjuncts.start).value)
    else {
        panic!("expected Add");
    };
    assert!(matches!(
        hir.expr(*l_ref),
        HirExpr::Ref {
            reference: ResolvedRef::Field { depth: 0, .. },
            ..
        }
    ));
    assert!(matches!(
        hir.expr(*i_ref),
        HirExpr::Ref {
            reference: ResolvedRef::Field { depth: 0, .. },
            ..
        }
    ));

    // `valUse: [null, true, false]` lowered to Null/Bool literals despite `null: 7, true: 8, false: 9`
    let vu_f = find_field(FindFieldArgs {
        hir: &hir,
        st_id: root,
        name: "valUse",
        kind: LabelKind::Regular,
    });
    let HirExpr::List { elems, .. } = hir.expr(hir.field_conjunct(vu_f.conjuncts.start).value)
    else {
        panic!("expected List");
    };
    let elem_ids = hir.expr_list(*elems);
    assert!(matches!(hir.expr(elem_ids[0]), HirExpr::Null(_)));
    assert!(matches!(
        hir.expr(elem_ids[1]),
        HirExpr::Bool { value: true, .. }
    ));
    assert!(matches!(
        hir.expr(elem_ids[2]),
        HirExpr::Bool { value: false, .. }
    ));

    // Inside `nested`: `let y = y + 5` resolves RHS `y` to outer `Let { depth: 1, slot: 0 }`
    let nested_f = find_field(FindFieldArgs {
        hir: &hir,
        st_id: root,
        name: "nested",
        kind: LabelKind::Regular,
    });
    let HirExpr::Struct {
        struct_id: nested_st,
        ..
    } = hir.expr(hir.field_conjunct(nested_f.conjuncts.start).value)
    else {
        panic!("expected Struct");
    };
    let nested_lets = hir.let_list(hir.hir_struct(*nested_st).lets);
    assert_eq!(nested_lets.len(), 1);
    let HirExpr::Binary { lhs: outer_y, .. } = hir.expr(hir.hir_let(nested_lets[0]).value) else {
        panic!("expected y + 5");
    };
    assert!(matches!(
        hir.expr(*outer_y),
        HirExpr::Ref {
            reference: ResolvedRef::Let { depth: 1, slot: 0 },
            ..
        }
    ));

    // Check comprehension fallback `outerX: x` inside `nested`: `x` must refer to `nested.x` (depth 1 from fallback struct), NOT comprehension `let x`!
    let comp_f = find_field(FindFieldArgs {
        hir: &hir,
        st_id: *nested_st,
        name: "comp",
        kind: LabelKind::Regular,
    });
    let HirExpr::List {
        elems: comp_elems, ..
    } = hir.expr(hir.field_conjunct(comp_f.conjuncts.start).value)
    else {
        panic!("expected List");
    };
    let HirExpr::Comprehension { comp_id, .. } = hir.expr(hir.expr_list(*comp_elems)[0]) else {
        panic!("expected Comprehension");
    };
    let comp = hir.comprehension(*comp_id);
    assert_eq!(hir.clause_list(comp.clauses).len(), 4);
    assert!(matches!(
        hir.clause(hir.clause_list(comp.clauses)[3]),
        HirClause::Try {
            binding: Some(_),
            value: Some(_),
            ..
        }
    ));
    let fb = comp.fallback.unwrap();
    assert_eq!(fb.kind, FallbackKind::Else);
    let HirExpr::Struct {
        struct_id: fb_st, ..
    } = hir.expr(fb.body)
    else {
        panic!("expected fallback Struct");
    };
    let outer_x_f = find_field(FindFieldArgs {
        hir: &hir,
        st_id: *fb_st,
        name: "outerX",
        kind: LabelKind::Regular,
    });
    let outer_x_val = hir.field_conjunct(outer_x_f.conjuncts.start).value;
    // `outerX` is inside fallback struct (depth 0), enclosing `nested` is depth 1 -> Field { depth: 1 }!
    assert!(matches!(
        hir.expr(outer_x_val),
        HirExpr::Ref {
            reference: ResolvedRef::Field { depth: 1, .. },
            ..
        }
    ));

    // `useStrOnly` resolved to Let (because string label `"strOnly"` does not bind in scope!)
    let uso_f = find_field(FindFieldArgs {
        hir: &hir,
        st_id: root,
        name: "useStrOnly",
        kind: LabelKind::Regular,
    });
    assert!(matches!(
        hir.expr(hir.field_conjunct(uso_f.conjuncts.start).value),
        HirExpr::Ref {
            reference: ResolvedRef::Let { depth: 0, .. },
            ..
        }
    ));
}

#[test]
fn shorthand_nested_labels_merged_fields_attrs_aliases_and_desugaring() {
    let src = r#"
@pkgAttr(top)
package desugar

ci: pipelines: pullRequest?: provider: github: permissions!: {
    contents: "read"
    ...string
} @go(Permissions) @json(permissions)

// Multiple declarations with the same label merge conjuncts & deduplicate attributes
merged?: int @a(1)
merged: >0 @a(1) @b(2)
merged!: 42

// Postfix aliases on shorthand chain & pattern constraints & dynamic/interp fields
tasks~(ProjectTasks): {
    build: { cmd: "cargo build" }
    test: { deps: [build, ProjectTasks.build] }
}
chain: x~X: y~(KY, VY): {
    a: X.y.val
    b: KY
    c: VY.val
    val: 7
}
dynK: "k"
(dynK): 1
"\(dynK)_2": 2
patPrefix: [K=string]: { key: K }
patPostfix: [string]~(PK, PV): { key2: PK, self: PV.num, num: 3 }
anonPat: [string]~(Name, _): { name: Name }
valAlias: foo: V={ a: V.b, b: 1 }
"#;

    let (pkg_id, hir, diags) = compile_single(src);
    assert!(
        !diags.has_errors(),
        "unexpected errors: {:?}",
        diags.diagnostics()
    );
    let root = hir.package(pkg_id).root_struct;

    // Shorthand chain: ci -> pipelines -> pullRequest? -> provider -> github -> permissions!
    let ci_f = find_field(FindFieldArgs {
        hir: &hir,
        st_id: root,
        name: "ci",
        kind: LabelKind::Regular,
    });
    assert_eq!(ci_f.constraint, FieldConstraint::None);
    assert!(ci_f.attrs.is_empty());

    let HirExpr::Struct { struct_id: s1, .. } =
        hir.expr(hir.field_conjunct(ci_f.conjuncts.start).value)
    else {
        panic!("expected ci struct");
    };
    let pip_f = find_field(FindFieldArgs {
        hir: &hir,
        st_id: *s1,
        name: "pipelines",
        kind: LabelKind::Regular,
    });
    assert_eq!(pip_f.constraint, FieldConstraint::None);

    let HirExpr::Struct { struct_id: s2, .. } =
        hir.expr(hir.field_conjunct(pip_f.conjuncts.start).value)
    else {
        panic!("expected pipelines struct");
    };
    let pr_f = find_field(FindFieldArgs {
        hir: &hir,
        st_id: *s2,
        name: "pullRequest",
        kind: LabelKind::Regular,
    });
    assert_eq!(pr_f.constraint, FieldConstraint::Optional);

    let HirExpr::Struct { struct_id: s3, .. } =
        hir.expr(hir.field_conjunct(pr_f.conjuncts.start).value)
    else {
        panic!("expected pullRequest struct");
    };
    let prov_f = find_field(FindFieldArgs {
        hir: &hir,
        st_id: *s3,
        name: "provider",
        kind: LabelKind::Regular,
    });
    assert_eq!(prov_f.constraint, FieldConstraint::None);

    let HirExpr::Struct { struct_id: s4, .. } =
        hir.expr(hir.field_conjunct(prov_f.conjuncts.start).value)
    else {
        panic!("expected provider struct");
    };
    let gh_f = find_field(FindFieldArgs {
        hir: &hir,
        st_id: *s4,
        name: "github",
        kind: LabelKind::Regular,
    });
    assert_eq!(gh_f.constraint, FieldConstraint::None);

    let HirExpr::Struct { struct_id: s5, .. } =
        hir.expr(hir.field_conjunct(gh_f.conjuncts.start).value)
    else {
        panic!("expected github struct");
    };
    let perm_f = find_field(FindFieldArgs {
        hir: &hir,
        st_id: *s5,
        name: "permissions",
        kind: LabelKind::Regular,
    });
    assert_eq!(perm_f.constraint, FieldConstraint::Required);
    assert_eq!(hir.attr_list(perm_f.attrs).len(), 2);

    let HirExpr::Struct {
        struct_id: perm_st, ..
    } = hir.expr(hir.field_conjunct(perm_f.conjuncts.start).value)
    else {
        panic!("expected permissions body struct");
    };
    assert!(hir.hir_struct(*perm_st).has_ellipsis);
    assert_eq!(
        hir.ellipsis_list(hir.hir_struct(*perm_st).ellipses).len(),
        1
    );

    // Merged field: 3 conjuncts, constraint = Required, 2 deduplicated attrs
    let merged_f = find_field(FindFieldArgs {
        hir: &hir,
        st_id: root,
        name: "merged",
        kind: LabelKind::Regular,
    });
    assert_eq!(merged_f.conjuncts.len(), 3);
    assert_eq!(merged_f.constraint, FieldConstraint::Required);
    let cjs = hir.field_conjuncts(merged_f.conjuncts);
    assert_eq!(cjs[0].constraint, FieldConstraint::Optional);
    assert_eq!(cjs[1].constraint, FieldConstraint::None);
    assert_eq!(cjs[2].constraint, FieldConstraint::Required);
    assert_eq!(hir.attr_list(merged_f.attrs).len(), 2);

    // Dynamic & interpolated fields
    let root_st = hir.hir_struct(root);
    assert_eq!(hir.dynamic_field_list(root_st.dynamic_fields).len(), 2);

    // Blank `_` in `[string]~(Name, _)` produces key_alias = Some(Name), value_alias = None!
    let anon_pat_f = find_field(FindFieldArgs {
        hir: &hir,
        st_id: root,
        name: "anonPat",
        kind: LabelKind::Regular,
    });
    let HirExpr::Struct {
        struct_id: anon_st, ..
    } = hir.expr(hir.field_conjunct(anon_pat_f.conjuncts.start).value)
    else {
        panic!("expected struct");
    };
    let pats = hir.pattern_list(hir.hir_struct(*anon_st).patterns);
    assert_eq!(pats.len(), 1);
    let pat_node = hir.pattern(pats[0]);
    assert!(pat_node.key_alias.is_some());
    assert!(pat_node.value_alias.is_none());

    // Value alias `valAlias: foo: V={ a: V.b, b: 1 }`
    let va_f = find_field(FindFieldArgs {
        hir: &hir,
        st_id: root,
        name: "valAlias",
        kind: LabelKind::Regular,
    });
    let HirExpr::Struct {
        struct_id: va_st, ..
    } = hir.expr(hir.field_conjunct(va_f.conjuncts.start).value)
    else {
        panic!("expected struct");
    };
    let foo_f = find_field(FindFieldArgs {
        hir: &hir,
        st_id: *va_st,
        name: "foo",
        kind: LabelKind::Regular,
    });
    assert!(matches!(
        hir.expr(hir.field_conjunct(foo_f.conjuncts.start).value),
        HirExpr::ValueAlias { .. }
    ));
}

#[test]
fn field_alias_targets_visibility_and_spans() {
    let src = r#"
regular~(PlainKey, PlainValue): PlainKey
"_private"~(QuotedKey, QuotedValue): QuotedKey
_private: 0
outer: {
    let Key = "dyn"
    let Text = "interp"
    fields: {
        (Key)~(Key, Value)!: Key @a(dyn)
        "\(Text)"~(Text, Alias)?: Text @a(interp)
    }
}
"#;
    let (pkg, hir, diags) = compile_single(src);
    assert!(!diags.has_errors(), "{:?}", diags.diagnostics());
    let root = hir.package(pkg).root_struct;
    let span_text = |span: Span| &src[span.start as usize..span.end as usize];

    for (name, binds, key_alias, value_alias) in [
        ("regular", true, "PlainKey", "PlainValue"),
        ("_private", false, "QuotedKey", "QuotedValue"),
    ] {
        let field = find_field(FindFieldArgs {
            hir: &hir,
            st_id: root,
            name,
            kind: LabelKind::Regular,
        });
        assert_eq!(field.binds_in_scope, binds);
        let conjunct = hir.field_conjunct(field.conjuncts.start);
        assert!(span_text(conjunct.span).ends_with(key_alias));
        let HirExpr::Ref {
            reference: ResolvedRef::Alias { slot, .. },
            ..
        } = hir.expr(conjunct.value)
        else {
            panic!("field value must resolve to its key alias");
        };
        for (alias_name, target) in [
            (key_alias, HirAliasTarget::FieldLabel { label: field.label }),
            (
                value_alias,
                HirAliasTarget::FieldValue { label: field.label },
            ),
        ] {
            let alias = hir
                .alias_list(hir.hir_struct(root).aliases)
                .iter()
                .map(|&id| hir.alias(id))
                .find(|alias| alias.target == target)
                .unwrap();
            assert_eq!(span_text(alias.span), alias_name);
            if alias_name == key_alias {
                assert_eq!(alias.binding.slot, *slot);
            }
        }
    }
    assert!(
        find_field(FindFieldArgs {
            hir: &hir,
            st_id: root,
            name: "_private",
            kind: LabelKind::Hidden
        })
        .binds_in_scope
    );

    let child_struct = |parent, name| {
        let field = find_field(FindFieldArgs {
            hir: &hir,
            st_id: parent,
            name,
            kind: LabelKind::Regular,
        });
        match hir.expr(hir.field_conjunct(field.conjuncts.start).value) {
            HirExpr::Struct { struct_id, .. } => *struct_id,
            other => panic!("expected struct {name}, got {other:?}"),
        }
    };
    let fields = hir.hir_struct(child_struct(child_struct(root, "outer"), "fields"));
    let dynamic = hir.dynamic_field_list(fields.dynamic_fields);
    assert_eq!(dynamic.len(), 2);
    for (&id, (key_alias, value_alias, constraint, prefix)) in dynamic.iter().zip([
        ("Key", "Value", FieldConstraint::Required, "(Key)"),
        ("Text", "Alias", FieldConstraint::Optional, r#""\(Text)""#),
    ]) {
        let field = hir.dynamic_field(id);
        assert_eq!(field.constraint, constraint);
        assert!(span_text(field.span).starts_with(prefix));
        assert_eq!(hir.attr_list(field.attrs).len(), 1);
        let key_ref = match hir.expr(field.key) {
            HirExpr::Interpolate { parts, .. } => {
                let expr = hir
                    .interp_parts(*parts)
                    .iter()
                    .find_map(|part| match part {
                        HirInterpPart::Expr { expr, .. } => Some(*expr),
                        _ => None,
                    })
                    .expect("interpolated reference");
                hir.expr(expr)
            }
            key => key,
        };
        assert!(matches!(
            key_ref,
            HirExpr::Ref {
                reference: ResolvedRef::Let { .. },
                ..
            }
        ));
        assert!(matches!(
            hir.expr(field.value),
            HirExpr::Ref { reference: ResolvedRef::Alias { slot, .. }, .. }
                if *slot == field.key_alias.unwrap().slot
        ));
        for (alias_name, target) in [
            (key_alias, HirAliasTarget::DynamicLabel { dyn_field: id }),
            (value_alias, HirAliasTarget::DynamicValue { dyn_field: id }),
        ] {
            let alias = hir
                .alias_list(fields.aliases)
                .iter()
                .map(|&alias_id| hir.alias(alias_id))
                .find(|alias| alias.target == target)
                .unwrap();
            assert_eq!(span_text(alias.span), alias_name);
        }
    }
}

#[test]
fn alias_and_let_collisions_keep_scope_specific_diagnostics() {
    let mut interner = FxInterner::default();
    let name = interner.intern_str("x");
    let file = FileId::new(0);
    let first = Span::new(file, 0, 1);
    let field = Span::new(file, 2, 3);
    let last = Span::new(file, 4, 5);
    let mut resolver = CueScopeResolver::default();
    let mut diags = VecDiagnosticSink::new();
    resolver.begin_package(PkgId::new(1));
    resolver.begin_file(file);

    assert_eq!(
        resolver.declare_alias(ScopeResolverDeclareAliasArgs {
            name,
            span: first,
            interner: &interner,
            diags: &mut diags
        }),
        Some(0)
    );
    resolver.mark_file_field(ScopeResolverMarkFileFieldArgs {
        name,
        span: field,
        interner: &interner,
        diags: &mut diags,
    });
    assert_eq!(
        resolver.declare_let(ScopeResolverDeclareLetArgs {
            name,
            span: last,
            interner: &interner,
            diags: &mut diags
        }),
        None
    );

    resolver.push_scope(ScopeKind::Struct);
    assert_eq!(
        resolver.declare_let(ScopeResolverDeclareLetArgs {
            name,
            span: first,
            interner: &interner,
            diags: &mut diags
        }),
        Some(0)
    );
    assert_eq!(
        resolver.declare_alias(ScopeResolverDeclareAliasArgs {
            name,
            span: last,
            interner: &interner,
            diags: &mut diags
        }),
        None
    );

    let expected = [
        (
            "let 'x' conflicts with alias 'x' in the same scope",
            "previous alias here",
        ),
        (
            "alias 'x' redeclared in the same scope",
            "previously declared here",
        ),
    ];
    assert_eq!(diags.diagnostics().len(), expected.len());
    for (diag, (message, secondary)) in diags.diagnostics().iter().zip(expected) {
        assert_eq!(diag.code.as_deref(), Some(E_DUPLICATE_BINDING));
        assert_eq!(diag.message, message);
        assert_eq!(diag.span, last);
        assert_eq!(diag.secondary.len(), 1);
        assert_eq!(diag.secondary[0].span, first);
        assert_eq!(diag.secondary[0].message.as_deref(), Some(secondary));
    }
}

#[test]
fn eager_literals_interpolations_numbers_postfix_and_disjunctions() {
    let src = r##"
package literals

iDec: 42
iHex: 0xBad_Face
iOct: 0o755
iBin: 0b1010_0101
iSi: 1.5G
iIec: 1.3Ki
f1: 1.0
f2: .5
fSci: 2.718e-2

sSimple: "hello\n\"world\""
sMulti: """
    line1
    line2
    """
sHash: #"raw \n \#t"#
bLit: 'abc\x00\377'

interpStr: "pre \(iDec) mid \(iSi) post"
interpBytes: 'head \x01\(iDec) tail'

openSchema: base...
optField?: int
optRef: optField?
listOpen: #[1, 2]
listEll: [1, ...int]
disj: *1 | *(2 | 3) | 4
sliceCall: fn(xs[1:3], xs...)
fn: _
xs: [1, 2, 3, 4]
base: { a: 1 }
"##;

    let (pkg_id, hir, diags) = compile_single(src);
    assert!(
        !diags.has_errors(),
        "unexpected errors: {:?}",
        diags.diagnostics()
    );
    let root = hir.package(pkg_id).root_struct;

    let get_val = |name: &str| {
        let f = find_field(FindFieldArgs {
            hir: &hir,
            st_id: root,
            name,
            kind: LabelKind::Regular,
        });
        hir.expr(hir.field_conjunct(f.conjuncts.start).value)
    };

    assert!(matches!(
        get_val("iDec"),
        HirExpr::Int {
            value: CueInt::Small(42),
            ..
        }
    ));
    assert!(matches!(
        get_val("iHex"),
        HirExpr::Int {
            value: CueInt::Small(0x00ba_dface),
            ..
        }
    ));
    assert!(matches!(
        get_val("iOct"),
        HirExpr::Int {
            value: CueInt::Small(0o755),
            ..
        }
    ));
    assert!(matches!(
        get_val("iBin"),
        HirExpr::Int {
            value: CueInt::Small(0b1010_0101),
            ..
        }
    ));
    assert!(matches!(
        get_val("iSi"),
        HirExpr::Int {
            value: CueInt::Small(1_500_000_000),
            ..
        }
    ));
    assert!(matches!(
        get_val("iIec"),
        HirExpr::Int {
            value: CueInt::Small(1331),
            ..
        }
    ));

    match get_val("f1") {
        HirExpr::Float { value, .. } => assert_eq!(value, &parse_cue_float("1.0").unwrap()),
        other => panic!("expected Float, got {other:?}"),
    }
    match get_val("f2") {
        HirExpr::Float { value, .. } => assert_eq!(value, &parse_cue_float("0.5").unwrap()),
        other => panic!("expected Float, got {other:?}"),
    }
    match get_val("fSci") {
        HirExpr::Float { value, .. } => assert_eq!(value, &parse_cue_float("2.718e-2").unwrap()),
        other => panic!("expected Float, got {other:?}"),
    }

    match get_val("sSimple") {
        HirExpr::String { value, .. } => assert_eq!(hir.str(*value), "hello\n\"world\""),
        other => panic!("expected String, got {other:?}"),
    }
    match get_val("sMulti") {
        HirExpr::String { value, .. } => assert_eq!(hir.str(*value), "line1\nline2"),
        other => panic!("expected String, got {other:?}"),
    }
    match get_val("sHash") {
        HirExpr::String { value, .. } => assert_eq!(hir.str(*value), "raw \\n \t"),
        other => panic!("expected String, got {other:?}"),
    }
    match get_val("bLit") {
        HirExpr::Bytes { value, .. } => assert_eq!(hir.bytes(*value), b"abc\x00\xff"),
        other => panic!("expected Bytes, got {other:?}"),
    }

    match get_val("interpStr") {
        HirExpr::Interpolate {
            is_bytes: false,
            parts,
            ..
        } => {
            let parts = hir.interp_parts(*parts);
            assert_eq!(parts.len(), 5);
            assert!(
                matches!(parts[0], HirInterpPart::Str { value, .. } if hir.str(value) == "pre ")
            );
            assert!(
                matches!(parts[2], HirInterpPart::Str { value, .. } if hir.str(value) == " mid ")
            );
            assert!(
                matches!(parts[4], HirInterpPart::Str { value, .. } if hir.str(value) == " post")
            );
        }
        other => panic!("expected String Interpolate, got {other:?}"),
    }

    match get_val("interpBytes") {
        HirExpr::Interpolate {
            is_bytes: true,
            parts,
            ..
        } => {
            let parts = hir.interp_parts(*parts);
            assert_eq!(parts.len(), 3);
            assert!(
                matches!(parts[0], HirInterpPart::Bytes { value, .. } if hir.bytes(value) == b"head \x01")
            );
            assert!(
                matches!(parts[2], HirInterpPart::Bytes { value, .. } if hir.bytes(value) == b" tail")
            );
        }
        other => panic!("expected Bytes Interpolate, got {other:?}"),
    }

    assert!(matches!(get_val("openSchema"), HirExpr::PostfixOpen { .. }));
    assert!(matches!(get_val("optRef"), HirExpr::PostfixOptional { .. }));
    assert!(matches!(
        get_val("listOpen"),
        HirExpr::List {
            closed_hash: true,
            ..
        }
    ));
    assert!(matches!(
        get_val("listEll"),
        HirExpr::List {
            ellipsis: Some(_),
            ..
        }
    ));

    // Disjunction `*1 | *(2 | 3) | 4` -> 4 flattened arms with defaults [true, true, true, false]
    match get_val("disj") {
        HirExpr::Disjunction {
            arms,
            has_defaults: true,
            ..
        } => {
            let arm_slice = hir.disjunction_arms(*arms);
            let defaults: Vec<bool> = arm_slice.iter().map(|a| a.is_default).collect();
            assert_eq!(defaults, vec![true, true, true, false]);
        }
        other => panic!("expected Disjunction, got {other:?}"),
    }

    // Also test standalone compile_expr
    let mut diags2 = VecDiagnosticSink::new();
    let (ast_e, ast_a) = parse_expr(FileId::new(0), "1 + 2 * 3", &mut diags2);
    let (hir_e, hir_a) = compile_expr(CompileExprArgs {
        expr: ast_e,
        ast: &ast_a,
        pkg_id: PkgId::ROOT,
        diags: &mut diags2,
    });
    assert!(!diags2.has_errors());
    assert!(matches!(
        hir_a.expr(hir_e),
        HirExpr::Binary {
            op: HirBinaryOp::Add,
            ..
        }
    ));
}

#[test]
fn diagnostics_on_unbound_duplicate_conflicts_and_permissive_mode() {
    let cases = [
        ("a: missingVar\n", E_UNBOUND_IDENT),
        ("a: __unknownBuiltin\n", E_UNKNOWN_RESERVED_IDENT),
        ("\"quotedOnly\": 1\nb: quotedOnly\n", E_UNBOUND_IDENT),
        ("let x = 1\nlet x = 2\n", E_DUPLICATE_BINDING),
        ("a~X: 1\nb~X: 2\n", E_DUPLICATE_BINDING),
        ("let a = 1\na: 2\n", E_FIELD_ALIAS_CONFLICT),
        ("a: 2\nlet a = 1\n", E_FIELD_ALIAS_CONFLICT),
        (
            "import \"strings\"\nimport \"other/strings\"\n",
            E_DUPLICATE_BINDING,
        ),
        ("import \"strings\"\nstrings: 1\n", E_FIELD_ALIAS_CONFLICT),
        ("xs: [1]\na: [for k, k in xs { k }]\n", E_DUPLICATE_BINDING),
        ("a: { _: 1 }\n", E_INVALID_BINDING),
        ("let _ = 1\n", E_INVALID_BINDING),
        ("a: *1\n", E_MISPLACED_DEFAULT),
        ("a: { k: string, [k]: int }\n", E_PATTERN_SELF_REF),
        ("a: { let s = string, [s]: int }\n", E_PATTERN_SELF_REF),
        (
            "pat: [K=string]~(PK, PV): { key: K }\n",
            E_DUPLICATE_BINDING,
        ),
    ];

    for (src, expected_code) in cases {
        let (_, _, diags) = compile_single(src);
        assert!(
            diags.has_errors(),
            "expected diagnostic {expected_code} for:\n{src}"
        );
        assert!(
            diags
                .diagnostics()
                .iter()
                .any(|d| d.code.as_deref() == Some(expected_code)),
            "expected {expected_code} for:\n{src}\ngot: {:?}",
            diags.diagnostics()
        );
    }

    // Mismatched package declarations across files
    let mut diags = VecDiagnosticSink::new();
    let (f1, a1) = parse_file(FileId::new(0), "package alpha\na: 1\n", &mut diags);
    let (f2, a2) = parse_file(FileId::new(1), "package beta\nb: 2\n", &mut diags);
    let _ = compile_package(
        &[ParsedFile::new(&f1, &a1), ParsedFile::new(&f2, &a2)],
        PkgId::new(1),
        &mut diags,
    );
    assert!(
        diags
            .diagnostics()
            .iter()
            .any(|d| d.code.as_deref() == Some(E_PACKAGE_MISMATCH))
    );

    // Permissive mode lowers unbound identifiers to HirExpr::Unresolved with 0 errors!
    let mut pdiags = VecDiagnosticSink::new();
    let (pf, pa) = parse_file(FileId::new(0), "a: fromSiblingFile + 1\n", &mut pdiags);
    let mut hir = HirArena::new();
    let mut compiler = CueCompiler::with_config(CompilerConfig {
        permissive_unresolved: true,
        check_pattern_self_refs: true,
    });
    let pkg_id = compiler.compile_file(CompilerCompileFileArgs {
        file: &pf,
        ast: &pa,
        pkg_id: PkgId::ROOT,
        hir: &mut hir,
        diags: &mut pdiags,
    });
    assert!(
        !pdiags.has_errors(),
        "unexpected errors: {:?}",
        pdiags.diagnostics()
    );
    let root = hir.package(pkg_id).root_struct;
    let af = find_field(FindFieldArgs {
        hir: &hir,
        st_id: root,
        name: "a",
        kind: LabelKind::Regular,
    });
    let HirExpr::Binary { lhs, .. } = hir.expr(hir.field_conjunct(af.conjuncts.start).value) else {
        panic!("expected Binary");
    };
    assert!(matches!(hir.expr(*lhs), HirExpr::Unresolved { .. }));
}

struct StatsVisitor {
    structs: usize,
    fields: usize,
    exprs: usize,
    refs: usize,
    unaries: usize,
    bounds: usize,
}

impl HirVisitor for StatsVisitor {
    fn visit_struct(&mut self, arena: &HirArena, struct_id: HirStructId) {
        self.structs += 1;
        walk_struct(self, arena, struct_id);
    }
    fn visit_field(&mut self, arena: &HirArena, field_id: HirFieldId) {
        self.fields += 1;
        walk_field(self, arena, field_id);
    }
    fn visit_expr(&mut self, arena: &HirArena, expr_id: HirExprId) {
        self.exprs += 1;
        match arena.expr(expr_id) {
            HirExpr::Unary {
                op: HirUnaryOp::Neg,
                ..
            } => self.unaries += 1,
            HirExpr::Bound {
                op: BoundOp::Ne, ..
            } => self.bounds += 1,
            _ => {}
        }
        walk_expr(self, arena, expr_id);
    }
    fn visit_ref(&mut self, _arena: &HirArena, _reference: ResolvedRef, _span: rscue_core::Span) {
        self.refs += 1;
    }
}

#[test]
fn static_dispatch_traits_arena_and_hir_visitor() {
    struct CompileViaTraitsArgs<'a0, 'a1, 'a2, 'a3, 'a4, C: Compiler> {
        compiler: &'a0 mut C,
        file: &'a1 rscue_parser::File,
        ast: &'a2 AstArena,
        hir: &'a3 mut HirArena,
        diags: &'a4 mut VecDiagnosticSink,
    }

    fn compile_via_traits<C: Compiler>(
        CompileViaTraitsArgs {
            compiler,
            file,
            ast,
            hir,
            diags,
        }: CompileViaTraitsArgs<'_, '_, '_, '_, '_, C>,
    ) -> HirPackageId {
        compiler.compile_file(CompilerCompileFileArgs {
            file,
            ast,
            pkg_id: PkgId::new(42),
            hir,
            diags,
        })
    }

    let src = r"
package trait_test

a: b: !=0
c: [for x in [1, 2] { -x }]
";
    let mut diags = VecDiagnosticSink::new();
    let (file, ast) = parse_file(FileId::new(0), src, &mut diags);
    let mut hir = HirArena::new();
    let mut compiler =
        CueCompiler::with_resolver(CompilerConfig::default(), CueScopeResolver::new());
    let pkg_id = compile_via_traits(CompileViaTraitsArgs {
        compiler: &mut compiler,
        file: &file,
        ast: &ast,
        hir: &mut hir,
        diags: &mut diags,
    });
    assert!(!diags.has_errors());

    // Verify Arena trait on HirArena
    let pkg = <HirArena as Arena<HirPackageId, _>>::get(&hir, pkg_id);
    assert_eq!(pkg.pkg_id, PkgId::new(42));

    // Verify HirVisitor walks all nodes cleanly

    let mut stats = StatsVisitor {
        structs: 0,
        fields: 0,
        exprs: 0,
        refs: 0,
        unaries: 0,
        bounds: 0,
    };
    stats.visit_package(&hir, pkg_id);
    assert_eq!(stats.structs, 3); // root + `a: { b: !0 }` + `{ -x }`
    assert_eq!(stats.fields, 3); // a, b, c
    assert_eq!(stats.bounds, 1); // !0
    assert_eq!(stats.unaries, 1); // -x
    assert_eq!(stats.refs, 1); // x
    assert!(stats.exprs >= 7);
}

#[test]
fn all_universe_symbols_struct_attrs_operators_and_for_shadowing() {
    // 1. Verify every UniverseSymbol and its `__*` equivalent resolves cleanly
    let pairs = [
        ("self", "__self", UniverseSymbol::SelfValue),
        ("bool", "__bool", UniverseSymbol::Bool),
        ("int", "__int", UniverseSymbol::Int),
        ("float", "__float", UniverseSymbol::Float),
        ("number", "__number", UniverseSymbol::Number),
        ("string", "__string", UniverseSymbol::String),
        ("bytes", "__bytes", UniverseSymbol::Bytes),
        ("rune", "__rune", UniverseSymbol::Rune),
        ("uint", "__uint", UniverseSymbol::Uint),
        ("uint8", "__uint8", UniverseSymbol::Uint8),
        ("uint16", "__uint16", UniverseSymbol::Uint16),
        ("uint32", "__uint32", UniverseSymbol::Uint32),
        ("uint64", "__uint64", UniverseSymbol::Uint64),
        ("uint128", "__uint128", UniverseSymbol::Uint128),
        ("int8", "__int8", UniverseSymbol::Int8),
        ("int16", "__int16", UniverseSymbol::Int16),
        ("int32", "__int32", UniverseSymbol::Int32),
        ("int64", "__int64", UniverseSymbol::Int64),
        ("int128", "__int128", UniverseSymbol::Int128),
        ("float32", "__float32", UniverseSymbol::Float32),
        ("float64", "__float64", UniverseSymbol::Float64),
        ("len", "__len", UniverseSymbol::Len),
        ("close", "__close", UniverseSymbol::Close),
        ("and", "__and", UniverseSymbol::And),
        ("or", "__or", UniverseSymbol::Or),
        ("div", "__div", UniverseSymbol::Div),
        ("mod", "__mod", UniverseSymbol::Mod),
        ("quo", "__quo", UniverseSymbol::Quo),
        ("rem", "__rem", UniverseSymbol::Rem),
        ("error", "__error", UniverseSymbol::Error),
    ];

    assert_eq!(UniverseSymbol::lookup("_"), Some(UniverseSymbol::Top));
    assert_eq!(UniverseSymbol::lookup("null"), Some(UniverseSymbol::Null));
    assert_eq!(UniverseSymbol::lookup("true"), Some(UniverseSymbol::True));
    assert_eq!(UniverseSymbol::lookup("false"), Some(UniverseSymbol::False));

    let mut src = String::from("package uni\n");
    for (i, (plain, dbl, _)) in pairs.iter().enumerate() {
        let _ = write!(src, "p{i}: {plain}\nd{i}: {dbl}\n");
    }
    let (pkg_id, hir, diags) = compile_single(&src);
    assert!(!diags.has_errors(), "{:?}", diags.diagnostics());
    let root = hir.package(pkg_id).root_struct;
    for (i, (_, _, sym)) in pairs.iter().enumerate() {
        let pf = find_field(FindFieldArgs {
            hir: &hir,
            st_id: root,
            name: &format!("p{i}"),
            kind: LabelKind::Regular,
        });
        let df = find_field(FindFieldArgs {
            hir: &hir,
            st_id: root,
            name: &format!("d{i}"),
            kind: LabelKind::Regular,
        });
        assert!(matches!(
            hir.expr(hir.field_conjunct(pf.conjuncts.start).value),
            HirExpr::Ref { reference: ResolvedRef::Universe(s), .. } if *s == *sym
        ));
        assert!(matches!(
            hir.expr(hir.field_conjunct(df.conjuncts.start).value),
            HirExpr::Ref { reference: ResolvedRef::Universe(s), .. } if *s == *sym
        ));
    }

    // 2. Verify struct-level attr deduplication, for `x in x` shadowing, blank `for _, _`,
    // `otherwise`/`fallback` fallbacks, and all binary/unary/bound/index/slice ops.
    let src2 = r#"
package ops

st: #{
    @tag(one)
    @tag(one)
    @tag(two)
    x: [1, 2, 3]
    shadowFor: [
        for x in x {
            v: x
        } otherwise {
            v: 0
        },
    ]
    blankFor: [
        for _, _ in x try {
            ok: 1
        } fallback {
            ok: 0
        },
    ]
    idx: x[0]
    sl: x[0:2]
    slOpen: x[:]
    un: +1 - -2
    negBool: !false
    bounds: !=0 & <10 & <=9 & >1 & >=2 & =~"a" & !~"b"
    bins: (1 + 2 - 3 * 4 / 2) == 1 && true || false & int != 0 || 1 < 2 && 2 <= 2 && 3 > 1 && 3 >= 3
}
"#;
    let (pkg_id2, hir2, diags2) = compile_single(src2);
    assert!(!diags2.has_errors(), "{:?}", diags2.diagnostics());
    let root2 = hir2.package(pkg_id2).root_struct;
    let st_f = find_field(FindFieldArgs {
        hir: &hir2,
        st_id: root2,
        name: "st",
        kind: LabelKind::Regular,
    });
    let HirExpr::Struct {
        struct_id: st_id, ..
    } = hir2.expr(hir2.field_conjunct(st_f.conjuncts.start).value)
    else {
        panic!("expected Struct");
    };
    let st_node = hir2.hir_struct(*st_id);
    assert!(st_node.closed_hash);
    let st_attrs = hir2.attr_list(st_node.attrs);
    assert_eq!(st_attrs.len(), 2); // `@tag(one)` deduplicated + `@tag(two)`
    assert_eq!(hir2.attr(st_attrs[0]).target, AttrTarget::Struct);
    assert_eq!(hir2.attr(st_attrs[0]).dedup_key(&hir2), "@tag(one)");
    assert_eq!(hir2.attr(st_attrs[1]).dedup_key(&hir2), "@tag(two)");

    // Check `for x in x`
    let sf = find_field(FindFieldArgs {
        hir: &hir2,
        st_id: *st_id,
        name: "shadowFor",
        kind: LabelKind::Regular,
    });
    let HirExpr::List {
        elems: sf_elems, ..
    } = hir2.expr(hir2.field_conjunct(sf.conjuncts.start).value)
    else {
        panic!("expected List");
    };
    let HirExpr::Comprehension { comp_id, .. } = hir2.expr(hir2.expr_list(*sf_elems)[0]) else {
        panic!("expected Comprehension");
    };
    let comp = hir2.comprehension(*comp_id);
    let HirClause::For {
        source,
        value: v_bind,
        ..
    } = hir2.clause(hir2.clause_list(comp.clauses)[0])
    else {
        panic!("expected For");
    };
    assert!(!v_bind.is_blank());
    // `source` is `st.x` -> Field { depth: 0, label: x }!
    assert!(matches!(
        hir2.expr(*source),
        HirExpr::Ref {
            reference: ResolvedRef::Field { depth: 0, .. },
            ..
        }
    ));
    // `v: x` inside body struct -> Let { depth: 1, slot: 0 }!
    let HirExpr::Struct {
        struct_id: body_st, ..
    } = hir2.expr(comp.body)
    else {
        panic!("expected body struct");
    };
    let vf = find_field(FindFieldArgs {
        hir: &hir2,
        st_id: *body_st,
        name: "v",
        kind: LabelKind::Regular,
    });
    assert!(matches!(
        hir2.expr(hir2.field_conjunct(vf.conjuncts.start).value),
        HirExpr::Ref {
            reference: ResolvedRef::Let { depth: 1, slot: 0 },
            ..
        }
    ));
    assert_eq!(comp.fallback.unwrap().kind, FallbackKind::Otherwise);

    // Check `for _, _ in x try { ... } fallback { ... }`
    let bf = find_field(FindFieldArgs {
        hir: &hir2,
        st_id: *st_id,
        name: "blankFor",
        kind: LabelKind::Regular,
    });
    let HirExpr::List {
        elems: bf_elems, ..
    } = hir2.expr(hir2.field_conjunct(bf.conjuncts.start).value)
    else {
        panic!("expected List");
    };
    let HirExpr::Comprehension {
        comp_id: bf_comp_id,
        ..
    } = hir2.expr(hir2.expr_list(*bf_elems)[0])
    else {
        panic!("expected Comprehension");
    };
    let bf_comp = hir2.comprehension(*bf_comp_id);
    let bf_clauses = hir2.clause_list(bf_comp.clauses);
    assert_eq!(bf_clauses.len(), 2);
    let HirClause::For {
        key: bk, value: bv, ..
    } = hir2.clause(bf_clauses[0])
    else {
        panic!("expected For");
    };
    assert!(bk.unwrap().is_blank());
    assert!(bv.is_blank());
    assert!(matches!(
        hir2.clause(bf_clauses[1]),
        HirClause::Try {
            binding: None,
            value: None,
            ..
        }
    ));
    assert_eq!(bf_comp.fallback.unwrap().kind, FallbackKind::Fallback);
}
