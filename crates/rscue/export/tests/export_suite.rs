//! Tests.
use rscue_core::value::{Closed, Optional, Required};
use rscue_export::options::{Braces, DocumentStart, EscapeHtml, Include, UseTabs};
use std::str::FromStr;
use std::sync::Arc;

use rscue_core::{
    Attr, AttrTarget, BottomData, BottomKind, BoundOp, CueFloat, CueInt, DisjunctionVariant,
    FieldInfo, LabelKind, MaterializedList, MaterializedStruct, MaterializedValue, Span,
    ValidatorConstraint, ValidatorError, ValueKind, ValueView, parse_cue_float, parse_cue_int,
};
use rscue_export::{
    AnyExporter, CueExporter, CueOptions, DynExporter, ExportError, ExportFormat, ExportOptions,
    Exporter, FmtFormatWriter, FormatWriter, IoFormatWriter, JsonExporter, JsonOptions,
    TextExporter, TextOptions, YamlExporter, YamlOptions, export_cue, export_cue_with, export_json,
    export_json_with, export_text, export_text_with, export_with_format, export_yaml,
    export_yaml_with,
};

#[derive(Debug)]
struct TestMinRunes(usize);

impl ValidatorConstraint for TestMinRunes {
    fn name(&self) -> &str {
        "strings.MinRunes"
    }

    fn expected_kind(&self) -> ValueKind {
        ValueKind::String
    }

    fn validate(&self, value: &dyn ValueView) -> Result<(), ValidatorError> {
        let Some(s) = value.as_str() else {
            return Err(ValidatorError::incomplete("expected string"));
        };
        if s.chars().count() >= self.0 {
            Ok(())
        } else {
            Err(ValidatorError::conflict("too short"))
        }
    }

    fn describe(&self) -> String {
        format!("strings.MinRunes({})", self.0)
    }
}

fn quoted_regular_field(label: &str, value: MaterializedValue) -> (FieldInfo, MaterializedValue) {
    (FieldInfo::regular(label), value)
}

fn hidden_field(label: &str, value: MaterializedValue) -> (FieldInfo, MaterializedValue) {
    (
        FieldInfo {
            label: label.to_string(),
            label_id: None,
            label_kind: LabelKind::Hidden,
            is_optional: false,
            is_required: false,
            is_definition: false,
            is_hidden: true,
            attrs: Vec::new(),
            span: Span::dummy(),
            reference: Span::dummy(),
        },
        value,
    )
}

fn hidden_def_field(label: &str, value: MaterializedValue) -> (FieldInfo, MaterializedValue) {
    (
        FieldInfo {
            label: label.to_string(),
            label_id: None,
            label_kind: LabelKind::HiddenDefinition,
            is_optional: false,
            is_required: false,
            is_definition: true,
            is_hidden: true,
            attrs: Vec::new(),
            span: Span::dummy(),
            reference: Span::dummy(),
        },
        value,
    )
}

fn index_field(label: &str, value: MaterializedValue) -> (FieldInfo, MaterializedValue) {
    (
        FieldInfo {
            label: label.to_string(),
            label_id: None,
            label_kind: LabelKind::Index,
            is_optional: false,
            is_required: false,
            is_definition: false,
            is_hidden: false,
            attrs: Vec::new(),
            span: Span::dummy(),
            reference: Span::dummy(),
        },
        value,
    )
}

#[test]
fn json_scalars_big_numbers_bytes_and_pretty_vs_compact() {
    let big_int = parse_cue_int("1234567890123456789012345678901234567890").unwrap();
    let neg_big_int = parse_cue_int("-9876543210987654321098765432109876543210").unwrap();
    let big_float = parse_cue_float("1.234567890123456789012345678901234567890").unwrap();
    let float_one = parse_cue_float("1.0").unwrap();
    let float_zero = parse_cue_float("0.0").unwrap();
    let float_from_int = CueFloat::from_cue_int(&CueInt::Small(2));
    let float_sci_pos = parse_cue_float("1e100").unwrap();
    let float_sci_neg = parse_cue_float("1e-50").unwrap();

    let s = MaterializedValue::Struct(
        MaterializedStruct::new()
            .with_field("null_v", MaterializedValue::Null)
            .with_field("bool_t", MaterializedValue::Bool(Some(true)))
            .with_field("bool_f", MaterializedValue::Bool(Some(false)))
            .with_field("zero", MaterializedValue::int(0))
            .with_field(
                "i128_min",
                MaterializedValue::Int(Some(CueInt::Small(i128::MIN))),
            )
            .with_field("big_int", MaterializedValue::Int(Some(big_int)))
            .with_field("neg_big_int", MaterializedValue::Int(Some(neg_big_int)))
            .with_field("big_float", MaterializedValue::Float(Some(big_float)))
            .with_field("float_one", MaterializedValue::Float(Some(float_one)))
            .with_field("float_zero", MaterializedValue::Float(Some(float_zero)))
            .with_field(
                "float_from_int",
                MaterializedValue::Float(Some(float_from_int)),
            )
            .with_field(
                "float_sci_pos",
                MaterializedValue::Float(Some(float_sci_pos)),
            )
            .with_field(
                "float_sci_neg",
                MaterializedValue::Float(Some(float_sci_neg)),
            )
            .with_field(
                "text",
                MaterializedValue::string("héllo 🌍 <tag> & \"q\" \\ \n\t\r\x08\x0c\x01"),
            )
            .with_field("bytes_empty", MaterializedValue::bytes(Vec::new()))
            .with_field("bytes_hello", MaterializedValue::bytes(b"hello"))
            .with_field("bytes_bin", MaterializedValue::bytes(vec![0x00, 0xff]))
            .with_field(
                "empty_obj",
                MaterializedValue::Struct(MaterializedStruct::new()),
            )
            .with_field(
                "empty_list",
                MaterializedValue::List(MaterializedList::closed(vec![])),
            )
            .with_field(
                "open_list",
                MaterializedValue::List(MaterializedList::open(
                    vec![MaterializedValue::int(1), MaterializedValue::int(2)],
                    Some(MaterializedValue::Int(None)),
                )),
            )
            .with_field(
                "disj_default",
                MaterializedValue::disjunction(vec![
                    DisjunctionVariant {
                        is_default: false,
                        value: MaterializedValue::string("fallback"),
                    },
                    DisjunctionVariant {
                        is_default: true,
                        value: MaterializedValue::string("chosen"),
                    },
                ]),
            )
            .with_field_info(FieldInfo::definition("#Def"), MaterializedValue::Int(None))
            .with_field_info(
                hidden_field("_hidden", MaterializedValue::String(None)).0,
                MaterializedValue::String(None),
            )
            .with_field_info(
                hidden_def_field("_#HiddenDef", MaterializedValue::Bool(None)).0,
                MaterializedValue::Bool(None),
            )
            .with_field_info(
                FieldInfo::regular("opt").optional(Optional::Yes),
                MaterializedValue::bottom(BottomKind::Conflict, "ignored"),
            )
            .with_field_info(
                quoted_regular_field("_quotedHidden", MaterializedValue::int(7)).0,
                MaterializedValue::int(7),
            )
            .with_field_info(
                quoted_regular_field("#quotedDef", MaterializedValue::int(8)).0,
                MaterializedValue::int(8),
            ),
    );

    let out = export_json(&s).unwrap();
    assert!(out.ends_with('\n'));
    // Verify exact arbitrary precision preservation in raw text (not rounded to f64)
    assert!(out.contains("1234567890123456789012345678901234567890"));
    assert!(out.contains("-9876543210987654321098765432109876543210"));
    assert!(out.contains("1.234567890123456789012345678901234567890"));
    assert!(out.contains("\"float_one\": 1.0,"));
    assert!(out.contains("\"float_zero\": 0.0,"));
    assert!(out.contains("\"float_from_int\": 2.0,"));
    assert!(out.contains("\"bytes_empty\": \"\","));
    assert!(out.contains("\"bytes_hello\": \"aGVsbG8=\","));
    assert!(out.contains("\"bytes_bin\": \"AP8=\","));
    assert!(out.contains("\"empty_obj\": {},"));
    assert!(out.contains("\"empty_list\": [],"));
    assert!(out.contains("\"disj_default\": \"chosen\","));
    assert!(out.contains("\"_quotedHidden\": 7,"));
    assert!(out.contains("\"#quotedDef\": 8\n"));
    assert!(!out.contains("#Def"));
    assert!(!out.contains("\"_hidden\""));
    assert!(!out.contains("_#HiddenDef"));
    assert!(!out.contains("\"opt\""));
    // Default escape_html = false
    assert!(out.contains("<tag> &"));
    assert!(out.contains(&format!("\"i128_min\": {},", i128::MIN)));
    assert!(
        out.contains("\"float_sci_pos\": 1E+100,")
            || out.contains("\"float_sci_pos\": 1e+100,")
            || out.contains("\"float_sci_pos\": 100000")
    );
    // Validate JSON syntax via serde_json (note: serde_json::Value converts >i64 numbers to f64)
    let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(parsed["open_list"], serde_json::json!([1, 2]));
    assert!(parsed["i128_min"].is_number());

    // HTML escaping enabled
    let escaped = export_json_with(
        &MaterializedValue::string("<b>a & c</b>\u{2028}\u{2029}"),
        JsonOptions::pretty().with_escape_html(EscapeHtml::Yes),
    )
    .unwrap();
    assert_eq!(
        escaped,
        "\"\\u003cb\\u003ea \\u0026 c\\u003c/b\\u003e\\u2028\\u2029\"\n"
    );

    // Compact mode
    let compact_struct = MaterializedValue::Struct(
        MaterializedStruct::new()
            .with_field("a", MaterializedValue::int(1))
            .with_field(
                "b",
                MaterializedValue::List(MaterializedList::closed(vec![
                    MaterializedValue::int(2),
                    MaterializedValue::int(3),
                ])),
            ),
    );
    assert_eq!(
        export_json_with(&compact_struct, JsonOptions::compact()).unwrap(),
        r#"{"a":1,"b":[2,3]}"#
    );

    // Struct with only skipped fields renders `{}`
    let only_skipped = MaterializedValue::Struct(
        MaterializedStruct::new()
            .with_field_info(FieldInfo::definition("#D"), MaterializedValue::Int(None))
            .with_field_info(
                FieldInfo::regular("o").optional(Optional::Yes),
                MaterializedValue::String(None),
            ),
    );
    assert_eq!(export_json(&only_skipped).unwrap(), "{}\n");
}

#[test]
fn json_error_cases_and_paths() {
    // Nested bottom conflict
    let nested_conflict = MaterializedValue::Struct(MaterializedStruct::new().with_field(
        "spec",
        MaterializedValue::Struct(MaterializedStruct::new().with_field(
            "items",
            MaterializedValue::List(MaterializedList::closed(vec![
                    MaterializedValue::int(1),
                    MaterializedValue::Struct(MaterializedStruct::new().with_field(
                        "port",
                        MaterializedValue::Bottom(
                            BottomData::new(BottomKind::Conflict, "conflicting values 2 and 1")
                                .with_span(Span::new(rscue_core::FileId::new(0), 10, 15)),
                        ),
                    )),
                ])),
        )),
    ));
    let err = export_json(&nested_conflict).unwrap_err();
    assert!(!err.is_incomplete());
    assert_eq!(err.path(), Some("spec.items[1].port"));
    assert_eq!(err.bottom_kind(), Some(BottomKind::Conflict));
    assert!(err.span().is_some());
    assert!(err.to_string().contains("spec.items[1].port"));

    // Hard bottom inside non-optional hidden or definition field fails export
    let hidden_conflict = MaterializedValue::Struct(
        MaterializedStruct::new()
            .with_field("ok", MaterializedValue::int(1))
            .with_field_info(
                hidden_field("_h", MaterializedValue::bottom(BottomKind::Conflict, "bad")).0,
                MaterializedValue::bottom(BottomKind::Conflict, "bad"),
            ),
    );
    let err = export_json(&hidden_conflict).unwrap_err();
    assert_eq!(err.path(), Some("_h"));
    assert_eq!(err.bottom_kind(), Some(BottomKind::Conflict));

    // Incomplete values fail with is_incomplete() == true
    for incomplete in [
        MaterializedValue::Top,
        MaterializedValue::Bool(None),
        MaterializedValue::Int(None),
        MaterializedValue::Float(None),
        MaterializedValue::Number,
        MaterializedValue::String(None),
        MaterializedValue::Bytes(None),
        MaterializedValue::bound(BoundOp::Ge, MaterializedValue::int(1)),
        MaterializedValue::Validator(Arc::new(TestMinRunes(3))),
    ] {
        let wrapped =
            MaterializedValue::Struct(MaterializedStruct::new().with_field("val", incomplete));
        let err = export_json(&wrapped).unwrap_err();
        assert!(err.is_incomplete(), "expected incomplete for {err}");
        assert_eq!(err.path(), Some("val"));
    }

    // Required regular field fails even if value is concrete
    let req = MaterializedValue::Struct(MaterializedStruct::new().with_field_info(
        FieldInfo::regular("token").required(Required::Yes),
        MaterializedValue::int(42),
    ));
    let err = export_json(&req).unwrap_err();
    assert!(matches!(err, ExportError::RequiredField { .. }));
    assert!(err.is_incomplete());
    assert_eq!(err.path(), Some("token"));

    // Disjunction without unique default fails
    let ambig = MaterializedValue::disjunction(vec![
        DisjunctionVariant {
            is_default: false,
            value: MaterializedValue::int(1),
        },
        DisjunctionVariant {
            is_default: false,
            value: MaterializedValue::int(2),
        },
    ]);
    let err = export_json(&ambig).unwrap_err();
    assert!(matches!(err, ExportError::AmbiguousDisjunction { .. }));
    assert!(err.is_incomplete());

    // Disjunction with incomplete default fails
    let inc_def = MaterializedValue::disjunction(vec![
        DisjunctionVariant {
            is_default: true,
            value: MaterializedValue::Int(None),
        },
        DisjunctionVariant {
            is_default: false,
            value: MaterializedValue::int(2),
        },
    ]);
    let err = export_json(&inc_def).unwrap_err();
    assert!(err.is_incomplete());
}

#[test]
fn yaml_scalars_quoting_multiline_bytes_and_nesting() {
    let big_int = parse_cue_int("1234567890123456789012345678901234567890").unwrap();
    let big_float = parse_cue_float("1.234567890123456789012345678901234567890").unwrap();

    let s = MaterializedValue::Struct(
        MaterializedStruct::new()
            .with_field("plain", MaterializedValue::string("hello world"))
            .with_field("ver", MaterializedValue::string("3.0.0"))
            .with_field("pw", MaterializedValue::string("1password"))
            .with_field("flag", MaterializedValue::string("--flag"))
            .with_field("colon_nospace", MaterializedValue::string("foo:bar"))
            .with_field("hash_nospace", MaterializedValue::string("foo#bar"))
            .with_field("dot_word", MaterializedValue::string(".dot"))
            .with_field("q_true", MaterializedValue::string("true"))
            .with_field("q_false", MaterializedValue::string("False"))
            .with_field("q_yes", MaterializedValue::string("yes"))
            .with_field("q_no", MaterializedValue::string("NO"))
            .with_field("q_on", MaterializedValue::string("on"))
            .with_field("q_off", MaterializedValue::string("off"))
            .with_field("q_y", MaterializedValue::string("y"))
            .with_field("q_n", MaterializedValue::string("n"))
            .with_field("q_null", MaterializedValue::string("null"))
            .with_field("q_tilde", MaterializedValue::string("~"))
            .with_field("q_empty", MaterializedValue::string(""))
            .with_field("q_int", MaterializedValue::string("123"))
            .with_field("q_float", MaterializedValue::string("1.5"))
            .with_field("q_hex", MaterializedValue::string("0x10"))
            .with_field("q_oct", MaterializedValue::string("0o755"))
            .with_field("q_bin", MaterializedValue::string("0b101"))
            .with_field("q_inf", MaterializedValue::string(".inf"))
            .with_field("q_nan", MaterializedValue::string(".nan"))
            .with_field("q_date", MaterializedValue::string("2024-01-01"))
            .with_field("q_time", MaterializedValue::string("12:30"))
            .with_field("q_colon_sp", MaterializedValue::string("a: b"))
            .with_field("q_comment", MaterializedValue::string("a # b"))
            .with_field("q_hash", MaterializedValue::string("#hash"))
            .with_field("q_dash", MaterializedValue::string("-"))
            .with_field("q_dash_sp", MaterializedValue::string("- item"))
            .with_field("q_ctrl", MaterializedValue::string("a\x00\rb"))
            .with_field("q_trail_sp", MaterializedValue::string("trailing \nnext"))
            .with_field("q_only_nl", MaterializedValue::string("\n"))
            .with_field("m_strip", MaterializedValue::string("hello\nworld"))
            .with_field("m_clip", MaterializedValue::string("hello\nworld\n"))
            .with_field("m_keep", MaterializedValue::string("hello\nworld\n\n"))
            .with_field("m_lead", MaterializedValue::string("  indented\nline2"))
            .with_field("m_blank", MaterializedValue::string("line1\n\nline2"))
            .with_field("bytes_empty", MaterializedValue::bytes(Vec::new()))
            .with_field("bytes_hello", MaterializedValue::bytes(b"hello"))
            .with_field("big_int", MaterializedValue::Int(Some(big_int)))
            .with_field("big_float", MaterializedValue::Float(Some(big_float)))
            .with_field(
                "empty_obj",
                MaterializedValue::Struct(MaterializedStruct::new()),
            )
            .with_field(
                "empty_list",
                MaterializedValue::List(MaterializedList::closed(vec![])),
            )
            .with_field(
                "nested",
                MaterializedValue::List(MaterializedList::closed(vec![
                    MaterializedValue::List(MaterializedList::closed(vec![
                        MaterializedValue::int(1),
                        MaterializedValue::int(2),
                    ])),
                    MaterializedValue::Struct(
                        MaterializedStruct::new()
                            .with_field("a", MaterializedValue::int(1))
                            .with_field("b", MaterializedValue::string("line1\nline2\n")),
                    ),
                ])),
            )
            .with_field("true", MaterializedValue::int(1))
            .with_field("123", MaterializedValue::int(2))
            .with_field("", MaterializedValue::int(3))
            .with_field("foo: bar", MaterializedValue::int(4)),
    );

    let yaml = export_yaml(&s).unwrap();
    let expected = concat!(
        "plain: hello world\n",
        "ver: 3.0.0\n",
        "pw: 1password\n",
        "flag: --flag\n",
        "colon_nospace: foo:bar\n",
        "hash_nospace: foo#bar\n",
        "dot_word: .dot\n",
        "q_true: \"true\"\n",
        "q_false: \"False\"\n",
        "q_yes: \"yes\"\n",
        "q_no: \"NO\"\n",
        "q_on: \"on\"\n",
        "q_off: \"off\"\n",
        "q_y: \"y\"\n",
        "q_n: \"n\"\n",
        "q_null: \"null\"\n",
        "q_tilde: \"~\"\n",
        "q_empty: \"\"\n",
        "q_int: \"123\"\n",
        "q_float: \"1.5\"\n",
        "q_hex: \"0x10\"\n",
        "q_oct: \"0o755\"\n",
        "q_bin: \"0b101\"\n",
        "q_inf: \".inf\"\n",
        "q_nan: \".nan\"\n",
        "q_date: \"2024-01-01\"\n",
        "q_time: \"12:30\"\n",
        "q_colon_sp: \"a: b\"\n",
        "q_comment: \"a # b\"\n",
        "q_hash: \"#hash\"\n",
        "q_dash: \"-\"\n",
        "q_dash_sp: \"- item\"\n",
        "q_ctrl: \"a\\0\\rb\"\n",
        "q_trail_sp: \"trailing \\nnext\"\n",
        "q_only_nl: \"\\n\"\n",
        "m_strip: |-\n",
        "  hello\n",
        "  world\n",
        "m_clip: |\n",
        "  hello\n",
        "  world\n",
        "m_keep: |+\n",
        "  hello\n",
        "  world\n",
        "\n",
        "m_lead: |2-\n",
        "    indented\n",
        "  line2\n",
        "m_blank: |-\n",
        "  line1\n",
        "\n",
        "  line2\n",
        "bytes_empty: !!binary\n",
        "bytes_hello: !!binary aGVsbG8=\n",
        "big_int: 1234567890123456789012345678901234567890\n",
        "big_float: 1.234567890123456789012345678901234567890\n",
        "empty_obj: {}\n",
        "empty_list: []\n",
        "nested:\n",
        "  - - 1\n",
        "    - 2\n",
        "  - a: 1\n",
        "    b: |\n",
        "      line1\n",
        "      line2\n",
        "\"true\": 1\n",
        "\"123\": 2\n",
        "\"\": 3\n",
        "\"foo: bar\": 4\n",
    );
    assert_eq!(yaml, expected);

    // Top-level scalars and document_start option
    assert_eq!(
        export_yaml(&MaterializedValue::bytes(b"hello")).unwrap(),
        "!!binary aGVsbG8=\n"
    );
    assert_eq!(
        export_yaml_with(
            &MaterializedValue::int(42),
            YamlOptions::new().with_document_start(DocumentStart::Yes)
        )
        .unwrap(),
        "---\n42\n"
    );
    // Struct with only skipped fields renders `{}` (not `k:\n`)
    let skipped_nested = MaterializedValue::Struct(
        MaterializedStruct::new().with_field(
            "k",
            MaterializedValue::Struct(
                MaterializedStruct::new()
                    .with_field_info(FieldInfo::definition("#D"), MaterializedValue::Int(None)),
            ),
        ),
    );
    assert_eq!(export_yaml(&skipped_nested).unwrap(), "k: {}\n");
}

#[test]
fn cue_exporter_symbolic_concrete_and_options() {
    let rich = MaterializedValue::Struct(
        MaterializedStruct::new()
            .with_attr(Attr::new("pkg", "demo", "@pkg(demo)").with_target(AttrTarget::Struct))
            .with_field("top", MaterializedValue::Top)
            .with_field("num", MaterializedValue::Number)
            .with_field("int_t", MaterializedValue::Int(None))
            .with_field("float_t", MaterializedValue::Float(None))
            .with_field(
                "float_whole",
                MaterializedValue::Float(Some(CueFloat::from_cue_int(&CueInt::Small(2)))),
            )
            .with_field("str_t", MaterializedValue::String(None))
            .with_field("bytes_t", MaterializedValue::Bytes(None))
            .with_field("bool_t", MaterializedValue::Bool(None))
            .with_field("null_v", MaterializedValue::Null)
            .with_field(
                "bytes_v",
                MaterializedValue::bytes(vec![b'b', b'y', b't', b'e', 0x00, 0xff]),
            )
            .with_field(
                "multi_str",
                MaterializedValue::string("line1\ncontains \"\"\" here\nline3"),
            )
            .with_field(
                "err",
                MaterializedValue::bottom(BottomKind::Conflict, "conflicting values 2 and 1"),
            )
            .with_field(
                "bounds",
                MaterializedValue::Bound(vec![
                    (BoundOp::Ge, MaterializedValue::int(1)),
                    (BoundOp::Lt, MaterializedValue::int(5)),
                ]),
            )
            .with_field(
                "regex_bound",
                MaterializedValue::bound(BoundOp::Match, MaterializedValue::string("^a")),
            )
            .with_field(
                "disj",
                MaterializedValue::disjunction(vec![
                    DisjunctionVariant {
                        is_default: true,
                        value: MaterializedValue::Bound(vec![
                            (BoundOp::Ge, MaterializedValue::int(1)),
                            (BoundOp::Lt, MaterializedValue::int(5)),
                        ]),
                    },
                    DisjunctionVariant {
                        is_default: false,
                        value: MaterializedValue::Null,
                    },
                ]),
            )
            .with_field(
                "validator",
                MaterializedValue::Validator(Arc::new(TestMinRunes(3))),
            )
            .with_field(
                "open_list",
                MaterializedValue::List(MaterializedList::open(
                    vec![MaterializedValue::int(1), MaterializedValue::int(2)],
                    Some(MaterializedValue::Int(None)),
                )),
            )
            .with_field(
                "open_top_list",
                MaterializedValue::List(MaterializedList::open(
                    vec![MaterializedValue::int(1)],
                    Some(MaterializedValue::Top),
                )),
            )
            .with_field(
                "closed_struct",
                MaterializedValue::Struct(
                    MaterializedStruct::new()
                        .closed(Closed::Yes)
                        .with_field("x", MaterializedValue::Int(None)),
                ),
            )
            .with_field_info(
                FieldInfo::regular("foo-bar").with_attrs(vec![
                    Attr::new("go", "FooBar", "@go(FooBar)"),
                    Attr::new("go", "FooBar", "@go(FooBar)"), // duplicate raw attr deduplicated
                    Attr::new("json", "fooBar", "@json(fooBar)"),
                ]),
                MaterializedValue::int(3),
            )
            .with_field_info(FieldInfo::regular("_quoted"), MaterializedValue::int(9))
            .with_field_info(
                FieldInfo::definition("#Schema"),
                MaterializedValue::Struct(
                    MaterializedStruct::new()
                        .closed(Closed::Yes)
                        .with_field_info(
                            FieldInfo::regular("req").required(Required::Yes),
                            MaterializedValue::String(None),
                        ),
                ),
            )
            .with_field_info(
                FieldInfo::regular("opt").optional(Optional::Yes),
                MaterializedValue::String(None),
            )
            .with_field_info(
                hidden_field("_secret", MaterializedValue::int(77)).0,
                MaterializedValue::int(77),
            )
            .with_field_info(
                hidden_def_field("_#Internal", MaterializedValue::Bool(None)).0,
                MaterializedValue::Bool(None),
            )
            .with_pattern(
                MaterializedValue::String(None),
                MaterializedValue::Int(None),
            ),
    );

    // Default eval: definitions included, hidden/optional/attributes excluded
    let eval_out = export_cue(&rich).unwrap();
    assert!(eval_out.contains("top: _\n"));
    assert!(eval_out.contains("num: number\n"));
    assert!(eval_out.contains("int_t: int\n"));
    assert!(eval_out.contains("float_t: float\n"));
    assert!(eval_out.contains("float_whole: 2.0\n"));
    assert!(eval_out.contains("bytes_v: 'byte\\x00\\xff'\n"));
    assert!(
        eval_out.contains("#\"\"\"\n    line1\n    contains \"\"\" here\n    line3\n    \"\"\"#")
    );
    assert!(eval_out.contains("err: _|_ // conflicting values 2 and 1\n"));
    assert!(eval_out.contains("bounds: >=1 & <5\n"));
    assert!(eval_out.contains("regex_bound: =~\"^a\"\n"));
    assert!(eval_out.contains("disj: *(>=1 & <5) | null\n"));
    assert!(eval_out.contains("validator: strings.MinRunes(3)\n"));
    assert!(eval_out.contains("open_list: [1, 2, ...int]\n"));
    assert!(eval_out.contains("open_top_list: [1, ...]\n"));
    assert!(eval_out.contains("closed_struct: close({\n    x: int\n})\n"));
    assert!(eval_out.contains("\"foo-bar\": 3\n"));
    assert!(eval_out.contains("\"_quoted\": 9\n"));
    assert!(eval_out.contains("#Schema: {\n    req!: string\n}\n"));
    assert!(eval_out.contains("[string]: int\n"));
    assert!(!eval_out.contains("@pkg(demo)"));
    assert!(!eval_out.contains("@go(FooBar)"));
    assert!(!eval_out.contains("opt?:"));
    assert!(!eval_out.contains("_secret:"));
    assert!(!eval_out.contains("_#Internal:"));

    // `-a -A` (`all` + `attributes`)
    let all_out = export_cue_with(&rich, CueOptions::all().with_attributes(Include::Yes)).unwrap();
    assert!(all_out.starts_with("@pkg(demo)\n"));
    assert!(all_out.contains("opt?: string\n"));
    assert!(all_out.contains("_secret: 77\n"));
    assert!(all_out.contains("_#Internal: bool\n"));
    assert!(all_out.contains("\"foo-bar\": 3 @go(FooBar) @json(fooBar)\n"));
    assert_eq!(all_out.matches("@go(FooBar)").count(), 1);

    // `-H` only (no `-O`, no definitions)
    let hidden_only = export_cue_with(
        &rich,
        CueOptions::eval()
            .with_definitions(Include::No)
            .with_hidden(Include::Yes),
    )
    .unwrap();
    assert!(hidden_only.contains("_secret: 77\n"));
    assert!(!hidden_only.contains("_#Internal:"));
    assert!(!hidden_only.contains("#Schema:"));
    assert!(!hidden_only.contains("opt?:"));

    // Bottom inside list does NOT emit trailing `// comment` that would break closing `]`
    let list_with_bottom = MaterializedValue::List(MaterializedList::closed(vec![
        MaterializedValue::int(1),
        MaterializedValue::bottom(BottomKind::Conflict, "bad item"),
        MaterializedValue::int(2),
    ]));
    assert_eq!(export_cue(&list_with_bottom).unwrap(), "[1, _|_, 2]\n");

    // Concrete mode (`--out cue` / `-c`)
    let concrete_data = MaterializedValue::Struct(
        MaterializedStruct::new()
            .with_field("a", MaterializedValue::int(1))
            .with_field(
                "env",
                MaterializedValue::disjunction(vec![
                    DisjunctionVariant {
                        is_default: true,
                        value: MaterializedValue::string("prod"),
                    },
                    DisjunctionVariant {
                        is_default: false,
                        value: MaterializedValue::string("dev"),
                    },
                ]),
            )
            .with_field(
                "items",
                MaterializedValue::List(MaterializedList::open(
                    vec![MaterializedValue::int(10)],
                    Some(MaterializedValue::Int(None)),
                )),
            )
            .with_field_info(
                FieldInfo::definition("#Def"),
                MaterializedValue::String(None),
            ),
    );
    assert_eq!(
        export_cue_with(&concrete_data, CueOptions::export()).unwrap(),
        "a: 1\nenv: \"prod\"\nitems: [10]\n"
    );
    assert!(export_cue_with(&rich, CueOptions::export()).is_err());

    // Index label + tabs + top_level_braces
    let idx_struct = MaterializedValue::Struct(MaterializedStruct::new().with_field_info(
        index_field("idx", MaterializedValue::int(5)).0,
        MaterializedValue::int(5),
    ));
    assert_eq!(
        export_cue_with(
            &idx_struct,
            CueOptions::eval()
                .with_use_tabs(UseTabs::Yes)
                .with_top_level_braces(Braces::Yes)
        )
        .unwrap(),
        "{\n\t\"idx\": 5\n}\n"
    );
}

#[test]
#[expect(
    clippy::similar_names,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn text_exporter_and_error_cases() {
    assert_eq!(
        export_text(&MaterializedValue::string("hello\nworld")).unwrap(),
        "hello\nworld\n"
    );
    assert_eq!(export_text(&MaterializedValue::string("")).unwrap(), "\n");
    assert_eq!(
        export_text_with(&MaterializedValue::string("raw"), TextOptions::verbatim()).unwrap(),
        "raw"
    );

    let disj = MaterializedValue::disjunction(vec![
        DisjunctionVariant {
            is_default: true,
            value: MaterializedValue::string("chosen"),
        },
        DisjunctionVariant {
            is_default: false,
            value: MaterializedValue::string("other"),
        },
    ]);
    assert_eq!(export_text(&disj).unwrap(), "chosen\n");

    let err_int = export_text(&MaterializedValue::int(42)).unwrap_err();
    assert!(matches!(
        err_int,
        ExportError::InvalidTextType {
            actual: ValueKind::Int,
            ..
        }
    ));

    let err_bytes = export_text(&MaterializedValue::bytes(b"hi")).unwrap_err();
    assert!(matches!(
        err_bytes,
        ExportError::InvalidTextType {
            actual: ValueKind::Bytes,
            ..
        }
    ));

    let err_inc = export_text(&MaterializedValue::String(None)).unwrap_err();
    assert!(err_inc.is_incomplete());

    let err_bot =
        export_text(&MaterializedValue::bottom(BottomKind::UserError, "boom")).unwrap_err();
    assert_eq!(err_bot.bottom_kind(), Some(BottomKind::UserError));
}

#[test]
fn static_dispatch_writers_and_dyn_cli_dispatch() {
    fn encode_static<E: Exporter, V: ValueView, W: FormatWriter>(
        exporter: &E,
        val: &V,
        writer: &mut W,
    ) -> Result<(), ExportError> {
        exporter.export_to(val, writer)
    }

    let val = MaterializedValue::Struct(
        MaterializedStruct::new()
            .with_field("name", MaterializedValue::string("rscue"))
            .with_field("port", MaterializedValue::int(8080)),
    );

    let json = JsonExporter::default();
    let mut vec_buf = Vec::new();
    let mut str_buf = String::new();
    let mut fmt_buf = FmtFormatWriter(String::new());
    let mut io_buf = IoFormatWriter(Vec::new());

    encode_static(&json, &val, &mut vec_buf).unwrap();
    encode_static(&json, &val, &mut str_buf).unwrap();
    encode_static(&json, &val, &mut fmt_buf).unwrap();
    encode_static(&json, &val, &mut io_buf).unwrap();

    assert_eq!(String::from_utf8(vec_buf).unwrap(), str_buf);
    assert_eq!(fmt_buf.0, str_buf);
    assert_eq!(String::from_utf8(io_buf.0).unwrap(), str_buf);

    // Cold CLI dispatch via ExportFormat, boxed DynExporter, and AnyExporter
    assert_eq!(ExportFormat::from_str("JSON").unwrap(), ExportFormat::Json);
    assert_eq!(ExportFormat::from_str("yml").unwrap(), ExportFormat::Yaml);
    assert_eq!(ExportFormat::from_str("CUE").unwrap(), ExportFormat::Cue);
    assert_eq!(ExportFormat::from_str("txt").unwrap(), ExportFormat::Text);
    assert!(ExportFormat::from_str("toml").is_err());

    for fmt in [ExportFormat::Json, ExportFormat::Yaml, ExportFormat::Cue] {
        let boxed: Box<dyn DynExporter> = fmt.into_boxed_exporter();
        assert_eq!(boxed.format(), fmt);
        let dyn_str = boxed.export_dyn_to_string(&val).unwrap();
        let dyn_vec = boxed.export_dyn_to_vec(&val).unwrap();
        assert_eq!(dyn_str.as_bytes(), dyn_vec.as_slice());
        assert_eq!(export_with_format(fmt, &val).unwrap(), dyn_str);

        let any = AnyExporter::from_format(fmt);
        assert_eq!(any.export_to_string(&val).unwrap(), dyn_str);
    }

    // Options implement ExportOptions and serde round-trip cleanly
    assert_eq!(JsonOptions::default().format(), ExportFormat::Json);
    assert_eq!(YamlOptions::default().format(), ExportFormat::Yaml);
    assert_eq!(CueOptions::default().format(), ExportFormat::Cue);
    assert_eq!(TextOptions::default().format(), ExportFormat::Text);

    let json_opts = JsonOptions::pretty()
        .with_escape_html(EscapeHtml::Yes)
        .with_indent(2);
    let ser = serde_json::to_string(&json_opts).unwrap();
    let de: JsonOptions = serde_json::from_str(&ser).unwrap();
    assert_eq!(json_opts, de);

    // Verify large bigint multiplication precision (2^200) in JSON/YAML/CUE
    let pow2_200 = CueInt::Small(1_i128 << 100).mul_int(&CueInt::Small(1_i128 << 100));
    let pow_val = MaterializedValue::Int(Some(pow2_200));
    let expected_2_200 = "1606938044258990275541962092341162602522202993782792835301376\n";
    assert_eq!(export_json(&pow_val).unwrap(), expected_2_200);
    assert_eq!(
        YamlExporter::default().export_to_string(&pow_val).unwrap(),
        expected_2_200
    );
    assert_eq!(
        CueExporter::eval().export_to_string(&pow_val).unwrap(),
        expected_2_200
    );
    assert_eq!(
        TextExporter::verbatim()
            .export_to_string(&MaterializedValue::string("ok"))
            .unwrap(),
        "ok"
    );
}

#[test]
fn go_cue_golden_differential_snapshots() {
    let big_count = parse_cue_int("99999999999999999999999999999999999999").unwrap();
    let precise_rate = parse_cue_float("0.12345678901234567890123456789012345").unwrap();
    let script = "#!/bin/sh\necho \"hello <world> & 'friends'\"\n";

    let doc = MaterializedValue::Struct(
        MaterializedStruct::new()
            .with_field("apiVersion", MaterializedValue::string("apps/v1"))
            .with_field("kind", MaterializedValue::string("Deployment"))
            .with_field(
                "metadata",
                MaterializedValue::Struct(
                    MaterializedStruct::new()
                        .with_field("name", MaterializedValue::string("web-app"))
                        .with_field(
                            "labels",
                            MaterializedValue::Struct(
                                MaterializedStruct::new()
                                    .with_field(
                                        "app.kubernetes.io/name",
                                        MaterializedValue::string("web"),
                                    )
                                    .with_field("true", MaterializedValue::string("yes"))
                                    .with_field("empty", MaterializedValue::string("")),
                            ),
                        ),
                ),
            )
            .with_field(
                "spec",
                MaterializedValue::Struct(
                    MaterializedStruct::new()
                        .with_field(
                            "replicas",
                            MaterializedValue::disjunction(vec![
                                DisjunctionVariant {
                                    is_default: true,
                                    value: MaterializedValue::int(3),
                                },
                                DisjunctionVariant {
                                    is_default: false,
                                    value: MaterializedValue::int(1),
                                },
                            ]),
                        )
                        .with_field("bigCount", MaterializedValue::Int(Some(big_count)))
                        .with_field("preciseRate", MaterializedValue::Float(Some(precise_rate)))
                        .with_field("payload", MaterializedValue::bytes(b"hello"))
                        .with_field("emptyBin", MaterializedValue::bytes(Vec::new()))
                        .with_field("script", MaterializedValue::string(script))
                        .with_field(
                            "containers",
                            MaterializedValue::List(MaterializedList::closed(vec![
                                MaterializedValue::Struct(
                                    MaterializedStruct::new()
                                        .with_field("name", MaterializedValue::string("server"))
                                        .with_field(
                                            "ports",
                                            MaterializedValue::List(MaterializedList::closed(
                                                vec![
                                                    MaterializedValue::int(8080),
                                                    MaterializedValue::int(8443),
                                                ],
                                            )),
                                        )
                                        .with_field(
                                            "args",
                                            MaterializedValue::List(MaterializedList::closed(
                                                vec![
                                                    MaterializedValue::string("--port=8080"),
                                                    MaterializedValue::string("12:30"),
                                                    MaterializedValue::string("2025-01-01"),
                                                    MaterializedValue::string("v1.0.0"),
                                                ],
                                            )),
                                        ),
                                ),
                            ])),
                        ),
                ),
            )
            .with_field_info(
                FieldInfo::definition("#Config"),
                MaterializedValue::Struct(
                    MaterializedStruct::new().with_field("host", MaterializedValue::String(None)),
                ),
            )
            .with_field_info(
                hidden_field("_secret", MaterializedValue::string("hidden")).0,
                MaterializedValue::string("hidden"),
            )
            .with_field_info(
                FieldInfo::regular("opt").optional(Optional::Yes),
                MaterializedValue::Int(None),
            ),
    );

    // Exact byte-for-byte match with `/go/bin/cue export --out json` (v0.18.0)
    let expected_json = concat!(
        "{\n",
        "    \"apiVersion\": \"apps/v1\",\n",
        "    \"kind\": \"Deployment\",\n",
        "    \"metadata\": {\n",
        "        \"name\": \"web-app\",\n",
        "        \"labels\": {\n",
        "            \"app.kubernetes.io/name\": \"web\",\n",
        "            \"true\": \"yes\",\n",
        "            \"empty\": \"\"\n",
        "        }\n",
        "    },\n",
        "    \"spec\": {\n",
        "        \"replicas\": 3,\n",
        "        \"bigCount\": 99999999999999999999999999999999999999,\n",
        "        \"preciseRate\": 0.12345678901234567890123456789012345,\n",
        "        \"payload\": \"aGVsbG8=\",\n",
        "        \"emptyBin\": \"\",\n",
        "        \"script\": \"#!/bin/sh\\necho \\\"hello <world> & 'friends'\\\"\\n\",\n",
        "        \"containers\": [\n",
        "            {\n",
        "                \"name\": \"server\",\n",
        "                \"ports\": [\n",
        "                    8080,\n",
        "                    8443\n",
        "                ],\n",
        "                \"args\": [\n",
        "                    \"--port=8080\",\n",
        "                    \"12:30\",\n",
        "                    \"2025-01-01\",\n",
        "                    \"v1.0.0\"\n",
        "                ]\n",
        "            }\n",
        "        ]\n",
        "    }\n",
        "}\n",
    );
    assert_eq!(export_json(&doc).unwrap(), expected_json);

    // Exact byte-for-byte match with `/go/bin/cue export --out json --escape`
    let expected_json_esc = expected_json.replace("<world> &", "\\u003cworld\\u003e \\u0026");
    assert_eq!(
        export_json_with(
            &doc,
            JsonOptions::pretty().with_escape_html(EscapeHtml::Yes)
        )
        .unwrap(),
        expected_json_esc
    );

    // Exact byte-for-byte match with `/go/bin/cue export --out yaml`
    let expected_yaml = concat!(
        "apiVersion: apps/v1\n",
        "kind: Deployment\n",
        "metadata:\n",
        "  name: web-app\n",
        "  labels:\n",
        "    app.kubernetes.io/name: web\n",
        "    \"true\": \"yes\"\n",
        "    empty: \"\"\n",
        "spec:\n",
        "  replicas: 3\n",
        "  bigCount: 99999999999999999999999999999999999999\n",
        "  preciseRate: 0.12345678901234567890123456789012345\n",
        "  payload: !!binary aGVsbG8=\n",
        "  emptyBin: !!binary\n",
        "  script: |\n",
        "    #!/bin/sh\n",
        "    echo \"hello <world> & 'friends'\"\n",
        "  containers:\n",
        "    - name: server\n",
        "      ports:\n",
        "        - 8080\n",
        "        - 8443\n",
        "      args:\n",
        "        - --port=8080\n",
        "        - \"12:30\"\n",
        "        - \"2025-01-01\"\n",
        "        - v1.0.0\n",
    );
    assert_eq!(export_yaml(&doc).unwrap(), expected_yaml);

    // Exact byte-for-byte match with `/go/bin/cue export --out text -e spec.script`
    let script_val = doc
        .lookup_field("spec")
        .unwrap()
        .lookup_field("script")
        .unwrap();
    assert_eq!(
        export_text(script_val).unwrap(),
        "#!/bin/sh\necho \"hello <world> & 'friends'\"\n\n"
    );

    // Exact CUE `--out cue` export (concrete mode)
    let cue_out = export_cue_with(&doc, CueOptions::export()).unwrap();
    assert!(cue_out.contains("apiVersion: \"apps/v1\"\n"));
    assert!(cue_out.contains("replicas: 3\n"));
    assert!(cue_out.contains("bigCount: 99999999999999999999999999999999999999\n"));
    assert!(cue_out.contains("payload: 'hello'\n"));
    assert!(!cue_out.contains("#Config"));
    assert!(!cue_out.contains("_secret"));
    assert!(!cue_out.contains("opt"));
}
