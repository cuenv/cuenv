//! Comprehensive integration tests for all 22 CUE stdlib & universe packages in `rscue-stdlib`.
#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]

use rscue_core::value::{Closed, Optional};
use std::sync::Arc;

use num_bigint::BigInt;
use rscue_core::intern::LabelKind;
use rscue_core::num::{CueInt, parse_cue_float, parse_cue_int};
use rscue_core::value::{
    BottomKind, BoundOp, FieldInfo, MaterializedList, MaterializedStruct, MaterializedValue,
    ValidatorConstraint, ValidatorFn, ValueKind, ValueView, ValueViewExt,
};
use rscue_stdlib::helpers::materialize_view;
use rscue_stdlib::{
    BuiltinFn, BuiltinMode, DefaultStdlibRegistry, StdlibPackage, StdlibRegistry,
    is_sorted_with_comparator, sort_with_comparator,
};

fn int_v(n: i64) -> MaterializedValue {
    MaterializedValue::int(n)
}

fn float_v(s: &str) -> MaterializedValue {
    MaterializedValue::Float(Some(parse_cue_float(s).expect("valid float")))
}

fn str_v(s: &str) -> MaterializedValue {
    MaterializedValue::string(s)
}

fn bytes_v(b: &[u8]) -> MaterializedValue {
    MaterializedValue::bytes(b.to_vec())
}

fn list_v(elems: Vec<MaterializedValue>) -> MaterializedValue {
    MaterializedValue::List(MaterializedList::closed(elems))
}

fn hidden_info(label: &str) -> FieldInfo {
    let mut info = FieldInfo::regular(label);
    info.label_kind = LabelKind::Hidden;
    info.is_hidden = true;
    info
}

fn field(v: &dyn ValueView, key: &str) -> MaterializedValue {
    let f = v
        .lookup_field(key)
        .unwrap_or_else(|| panic!("missing field '{key}'"));
    materialize_view(f).expect("materialize field")
}

fn elem(v: &dyn ValueView, idx: usize) -> MaterializedValue {
    let e = v
        .list_elem(idx)
        .unwrap_or_else(|| panic!("missing list elem [{idx}]"));
    materialize_view(e).expect("materialize elem")
}

struct CallPkgArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    reg: &'a0 DefaultStdlibRegistry,
    pkg: &'a1 str,
    sym: &'a2 str,
    args: &'a3 [&'a4 dyn ValueView],
}

fn call_pkg(
    CallPkgArgs {
        reg,
        pkg,
        sym,
        args,
    }: CallPkgArgs<'_, '_, '_, '_, '_>,
) -> MaterializedValue {
    let builtin = reg
        .lookup_builtin(pkg, sym)
        .unwrap_or_else(|| panic!("missing builtin {pkg}.{sym}"));
    builtin
        .call(args)
        .unwrap_or_else(|e| panic!("{pkg}.{sym} unexpectedly failed: {e}"))
}

struct CallPkgErrArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    reg: &'a0 DefaultStdlibRegistry,
    pkg: &'a1 str,
    sym: &'a2 str,
    args: &'a3 [&'a4 dyn ValueView],
}

fn call_pkg_err(
    CallPkgErrArgs {
        reg,
        pkg,
        sym,
        args,
    }: CallPkgErrArgs<'_, '_, '_, '_, '_>,
) -> rscue_core::value::ValidatorError {
    let builtin = reg
        .lookup_builtin(pkg, sym)
        .unwrap_or_else(|| panic!("missing builtin {pkg}.{sym}"));
    builtin
        .call(args)
        .expect_err(&format!("{pkg}.{sym} unexpectedly succeeded"))
}

struct MakeValidatorArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    reg: &'a0 DefaultStdlibRegistry,
    pkg: &'a1 str,
    sym: &'a2 str,
    args: &'a3 [&'a4 dyn ValueView],
}

fn make_validator(
    MakeValidatorArgs {
        reg,
        pkg,
        sym,
        args,
    }: MakeValidatorArgs<'_, '_, '_, '_, '_>,
) -> Arc<dyn ValidatorConstraint> {
    let builtin = reg
        .lookup_builtin(pkg, sym)
        .unwrap_or_else(|| panic!("missing builtin {pkg}.{sym}"));
    builtin
        .as_validator(args)
        .unwrap_or_else(|e| panic!("as_validator failed for {pkg}.{sym}: {e}"))
}

#[test]
fn registry_and_traits_smoke() {
    let reg = DefaultStdlibRegistry::new();
    let expected_pkgs = [
        "",
        "strings",
        "list",
        "struct",
        "encoding/json",
        "encoding/yaml",
        "regexp",
        "strconv",
        "math",
        "math/bits",
        "path",
        "net",
        "time",
        "encoding/base64",
        "encoding/hex",
        "encoding/csv",
        "crypto/sha256",
        "crypto/sha512",
        "crypto/md5",
        "uuid",
        "html",
        "text/template",
    ];
    for p in expected_pkgs {
        assert!(reg.has_package(p), "missing package '{p}'");
        let pkg: &dyn StdlibPackage = reg.get_package(p).unwrap();
        assert_eq!(pkg.import_path(), p);
        assert_ne!(pkg.symbol_names(), [] as [&str; 0]);
    }
    assert_eq!(reg.len(), 22);

    // Object-safe trait boundary check
    let dyn_reg: &dyn StdlibRegistry = &reg;
    let b: &Arc<dyn BuiltinFn> = dyn_reg.lookup_builtin("strings", "MinRunes").unwrap();
    assert_eq!(b.symbol_name(), "MinRunes");
    assert_eq!(b.package_path(), "strings");
    assert_eq!(b.mode(), BuiltinMode::Validator);
    assert_eq!(b.arity(), (1, 2));
    let vfn: &dyn ValidatorFn = b.as_ref();
    assert_eq!(vfn.name(), "strings.MinRunes");

    let n = int_v(3);
    let val_res = vfn.call(&[&n]).unwrap();
    assert_eq!(val_res.kind(), ValueKind::Validator);
    let c = val_res.validator().unwrap();
    assert!(c.validate(&str_v("abc")).is_ok());
    assert!(c.validate(&str_v("ab")).is_err());

    // Zero-arg bare validator check
    let ip_builtin = reg.lookup_builtin("net", "IP").unwrap();
    let ip_v = ip_builtin.zero_arg_validator().unwrap();
    assert!(ip_v.validate(&str_v("127.0.0.1")).is_ok());
    assert!(ip_v.validate(&str_v("not-an-ip")).is_err());
}

#[test]
fn universe_builtins() {
    let reg = DefaultStdlibRegistry::new();

    // len on UTF-8 strings (byte count), bytes, lists (closed & open), structs (regular exported only)
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "",
            sym: "len",
            args: &[&str_v("héllo")]
        }),
        int_v(6)
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "",
            sym: "len",
            args: &[&bytes_v(b"abc")]
        }),
        int_v(3)
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "",
            sym: "len",
            args: &[&list_v(vec![int_v(1), int_v(2)])]
        }),
        int_v(2)
    );
    let open_l = MaterializedValue::List(MaterializedList::open(vec![int_v(1), int_v(2)], None));
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "",
            sym: "len",
            args: &[&open_l]
        }),
        int_v(2)
    );

    let st = MaterializedValue::Struct(
        MaterializedStruct::new()
            .with_field("a", int_v(1))
            .with_field_info(FieldInfo::regular("b").optional(Optional::Yes), int_v(2))
            .with_field_info(FieldInfo::definition("#D"), int_v(3))
            .with_field_info(hidden_info("_h"), int_v(4)),
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "",
            sym: "len",
            args: &[&st]
        }),
        int_v(1)
    );
    assert_eq!(
        call_pkg_err(CallPkgErrArgs {
            reg: &reg,
            pkg: "",
            sym: "len",
            args: &[&int_v(42)]
        })
        .kind,
        BottomKind::EvalError
    );

    // div, mod, quo, rem matching Go CUE
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "",
            sym: "div",
            args: &[&int_v(-15), &int_v(4)]
        }),
        int_v(-4)
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "",
            sym: "mod",
            args: &[&int_v(-15), &int_v(4)]
        }),
        int_v(1)
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "",
            sym: "quo",
            args: &[&int_v(-15), &int_v(4)]
        }),
        int_v(-3)
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "",
            sym: "rem",
            args: &[&int_v(-15), &int_v(4)]
        }),
        int_v(-3)
    );
    assert_eq!(
        call_pkg_err(CallPkgErrArgs {
            reg: &reg,
            pkg: "",
            sym: "div",
            args: &[&int_v(1), &int_v(0)]
        })
        .kind,
        BottomKind::EvalError
    );

    // close, and, or, error
    let closed = call_pkg(CallPkgArgs {
        reg: &reg,
        pkg: "",
        sym: "close",
        args: &[&st],
    });
    assert!(closed.struct_is_closed());
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "",
            sym: "and",
            args: &[&list_v(vec![])]
        }),
        MaterializedValue::Top
    );

    let b1 = MaterializedValue::Bound(vec![(BoundOp::Ge, int_v(1))]);
    let b2 = MaterializedValue::Bound(vec![(BoundOp::Le, int_v(5))]);
    let unified = call_pkg(CallPkgArgs {
        reg: &reg,
        pkg: "",
        sym: "and",
        args: &[&list_v(vec![b1, b2])],
    });
    assert_eq!(unified.kind(), ValueKind::Bound);
    assert_eq!(unified.bound_len(), 2);

    assert_eq!(
        call_pkg_err(CallPkgErrArgs {
            reg: &reg,
            pkg: "",
            sym: "or",
            args: &[&list_v(vec![])]
        })
        .kind,
        BottomKind::Incomplete
    );
    let disj = call_pkg(CallPkgArgs {
        reg: &reg,
        pkg: "",
        sym: "or",
        args: &[&list_v(vec![int_v(1), int_v(2)])],
    });
    assert_eq!(disj.kind(), ValueKind::Disjunction);
    assert_eq!(disj.disjunction_len(), 2);

    let uerr = call_pkg_err(CallPkgErrArgs {
        reg: &reg,
        pkg: "",
        sym: "error",
        args: &[&str_v("boom")],
    });
    assert_eq!(uerr.kind, BottomKind::UserError);
    assert_eq!(uerr.message, "boom");
}

#[test]
fn strings_package_and_validators() {
    let reg = DefaultStdlibRegistry::new();

    // Go CUE ToTitle & ToCamel semantics (CRITICAL for platform-service.cue!)
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "strings",
            sym: "ToTitle",
            args: &[&str_v("foo")]
        }),
        str_v("Foo")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "strings",
            sym: "ToTitle",
            args: &[&str_v("foo bar baz")]
        }),
        str_v("Foo Bar Baz")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "strings",
            sym: "ToTitle",
            args: &[&str_v("foo-bar")]
        }),
        str_v("Foo-bar")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "strings",
            sym: "ToCamel",
            args: &[&str_v("Foo Bar")]
        }),
        str_v("foo bar")
    );

    // platform-service.cue pascalName pipeline:
    // strings.Join([for p in strings.Split("user-profiles", "-") {strings.ToTitle(p)}], "")
    let parts = call_pkg(CallPkgArgs {
        reg: &reg,
        pkg: "strings",
        sym: "Split",
        args: &[&str_v("user-profiles"), &str_v("-")],
    });
    let titled: Vec<MaterializedValue> = parts
        .iter_list()
        .map(|p| {
            call_pkg(CallPkgArgs {
                reg: &reg,
                pkg: "strings",
                sym: "ToTitle",
                args: &[p],
            })
        })
        .collect();
    let pascal = call_pkg(CallPkgArgs {
        reg: &reg,
        pkg: "strings",
        sym: "Join",
        args: &[&list_v(titled), &str_v("")],
    });
    assert_eq!(pascal, str_v("UserProfiles"));

    // rawkode-academy records.cue TXT chunking: Runes / SliceRunes / list.Range / list.Min
    let long_txt = str_v(&"a".repeat(300));
    let runes = call_pkg(CallPkgArgs {
        reg: &reg,
        pkg: "strings",
        sym: "Runes",
        args: &[&long_txt],
    });
    let size = call_pkg(CallPkgArgs {
        reg: &reg,
        pkg: "",
        sym: "len",
        args: &[&runes],
    });
    let ranges = call_pkg(CallPkgArgs {
        reg: &reg,
        pkg: "list",
        sym: "Range",
        args: &[&int_v(0), &size, &int_v(255)],
    });
    assert_eq!(ranges, list_v(vec![int_v(0), int_v(255)]));
    let first_chunk = call_pkg(CallPkgArgs {
        reg: &reg,
        pkg: "strings",
        sym: "SliceRunes",
        args: &[&long_txt, &int_v(0), &int_v(255)],
    });
    assert_eq!(first_chunk.as_str().unwrap().len(), 255);

    // Validators and dual-mode bool checks
    let min_r = make_validator(MakeValidatorArgs {
        reg: &reg,
        pkg: "strings",
        sym: "MinRunes",
        args: &[&int_v(3)],
    });
    assert!(min_r.validate(&str_v("héy")).is_ok()); // 3 runes, 4 bytes
    assert!(min_r.validate(&str_v("ab")).is_err());
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "strings",
            sym: "MinRunes",
            args: &[&str_v("ab"), &int_v(3)]
        }),
        MaterializedValue::Bool(Some(false))
    );

    let max_b = make_validator(MakeValidatorArgs {
        reg: &reg,
        pkg: "strings",
        sym: "MaxBytes",
        args: &[&int_v(3)],
    });
    assert!(max_b.validate(&str_v("hé")).is_ok()); // 3 bytes
    assert!(max_b.validate(&str_v("héy")).is_err()); // 4 bytes

    assert!(
        make_validator(MakeValidatorArgs {
            reg: &reg,
            pkg: "strings",
            sym: "HasPrefix",
            args: &[&str_v("pre")]
        })
        .validate(&str_v("prefix"))
        .is_ok()
    );
    assert!(
        make_validator(MakeValidatorArgs {
            reg: &reg,
            pkg: "strings",
            sym: "Contains",
            args: &[&str_v("mid")]
        })
        .validate(&str_v("xmidy"))
        .is_ok()
    );

    // Splitting, counting, replacing, slicing
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "strings",
            sym: "Split",
            args: &[&str_v(""), &str_v("")]
        }),
        list_v(vec![])
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "strings",
            sym: "Split",
            args: &[&str_v("abc"), &str_v("")]
        }),
        list_v(vec![str_v("a"), str_v("b"), str_v("c")])
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "strings",
            sym: "SplitAfter",
            args: &[&str_v("a,b,"), &str_v(",")]
        }),
        list_v(vec![str_v("a,"), str_v("b,"), str_v("")])
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "strings",
            sym: "SplitN",
            args: &[&str_v("a,b,c"), &str_v(","), &int_v(2)]
        }),
        list_v(vec![str_v("a"), str_v("b,c")])
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "strings",
            sym: "Count",
            args: &[&str_v("aaa"), &str_v("")]
        }),
        int_v(4)
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "strings",
            sym: "Replace",
            args: &[&str_v("aaa"), &str_v(""), &str_v("x"), &int_v(2)]
        }),
        str_v("xaxaa")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "strings",
            sym: "ByteAt",
            args: &[&str_v("abc"), &int_v(1)]
        }),
        int_v(98)
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "strings",
            sym: "ByteSlice",
            args: &[&str_v("hello"), &int_v(1), &int_v(4)]
        }),
        bytes_v(b"ell")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "strings",
            sym: "SliceRunes",
            args: &[&str_v("héllo"), &int_v(1), &int_v(4)]
        }),
        str_v("éll")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "strings",
            sym: "Runes",
            args: &[&str_v("hé")]
        }),
        list_v(vec![int_v(104), int_v(233)])
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "strings",
            sym: "Fields",
            args: &[&str_v("  a\tb\n c  ")]
        }),
        list_v(vec![str_v("a"), str_v("b"), str_v("c")])
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "strings",
            sym: "TrimPrefix",
            args: &[&str_v("./foo"), &str_v("./")]
        }),
        str_v("foo")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "strings",
            sym: "TrimLeft",
            args: &[&str_v("__foo"), &str_v("_")]
        }),
        str_v("foo")
    );
}

#[test]
fn list_and_struct_packages() {
    let reg = DefaultStdlibRegistry::new();

    let nums = list_v(vec![int_v(1), int_v(3)]);
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "list",
            sym: "Avg",
            args: &[&nums]
        }),
        float_v("2")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "list",
            sym: "Sum",
            args: &[&nums]
        }),
        int_v(4)
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "list",
            sym: "Product",
            args: &[&list_v(vec![int_v(2), int_v(5)])]
        }),
        int_v(10)
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "list",
            sym: "Range",
            args: &[&int_v(0), &int_v(5), &int_v(2)]
        }),
        list_v(vec![int_v(0), int_v(2), int_v(4)])
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "list",
            sym: "FlattenN",
            args: &[
                &list_v(vec![
                    int_v(1),
                    list_v(vec![list_v(vec![int_v(2), int_v(3)]), list_v(vec![])]),
                    list_v(vec![int_v(4)])
                ]),
                &int_v(1)
            ]
        }),
        list_v(vec![
            int_v(1),
            list_v(vec![int_v(2), int_v(3)]),
            list_v(vec![]),
            int_v(4)
        ])
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "list",
            sym: "Reverse",
            args: &[&list_v(vec![int_v(1), int_v(2), int_v(3)])]
        }),
        list_v(vec![int_v(3), int_v(2), int_v(1)])
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "list",
            sym: "Contains",
            args: &[&list_v(vec![int_v(1)]), &float_v("1.0")]
        }),
        MaterializedValue::Bool(Some(true))
    );
    assert!(
        make_validator(MakeValidatorArgs {
            reg: &reg,
            pkg: "list",
            sym: "Contains",
            args: &[&str_v("select")]
        })
        .validate(&list_v(vec![str_v("select"), str_v("person")]))
        .is_ok()
    );

    // UniqueItems
    let uniq_v = make_validator(MakeValidatorArgs {
        reg: &reg,
        pkg: "list",
        sym: "UniqueItems",
        args: &[],
    });
    assert!(uniq_v.validate(&list_v(vec![int_v(1), int_v(2)])).is_ok());
    assert!(
        uniq_v
            .validate(&list_v(vec![int_v(1), float_v("1.0")]))
            .is_err()
    );

    // Sort with Ascending/Descending and custom comparator callback
    let asc = reg.lookup_constant("list", "Ascending").unwrap();
    let desc = reg.lookup_constant("list", "Descending").unwrap();
    let unsorted = list_v(vec![int_v(3), float_v("1.5"), int_v(2)]);
    let sorted = call_pkg(CallPkgArgs {
        reg: &reg,
        pkg: "list",
        sym: "Sort",
        args: &[&unsorted, asc],
    });
    assert_eq!(sorted, list_v(vec![float_v("1.5"), int_v(2), int_v(3)]));
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "list",
            sym: "IsSorted",
            args: &[&sorted, asc]
        }),
        MaterializedValue::Bool(Some(true))
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "list",
            sym: "Sort",
            args: &[&unsorted, desc]
        }),
        list_v(vec![int_v(3), int_v(2), float_v("1.5")])
    );

    let custom = sort_with_comparator(&list_v(vec![int_v(1), int_v(3), int_v(2)]), |a, b| {
        Ok(a.as_int().unwrap() > b.as_int().unwrap())
    })
    .unwrap();
    assert_eq!(custom, list_v(vec![int_v(3), int_v(2), int_v(1)]));
    assert!(
        is_sorted_with_comparator(
            &custom,
            |a, b| Ok(a.as_int().unwrap() > b.as_int().unwrap())
        )
        .unwrap()
    );

    // MatchN validator
    let match_v = make_validator(MakeValidatorArgs {
        reg: &reg,
        pkg: "list",
        sym: "MatchN",
        args: &[
            &MaterializedValue::Bound(vec![(BoundOp::Ge, int_v(2))]),
            &MaterializedValue::Int(None),
        ],
    });
    assert!(
        match_v
            .validate(&list_v(vec![int_v(1), str_v("a"), int_v(2)]))
            .is_ok()
    );
    assert!(
        match_v
            .validate(&list_v(vec![int_v(1), str_v("a")]))
            .is_err()
    );

    // struct package
    let obj = MaterializedValue::Struct(
        MaterializedStruct::new()
            .closed(Closed::Yes)
            .with_field("a", int_v(1))
            .with_field_info(FieldInfo::regular("b").optional(Optional::Yes), int_v(2))
            .with_field_info(FieldInfo::definition("#C"), int_v(3))
            .with_field_info(hidden_info("_d"), int_v(4)),
    );
    assert!(
        make_validator(MakeValidatorArgs {
            reg: &reg,
            pkg: "struct",
            sym: "MinFields",
            args: &[&int_v(1)]
        })
        .validate(&obj)
        .is_ok()
    );
    assert!(
        make_validator(MakeValidatorArgs {
            reg: &reg,
            pkg: "struct",
            sym: "MinFields",
            args: &[&int_v(2)]
        })
        .validate(&obj)
        .is_err()
    );
    assert!(
        make_validator(MakeValidatorArgs {
            reg: &reg,
            pkg: "struct",
            sym: "MaxFields",
            args: &[&int_v(1)]
        })
        .validate(&obj)
        .is_ok()
    );
    assert!(
        make_validator(MakeValidatorArgs {
            reg: &reg,
            pkg: "struct",
            sym: "HasField",
            args: &[&str_v("a")]
        })
        .validate(&obj)
        .is_ok()
    );
    assert!(
        make_validator(MakeValidatorArgs {
            reg: &reg,
            pkg: "struct",
            sym: "HasField",
            args: &[&str_v("b")]
        })
        .validate(&obj)
        .is_err()
    );
}

#[test]
fn encoding_json_and_yaml() {
    let reg = DefaultStdlibRegistry::new();

    // JSON formatting & arbitrary precision
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "encoding/json",
            sym: "Valid",
            args: &[&str_v(r#"{"a":[1,2]}"#)]
        }),
        MaterializedValue::Bool(Some(true))
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "encoding/json",
            sym: "Valid",
            args: &[&str_v("{bad}")]
        }),
        MaterializedValue::Bool(Some(false))
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "encoding/json",
            sym: "Indent",
            args: &[
                &str_v("{\"a\":{},\"b\":[1,2]}\n"),
                &str_v(">>"),
                &str_v("  ")
            ]
        }),
        str_v("{\n>>  \"a\": {},\n>>  \"b\": [\n>>    1,\n>>    2\n>>  ]\n>>}\n")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "encoding/json",
            sym: "HTMLEscape",
            args: &[&str_v("<a>&\u{2028}")]
        }),
        str_v("\\u003ca\\u003e\\u0026\\u2028")
    );

    let big_json = r#"{"big": 999999999999999999999999999999, "flt": 1.0, "sci": 1e5}"#;
    let unm = call_pkg(CallPkgArgs {
        reg: &reg,
        pkg: "encoding/json",
        sym: "Unmarshal",
        args: &[&str_v(big_json)],
    });
    assert_eq!(
        field(&unm, "big").as_int().unwrap(),
        &parse_cue_int("999999999999999999999999999999").unwrap()
    );
    assert_eq!(field(&unm, "flt").kind(), ValueKind::Float);
    assert_eq!(field(&unm, "sci").kind(), ValueKind::Float);

    // Validate rejects int 1 against float schema, accepts against number
    let float_schema = MaterializedValue::Struct(
        MaterializedStruct::new().with_field("x", MaterializedValue::Float(None)),
    );
    let num_schema = MaterializedValue::Struct(
        MaterializedStruct::new().with_field("x", MaterializedValue::Number),
    );
    assert_eq!(
        call_pkg_err(CallPkgErrArgs {
            reg: &reg,
            pkg: "encoding/json",
            sym: "Validate",
            args: &[&str_v(r#"{"x": 1}"#), &float_schema]
        })
        .kind,
        BottomKind::Conflict
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "encoding/json",
            sym: "Validate",
            args: &[&str_v(r#"{"x": 1}"#), &num_schema]
        }),
        MaterializedValue::Bool(Some(true))
    );

    // YAML 1.2 compliance
    let yml = "\
y1: yes
n1: no
on1: on
off1: off
t1: True
f1: FALSE
oct: 0o10
oct2: 010
flt: 1.0
items:
- a
- b
nested:
  - k: &ref hello
    v: *ref
  - - 1
    - 2
";
    let decoded = call_pkg(CallPkgArgs {
        reg: &reg,
        pkg: "encoding/yaml",
        sym: "Unmarshal",
        args: &[&str_v(yml)],
    });
    assert_eq!(field(&decoded, "y1"), str_v("yes"));
    assert_eq!(field(&decoded, "n1"), str_v("no"));
    assert_eq!(field(&decoded, "on1"), str_v("on"));
    assert_eq!(field(&decoded, "off1"), str_v("off"));
    assert_eq!(field(&decoded, "t1"), MaterializedValue::Bool(Some(true)));
    assert_eq!(field(&decoded, "f1"), MaterializedValue::Bool(Some(false)));
    assert_eq!(field(&decoded, "oct"), int_v(8));
    assert_eq!(field(&decoded, "oct2"), int_v(8));
    assert_eq!(field(&decoded, "flt").kind(), ValueKind::Float);
    assert_eq!(
        field(&decoded, "items"),
        list_v(vec![str_v("a"), str_v("b")])
    );
    let nested = field(&decoded, "nested");
    assert_eq!(field(&elem(&nested, 0), "v"), str_v("hello"));
    assert_eq!(elem(&nested, 1), list_v(vec![int_v(1), int_v(2)]));

    // Multi-document stream: Unmarshal rejects, UnmarshalStream returns list
    let multi = "---\na: 1\n---\na: 2\n";
    assert_eq!(
        call_pkg_err(CallPkgErrArgs {
            reg: &reg,
            pkg: "encoding/yaml",
            sym: "Unmarshal",
            args: &[&str_v(multi)]
        })
        .kind,
        BottomKind::EvalError
    );
    let stream_res = call_pkg(CallPkgArgs {
        reg: &reg,
        pkg: "encoding/yaml",
        sym: "UnmarshalStream",
        args: &[&str_v(multi)],
    });
    assert_eq!(stream_res.list_len(), 2);

    // Marshal / MarshalStream roundtrip including quoting & binary
    let obj_yaml = MaterializedValue::Struct(
        MaterializedStruct::new()
            .with_field("flag", str_v("yes"))
            .with_field("raw", bytes_v(b"hello"))
            .with_field("multi", str_v("line1\nline2")),
    );
    let marshaled = call_pkg(CallPkgArgs {
        reg: &reg,
        pkg: "encoding/yaml",
        sym: "Marshal",
        args: &[&obj_yaml],
    });
    let roundtrip = call_pkg(CallPkgArgs {
        reg: &reg,
        pkg: "encoding/yaml",
        sym: "Unmarshal",
        args: &[&marshaled],
    });
    assert_eq!(field(&roundtrip, "flag"), str_v("yes"));
    assert_eq!(field(&roundtrip, "raw"), bytes_v(b"hello"));
    assert_eq!(field(&roundtrip, "multi"), str_v("line1\nline2"));

    let stream_text = call_pkg(CallPkgArgs {
        reg: &reg,
        pkg: "encoding/yaml",
        sym: "MarshalStream",
        args: &[&list_v(vec![
            MaterializedValue::Struct(MaterializedStruct::new().with_field("a", int_v(1))),
            MaterializedValue::Struct(MaterializedStruct::new().with_field("b", int_v(2))),
        ])],
    });
    assert_eq!(stream_text, str_v("a: 1\n---\nb: 2\n"));

    // Validate vs ValidatePartial
    let partial_schema = MaterializedValue::Struct(
        MaterializedStruct::new()
            .with_field("a", MaterializedValue::Int(None))
            .with_field("b", MaterializedValue::String(None)),
    );
    assert_eq!(
        call_pkg_err(CallPkgErrArgs {
            reg: &reg,
            pkg: "encoding/yaml",
            sym: "Validate",
            args: &[&str_v("a: 1"), &partial_schema]
        })
        .kind,
        BottomKind::Incomplete
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "encoding/yaml",
            sym: "ValidatePartial",
            args: &[&str_v("a: 1"), &partial_schema]
        }),
        MaterializedValue::Bool(Some(true))
    );
}

/// `regexp.Match(pattern, s)` takes the pattern first, whatever the order of
/// the arguments in the other validators; `v & regexp.Match(s)` takes the
/// value as the pattern. Stock CUE 0.18 gives exactly these answers.
#[test]
fn regexp_match_takes_the_pattern_first() {
    let reg = DefaultStdlibRegistry::new();
    let matches = |pattern: &str, subject: &str| {
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "regexp",
            sym: "Match",
            args: &[&str_v(pattern), &str_v(subject)],
        })
    };
    assert_eq!(
        matches("^build-", "build-debug"),
        MaterializedValue::Bool(Some(true))
    );
    assert_eq!(
        matches("build-debug", "^build-"),
        MaterializedValue::Bool(Some(false))
    );
    assert_eq!(matches("a.c", "xabcx"), MaterializedValue::Bool(Some(true)));
    assert_eq!(matches("a.c", "xacx"), MaterializedValue::Bool(Some(false)));
    assert_eq!(matches("a+", "a+"), MaterializedValue::Bool(Some(true)));
    assert_eq!(matches("a\\+", "a+"), MaterializedValue::Bool(Some(true)));
    assert_eq!(matches("a\\+", "aa"), MaterializedValue::Bool(Some(false)));

    let invalid = call_pkg_err(CallPkgErrArgs {
        reg: &reg,
        pkg: "regexp",
        sym: "Match",
        args: &[&str_v("("), &str_v("x")],
    });
    assert!(invalid.to_string().contains("invalid pattern"), "{invalid}");

    // `v & regexp.Match("abc")`: v is the pattern, "abc" the string.
    let constraint = make_validator(MakeValidatorArgs {
        reg: &reg,
        pkg: "regexp",
        sym: "Match",
        args: &[&str_v("abc")],
    });
    assert!(constraint.validate(&str_v("^a")).is_ok());
    assert!(constraint.validate(&str_v("^b")).is_err());
}

#[test]
fn regexp_and_strconv_packages() {
    let reg = DefaultStdlibRegistry::new();

    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "regexp",
            sym: "FindNamedSubmatch",
            args: &[&str_v(r"Hello (?P<person>\w*)!"), &str_v("Hello World!")]
        }),
        MaterializedValue::Struct(MaterializedStruct::new().with_field("person", str_v("World")))
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "regexp",
            sym: "ReplaceAll",
            args: &[&str_v(r"(\w+)-(\d+)"), &str_v("a-1 b-2"), &str_v("$2:$1")]
        }),
        str_v("1:a 2:b")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "regexp",
            sym: "QuoteMeta",
            args: &[&str_v("a+b*(c)?")]
        }),
        str_v(r"a\+b\*\(c\)\?")
    );

    // strconv
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "strconv",
            sym: "Atoi",
            args: &[&str_v("-42")]
        }),
        int_v(-42)
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "strconv",
            sym: "ParseInt",
            args: &[&str_v("0x1_f"), &int_v(0), &int_v(64)]
        }),
        int_v(31)
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "strconv",
            sym: "ParseFloat",
            args: &[&str_v("0x1.fp3"), &int_v(64)]
        }),
        float_v("15.5")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "strconv",
            sym: "ParseNumber",
            args: &[&str_v("2Ki")]
        }),
        int_v(2048)
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "strconv",
            sym: "ParseBool",
            args: &[&str_v("false")]
        }),
        MaterializedValue::Bool(Some(false))
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "strconv",
            sym: "FormatInt",
            args: &[&int_v(255), &int_v(16)]
        }),
        str_v("ff")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "strconv",
            sym: "FormatFloat",
            args: &[&float_v("3.14159"), &str_v("f"), &int_v(2), &int_v(64)]
        }),
        str_v("3.14")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "strconv",
            sym: "FormatFloat",
            args: &[&float_v("3.14159"), &int_v(102), &int_v(2), &int_v(64)]
        }),
        str_v("3.14")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "strconv",
            sym: "Unquote",
            args: &[&str_v(r#""a\tb""#)]
        }),
        str_v("a\tb")
    );
}

#[test]
fn math_rounding_and_exponent_guards() {
    let reg = DefaultStdlibRegistry::new();
    let functions = ["Floor", "Ceil", "Trunc", "Round", "RoundToEven"];
    for (input, expected) in [
        ("-3.5", [-4, -3, -3, -4, -4]),
        ("-2.5", [-3, -2, -2, -3, -2]),
        ("-0.01", [-1, 0, 0, 0, 0]),
        ("0.0", [0, 0, 0, 0, 0]),
        ("0.01", [0, 1, 0, 0, 0]),
        ("2.5", [2, 3, 2, 3, 2]),
        ("3.5", [3, 4, 3, 4, 4]),
        ("-1e-100000", [-1, 0, 0, 0, 0]),
        ("1e-100000", [0, 1, 0, 0, 0]),
        ("-1e-100001", [-1, 0, 0, 0, 0]),
        ("1e-100001", [0, 1, 0, 0, 0]),
    ] {
        let number = float_v(input);
        for (function, result) in functions.into_iter().zip(expected) {
            assert_eq!(
                call_pkg(CallPkgArgs {
                    reg: &reg,
                    pkg: "math",
                    sym: function,
                    args: &[&number]
                }),
                int_v(result),
                "{function}({input})"
            );
        }
    }

    let carry = BigInt::from(10u8).pow(45);
    let below = &carry - 1u8;
    for (input, expected) in [
        (
            format!("{below}.5"),
            [
                below.clone(),
                carry.clone(),
                below.clone(),
                carry.clone(),
                carry.clone(),
            ],
        ),
        (
            format!("-{below}.5"),
            [-&carry, -&below, -&below, -&carry, -&carry],
        ),
    ] {
        let number = float_v(&input);
        for (function, result) in functions.into_iter().zip(expected) {
            assert_eq!(
                call_pkg(CallPkgArgs {
                    reg: &reg,
                    pkg: "math",
                    sym: function,
                    args: &[&number]
                }),
                MaterializedValue::Int(Some(CueInt::from_bigint(result))),
                "{function}({input})"
            );
        }
    }

    let boundary =
        MaterializedValue::Int(Some(CueInt::from_bigint(BigInt::from(10u8).pow(100_000))));
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "math",
            sym: "Round",
            args: &[&float_v("1e100000")]
        }),
        boundary
    );
    assert_eq!(
        call_pkg_err(CallPkgErrArgs {
            reg: &reg,
            pkg: "math",
            sym: "Round",
            args: &[&float_v("1e100001")]
        })
        .kind,
        BottomKind::EvalError
    );
}

#[test]
fn math_and_bits_packages() {
    let reg = DefaultStdlibRegistry::new();
    // Exact decimal MultipleOf!
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "math",
            sym: "MultipleOf",
            args: &[&float_v("0.3"), &float_v("0.1")]
        }),
        MaterializedValue::Bool(Some(true))
    );
    assert!(
        make_validator(MakeValidatorArgs {
            reg: &reg,
            pkg: "math",
            sym: "MultipleOf",
            args: &[&int_v(3)]
        })
        .validate(&int_v(9))
        .is_ok()
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "math",
            sym: "Abs",
            args: &[&int_v(-7)]
        }),
        int_v(7)
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "math",
            sym: "Pow10",
            args: &[&int_v(-2)]
        }),
        float_v("0.01")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "math",
            sym: "Jacobi",
            args: &[&int_v(5), &int_v(9)]
        }),
        int_v(1)
    );

    // math/bits arbitrary precision
    let big = MaterializedValue::Int(Some(CueInt::from_bigint(BigInt::from(1u128 << 70))));
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "math/bits",
            sym: "Len",
            args: &[&big]
        }),
        int_v(71)
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "math/bits",
            sym: "OnesCount",
            args: &[&big]
        }),
        int_v(1)
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "math/bits",
            sym: "Lsh",
            args: &[&int_v(1), &int_v(70)]
        }),
        big
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "math/bits",
            sym: "Clear",
            args: &[&int_v(0b1111), &int_v(0b0101)]
        }),
        int_v(0b1010)
    );
}

#[test]
fn path_net_and_time_packages() {
    let reg = DefaultStdlibRegistry::new();

    // path
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "path",
            sym: "Clean",
            args: &[&str_v("/a/b/../c//d")]
        }),
        str_v("/a/c/d")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "path",
            sym: "Join",
            args: &[&list_v(vec![str_v("a"), str_v("b/c")])]
        }),
        str_v("a/b/c")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "path",
            sym: "Match",
            args: &[&str_v("*.cue"), &str_v("main.cue")]
        }),
        MaterializedValue::Bool(Some(true))
    );
    assert_eq!(
        call_pkg_err(CallPkgErrArgs {
            reg: &reg,
            pkg: "path",
            sym: "Match",
            args: &[&str_v("**/*.cue"), &str_v("a/b.cue")]
        })
        .kind,
        BottomKind::EvalError
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "path",
            sym: "Rel",
            args: &[&str_v("/a/b"), &str_v("/a/c/d")]
        }),
        str_v("../c/d")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "path",
            sym: "VolumeName",
            args: &[&str_v(r"C:\foo\bar"), &str_v("windows")]
        }),
        str_v("C:")
    );

    // net
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "net",
            sym: "IPv4",
            args: &[&str_v("192.168.1.1")]
        }),
        MaterializedValue::Bool(Some(true))
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "net",
            sym: "IPv4",
            args: &[&str_v("::1")]
        }),
        MaterializedValue::Bool(Some(false))
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "net",
            sym: "ToIP4",
            args: &[&str_v("10.0.0.1")]
        }),
        list_v(vec![int_v(10), int_v(0), int_v(0), int_v(1)])
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "net",
            sym: "SplitHostPort",
            args: &[&str_v("[::1]:8080")]
        }),
        list_v(vec![str_v("::1"), str_v("8080")])
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "net",
            sym: "JoinHostPort",
            args: &[&str_v("::1"), &int_v(8080)]
        }),
        str_v("[::1]:8080")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "net",
            sym: "InCIDR",
            args: &[&str_v("10.20.30.40"), &str_v("10.20.0.0/16")]
        }),
        MaterializedValue::Bool(Some(true))
    );
    let cidr_info = call_pkg(CallPkgArgs {
        reg: &reg,
        pkg: "net",
        sym: "ParseCIDR",
        args: &[&str_v("10.20.30.5/24")],
    });
    assert_eq!(field(&cidr_info, "prefix_addr"), str_v("10.20.30.0"));
    assert_eq!(field(&cidr_info, "broadcast_addr"), str_v("10.20.30.255"));
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "net",
            sym: "FQDN",
            args: &[&str_v("example.com")]
        }),
        MaterializedValue::Bool(Some(true))
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "net",
            sym: "AbsDomain",
            args: &[&str_v("example.com.")]
        }),
        MaterializedValue::Bool(Some(true))
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "net",
            sym: "AbsDomain",
            args: &[&str_v("example.com")]
        }),
        MaterializedValue::Bool(Some(false))
    );
    assert!(
        make_validator(MakeValidatorArgs {
            reg: &reg,
            pkg: "net",
            sym: "MaxIP",
            args: &[&str_v("10.0.0.10")]
        })
        .validate(&str_v("10.0.0.5"))
        .is_ok()
    );

    // time (tartan date check + Go layouts + duration)
    let date_v = make_validator(MakeValidatorArgs {
        reg: &reg,
        pkg: "time",
        sym: "Format",
        args: &[&str_v("2006-01-02")],
    });
    assert!(date_v.validate(&str_v("2024-02-29")).is_ok());
    assert!(date_v.validate(&str_v("2025-02-29")).is_err());

    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "time",
            sym: "Parse",
            args: &[
                &str_v("2006-01-02T15:04:05Z07:00"),
                &str_v("2024-05-01T12:00:00+02:00")
            ]
        }),
        str_v("2024-05-01T10:00:00Z")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "time",
            sym: "Parse",
            args: &[
                &str_v("Mon Jan _2 15:04:05 2006"),
                &str_v("Wed May  1 03:04:05 2024")
            ]
        }),
        str_v("2024-05-01T03:04:05Z")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "time",
            sym: "Unix",
            args: &[&int_v(0), &int_v(0)]
        }),
        str_v("1970-01-01T00:00:00Z")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "time",
            sym: "ParseDuration",
            args: &[&str_v("1h30m")]
        }),
        int_v(5_400_000_000_000)
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "time",
            sym: "FormatDuration",
            args: &[&int_v(5_400_000_000_000)]
        }),
        str_v("1h30m0s")
    );
}

#[test]
fn encoding_crypto_uuid_html_template_packages() {
    let reg = DefaultStdlibRegistry::new();

    // base64
    let b64 = call_pkg(CallPkgArgs {
        reg: &reg,
        pkg: "encoding/base64",
        sym: "Encode",
        args: &[&MaterializedValue::Null, &str_v("hello")],
    });
    assert_eq!(b64, str_v("aGVsbG8="));
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "encoding/base64",
            sym: "Decode",
            args: &[&MaterializedValue::Null, &b64]
        }),
        bytes_v(b"hello")
    );

    // hex + crypto/sha256 + crypto/sha512 + crypto/md5
    let sha = call_pkg(CallPkgArgs {
        reg: &reg,
        pkg: "crypto/sha256",
        sym: "Sum256",
        args: &[&str_v("hello")],
    });
    assert_eq!(sha.as_bytes().unwrap().len(), 32);
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "encoding/hex",
            sym: "Encode",
            args: &[&sha]
        }),
        str_v("2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "encoding/hex",
            sym: "Encode",
            args: &[&call_pkg(CallPkgArgs {
                reg: &reg,
                pkg: "crypto/md5",
                sym: "Sum",
                args: &[&str_v("hello")]
            })]
        }),
        str_v("5d41402abc4b2a76b9719d911017c592")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "crypto/sha512",
            sym: "Sum512",
            args: &[&str_v("hello")]
        })
        .as_bytes()
        .unwrap()
        .len(),
        64
    );

    // csv
    let csv_str = call_pkg(CallPkgArgs {
        reg: &reg,
        pkg: "encoding/csv",
        sym: "Encode",
        args: &[&list_v(vec![
            list_v(vec![
                int_v(1),
                str_v("a,b"),
                MaterializedValue::Bool(Some(true)),
            ]),
            list_v(vec![str_v("x"), MaterializedValue::Null, float_v("2.5")]),
        ])],
    });
    assert_eq!(csv_str, str_v("1,\"a,b\",true\nx,null,2.5\n"));
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "encoding/csv",
            sym: "Decode",
            args: &[&str_v("a,b\n1,2\n")]
        }),
        list_v(vec![
            list_v(vec![str_v("a"), str_v("b")]),
            list_v(vec![str_v("1"), str_v("2")]),
        ])
    );

    // uuid
    let ns_dns = field(reg.lookup_constant("uuid", "ns").unwrap(), "DNS");
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "uuid",
            sym: "SHA1",
            args: &[&ns_dns, &str_v("python.org")]
        }),
        str_v("886313e1-3b8a-5372-9b90-0c9aee199e5d")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "uuid",
            sym: "MD5",
            args: &[&ns_dns, &str_v("python.org")]
        }),
        str_v("6fa459ea-ee8a-3ca4-894e-db77e160355e")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "uuid",
            sym: "URN",
            args: &[&ns_dns]
        }),
        str_v("urn:uuid:6ba7b810-9dad-11d1-80b4-00c04fd430c8")
    );
    let as_int = call_pkg(CallPkgArgs {
        reg: &reg,
        pkg: "uuid",
        sym: "ToInt",
        args: &[&ns_dns],
    });
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "uuid",
            sym: "FromInt",
            args: &[&as_int]
        }),
        ns_dns
    );

    // html
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "html",
            sym: "Escape",
            args: &[&str_v("<a href=\"x\">&'")]
        }),
        str_v("&lt;a href=&#34;x&#34;&gt;&amp;&#39;")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "html",
            sym: "Unescape",
            args: &[&str_v("&lt;a&gt;&#225;&#xE1;&apos;&quot;")]
        }),
        str_v("<a>áá'\"")
    );

    // text/template
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "text/template",
            sym: "JSEscape",
            args: &[&str_v("a<b&c=d\n'\"")]
        }),
        str_v("a\\u003Cb\\u0026c\\u003Dd\\u000A\\'\\\"")
    );
    let tpl_data = MaterializedValue::Struct(
        MaterializedStruct::new()
            .with_field("name", str_v("CUE"))
            .with_field("xs", list_v(vec![int_v(1), int_v(2)]))
            .with_field("ok", MaterializedValue::Bool(Some(true))),
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "text/template",
            sym: "Execute",
            args: &[
                &str_v("Hello {{.name}}! {{if .ok}}{{range .xs}}[{{.}}]{{end}}{{end}}"),
                &tpl_data
            ]
        }),
        str_v("Hello CUE! [1][2]")
    );
}

#[test]
fn official_cue_txtar_parity() {
    let reg = DefaultStdlibRegistry::new();

    // strings/testdata/gen.txtar
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "strings",
            sym: "SliceRunes",
            args: &[&str_v("✓ Hello"), &int_v(0), &int_v(3)]
        }),
        str_v("✓ H")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "strings",
            sym: "Runes",
            args: &[&str_v("Café")]
        }),
        list_v(vec![int_v(67), int_v(97), int_v(102), int_v(233)])
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "strings",
            sym: "ToCamel",
            args: &[&str_v("AlphaBeta")]
        }),
        str_v("alphaBeta")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "strings",
            sym: "ToTitle",
            args: &[&str_v("alpha")]
        }),
        str_v("Alpha")
    );

    // math/testdata/round.txtar
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "math",
            sym: "MultipleOf",
            args: &[&float_v("100e100"), &int_v(10)]
        }),
        MaterializedValue::Bool(Some(true))
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "math",
            sym: "MultipleOf",
            args: &[&int_v(100), &float_v("1.00001")]
        }),
        MaterializedValue::Bool(Some(false))
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "math",
            sym: "Floor",
            args: &[&float_v("29E2")]
        }),
        int_v(2900)
    );

    // net/testdata/gen.txtar
    assert!(
        make_validator(MakeValidatorArgs {
            reg: &reg,
            pkg: "net",
            sym: "FQDN",
            args: &[]
        })
        .validate(&str_v("foo.bar."))
        .is_ok()
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "net",
            sym: "FQDN",
            args: &[&str_v(
                "foo.bararararararararararararararararararararararararararararararararara"
            )]
        }),
        MaterializedValue::Bool(Some(false))
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "net",
            sym: "SplitHostPort",
            args: &[&str_v("[::%lo0]:80")]
        }),
        list_v(vec![str_v("::%lo0"), str_v("80")])
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "net",
            sym: "JoinHostPort",
            args: &[
                &list_v(vec![int_v(192), int_v(30), int_v(4), int_v(2)]),
                &int_v(80)
            ]
        }),
        str_v("192.30.4.2:80")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "net",
            sym: "IPv4",
            args: &[&str_v("2001:db8::1")]
        }),
        MaterializedValue::Bool(Some(false))
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "net",
            sym: "LoopbackIP",
            args: &[&list_v(vec![int_v(127), int_v(0), int_v(0), int_v(1)])]
        }),
        MaterializedValue::Bool(Some(true))
    );

    // time/testdata/gen.txtar
    assert!(
        make_validator(MakeValidatorArgs {
            reg: &reg,
            pkg: "time",
            sym: "Time",
            args: &[]
        })
        .validate(&str_v("1937-01-01T12:00:27.87+00:20"))
        .is_ok()
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "time",
            sym: "Unix",
            args: &[&int_v(1_500_000_000), &int_v(123_456)]
        }),
        str_v("2017-07-14T02:40:00.000123456Z")
    );

    // path/testdata/join.txtar (Windows & Unix tricky cases!)
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "path",
            sym: "Join",
            args: &[&list_v(vec![str_v("C:"), str_v(r"a\b")]), &str_v("windows")]
        }),
        str_v(r"C:a\b")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "path",
            sym: "Join",
            args: &[
                &list_v(vec![str_v("C:"), str_v("a"), str_v("b")]),
                &str_v("windows")
            ]
        }),
        str_v(r"C:a\b")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "path",
            sym: "Join",
            args: &[&list_v(vec![str_v("C:"), str_v("")]), &str_v("windows")]
        }),
        str_v("C:.")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "path",
            sym: "Join",
            args: &[
                &list_v(vec![str_v(r"\\host\share"), str_v("foo")]),
                &str_v("windows")
            ]
        }),
        str_v(r"\\host\share\foo")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "path",
            sym: "Join",
            args: &[&list_v(vec![str_v("//"), str_v("a")]), &str_v("unix")]
        }),
        str_v("/a")
    );

    // encoding/hex.Dump parity
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "encoding/hex",
            sym: "Dump",
            args: &[&str_v("Go is an open source programming language.")]
        }),
        str_v(
            "00000000  47 6f 20 69 73 20 61 6e  20 6f 70 65 6e 20 73 6f  |Go is an open so|\n\
             00000010  75 72 63 65 20 70 72 6f  67 72 61 6d 6d 69 6e 67  |urce programming|\n\
             00000020  20 6c 61 6e 67 75 61 67  65 2e                    | language.|\n"
        )
    );
}

#[test]
fn advanced_schema_and_template_edge_cases() {
    let reg = DefaultStdlibRegistry::new();

    // Closed struct + pattern constraint validation via encoding/json.Validate
    let closed_schema = MaterializedValue::Struct(
        MaterializedStruct::new()
            .closed(Closed::Yes)
            .with_field("name", MaterializedValue::String(None))
            .with_pattern(
                MaterializedValue::Bound(vec![(BoundOp::Match, str_v("^env_"))]),
                MaterializedValue::String(None),
            ),
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "encoding/json",
            sym: "Validate",
            args: &[&str_v(r#"{"name":"app","env_FOO":"bar"}"#), &closed_schema]
        }),
        MaterializedValue::Bool(Some(true))
    );
    assert_eq!(
        call_pkg_err(CallPkgErrArgs {
            reg: &reg,
            pkg: "encoding/json",
            sym: "Validate",
            args: &[&str_v(r#"{"name":"app","extra":"nope"}"#), &closed_schema]
        })
        .kind,
        BottomKind::NotAllowedField
    );

    // Duplicate conflicting JSON keys fail Unmarshal
    assert_eq!(
        call_pkg_err(CallPkgErrArgs {
            reg: &reg,
            pkg: "encoding/json",
            sym: "Unmarshal",
            args: &[&str_v(r#"{"a": 1, "a": 2}"#)]
        })
        .kind,
        BottomKind::Conflict
    );

    // Template with define, template call, trim markers, and pipeline
    let tpl = "{{define \"item\"}}<li>{{. | html}}</li>{{end}}{{- range .items}}{{template \"item\" .}}{{end -}}";
    let data = MaterializedValue::Struct(
        MaterializedStruct::new().with_field("items", list_v(vec![str_v("<b>"), str_v("ok")])),
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "text/template",
            sym: "Execute",
            args: &[&str_v(tpl), &data]
        }),
        str_v("<li>&lt;b&gt;</li><li>ok</li>")
    );
}

/// Unicode in a template (a field called `Café`, an escaped `é`, text around
/// an assignment) is ordinary template data: it must render, or fail with an
/// error, and never split a character and abort the process.
#[test]
fn text_template_handles_unicode_without_panicking() {
    let reg = DefaultStdlibRegistry::new();
    let data = MaterializedValue::Struct(
        MaterializedStruct::new()
            .with_field("Café", list_v(vec![str_v("ok")]))
            .with_field("naïve", str_v("é")),
    );
    for (template, expected) in [
        ("{{ range .Café }}{{ . }}{{ end }}", "ok"),
        ("{{ range $i, $v := .Café }}{{ $v }}{{ end }}", "ok"),
        ("{{ $x := .naïve }}{{ $x }}", "é"),
        ("café {{ .naïve }} ☕", "café é ☕"),
        ("{{ \"\\é\" }}", "é"),
        ("{{ \"ünï\" | printf \"%s\" }}", "ünï"),
    ] {
        let rendered = call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "text/template",
            sym: "Execute",
            args: &[&str_v(template), &data],
        });
        assert_eq!(rendered, str_v(expected), "template {template:?}");
    }
}

#[test]
fn open_list_and_yaml_plain_scalar_parity() {
    let reg = DefaultStdlibRegistry::new();

    let open_empty = MaterializedValue::List(MaterializedList::open(
        Vec::new(),
        Some(MaterializedValue::String(None)),
    ));
    let open_one = MaterializedValue::List(MaterializedList::open(
        vec![int_v(1)],
        Some(MaterializedValue::Int(None)),
    ));
    let open_two = MaterializedValue::List(MaterializedList::open(
        vec![int_v(1), int_v(2)],
        Some(MaterializedValue::Int(None)),
    ));
    let open_dup = MaterializedValue::List(MaterializedList::open(
        vec![int_v(1), int_v(1)],
        Some(MaterializedValue::Int(None)),
    ));

    // list.* operations on open lists use fixed prefix elements matching Go CUE
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "list",
            sym: "Concat",
            args: &[&list_v(vec![list_v(vec![str_v("hi")]), open_empty.clone()])]
        }),
        list_v(vec![str_v("hi")])
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "list",
            sym: "UniqueItems",
            args: &[&open_two]
        }),
        MaterializedValue::Bool(Some(true))
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "list",
            sym: "UniqueItems",
            args: &[&open_dup]
        }),
        MaterializedValue::Bool(Some(false))
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "list",
            sym: "Contains",
            args: &[&list_v(vec![open_one.clone()]), &list_v(vec![int_v(1)])]
        }),
        MaterializedValue::Bool(Some(true))
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "list",
            sym: "Reverse",
            args: &[&open_two]
        }),
        list_v(vec![int_v(2), int_v(1)])
    );

    // json.Marshal / json.MarshalStream with open lists
    let obj_empty =
        MaterializedValue::Struct(MaterializedStruct::new().with_field("k", open_empty));
    let obj_one = MaterializedValue::Struct(MaterializedStruct::new().with_field("k", open_one));
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "encoding/json",
            sym: "Marshal",
            args: &[&obj_empty]
        }),
        str_v(r#"{"k":[]}"#)
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "encoding/json",
            sym: "Marshal",
            args: &[&obj_one]
        }),
        str_v(r#"{"k":[1]}"#)
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "encoding/json",
            sym: "MarshalStream",
            args: &[&list_v(vec![obj_empty.clone()])]
        }),
        str_v("{\"k\":[]}\n")
    );

    // yaml.Marshal / yaml.MarshalStream with open lists
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "encoding/yaml",
            sym: "Marshal",
            args: &[&obj_empty]
        }),
        str_v("k: []\n")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "encoding/yaml",
            sym: "Marshal",
            args: &[&obj_one]
        }),
        str_v("k:\n  - 1\n")
    );
    assert_eq!(
        call_pkg(CallPkgArgs {
            reg: &reg,
            pkg: "encoding/yaml",
            sym: "MarshalStream",
            args: &[&list_v(vec![obj_empty])]
        }),
        str_v("k: []\n")
    );

    // YAML 1.2 plain-scalar rule for -, ?, :
    let plain_obj = MaterializedValue::Struct(
        MaterializedStruct::new()
            .with_field("opt", str_v("--ipc=host"))
            .with_field("a", str_v("-foo"))
            .with_field("b", str_v("?foo"))
            .with_field("c", str_v(":foo"))
            .with_field("d", str_v("- bar"))
            .with_field("e", str_v("-"))
            .with_field("f", str_v("-123"))
            .with_field("g", str_v(": bar"))
            .with_field("h", str_v("? bar")),
    );
    let yaml_out = call_pkg(CallPkgArgs {
        reg: &reg,
        pkg: "encoding/yaml",
        sym: "Marshal",
        args: &[&plain_obj],
    });
    assert_eq!(
        yaml_out,
        str_v(
            "opt: --ipc=host\n\
             a: -foo\n\
             b: ?foo\n\
             c: :foo\n\
             d: \"- bar\"\n\
             e: \"-\"\n\
             f: \"-123\"\n\
             g: \": bar\"\n\
             h: \"? bar\"\n"
        )
    );
    let roundtrip = call_pkg(CallPkgArgs {
        reg: &reg,
        pkg: "encoding/yaml",
        sym: "Unmarshal",
        args: &[&yaml_out],
    });
    assert_eq!(field(&roundtrip, "opt"), str_v("--ipc=host"));
    assert_eq!(field(&roundtrip, "a"), str_v("-foo"));
    assert_eq!(field(&roundtrip, "b"), str_v("?foo"));
    assert_eq!(field(&roundtrip, "c"), str_v(":foo"));
    assert_eq!(field(&roundtrip, "d"), str_v("- bar"));
    assert_eq!(field(&roundtrip, "e"), str_v("-"));
    assert_eq!(field(&roundtrip, "f"), str_v("-123"));
    assert_eq!(field(&roundtrip, "g"), str_v(": bar"));
    assert_eq!(field(&roundtrip, "h"), str_v("? bar"));
}
