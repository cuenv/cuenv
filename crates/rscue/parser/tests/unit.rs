//! Tests.
use rscue_core::{
    Arena, DiagnosticSink, FileId, InMemorySourceMap, SourceMap, Span, VecDiagnosticSink,
    parse_cue_number,
};
use rscue_parser::lexer::TokenizeAllArgs;
use rscue_parser::parser::{ParseExprFromStreamArgs, ParseFileFromStreamArgs, ParserParseFileArgs};
use rscue_parser::visit::AstVisitor;
use rscue_parser::{
    AstArena, BinaryOp, CueLexer, CueParser, CueTokenStream, Decl, DeclId, EmbeddingKind, Expr,
    ExprId, FallbackKind, FieldConstraint, FieldId, FieldLabelKind, Lexer, LexerConfig, Parser,
    ParserConfig, PostfixOp, Selector, Stmt, TokenKind, TokenStream, UnaryOp, parse_expr,
    parse_expr_from_stream, parse_file, parse_file_from_stream, tokenize_all, unquote_bytes,
    unquote_string,
};

fn lex(src: &str) -> (Vec<(TokenKind, String, bool)>, VecDiagnosticSink) {
    let mut diags = VecDiagnosticSink::new();
    let toks = tokenize_all(TokenizeAllArgs {
        file_id: FileId::new(0),
        src,
        config: LexerConfig {
            scan_comments: false,
            insert_commas: true,
        },
        diags: &mut diags,
    });
    let summary = toks
        .into_iter()
        .map(|t| (t.kind, t.slice.to_string(), t.is_elided_comma()))
        .collect();
    (summary, diags)
}

fn lex_no_commas(src: &str) -> (Vec<(TokenKind, String)>, VecDiagnosticSink) {
    let mut diags = VecDiagnosticSink::new();
    let toks = tokenize_all(TokenizeAllArgs {
        file_id: FileId::new(0),
        src,
        config: LexerConfig {
            scan_comments: true,
            insert_commas: false,
        },
        diags: &mut diags,
    });
    let summary = toks
        .into_iter()
        .map(|t| (t.kind, t.slice.to_string()))
        .collect();
    (summary, diags)
}

#[test]
fn lex_all_operators_keywords_identifiers_and_attributes() {
    let src = concat!(
        "package import for in if let null true false\n",
        "a #Def _hidden _#hiddenDef _ __kw $dollar #_x a۰۱۸ foo६४ ŝfoo\n",
        "+ - * / & && | || == != < <= > >= =~ !~ ! = : ? ~ ... _|_ . , ; ( ) [ ] { }\n",
        "@go(Field,omitempty) @embed(file=a/b.sql, type=text) @nested([{()}]()) @quoted(\"a)b\", \"{\")\n",
        "// trailing comment\n",
    );
    let (toks, diags) = lex_no_commas(src);
    assert!(
        !diags.has_errors(),
        "unexpected errors: {:?}",
        diags.diagnostics()
    );

    let expected = vec![
        (TokenKind::KwPackage, "package"),
        (TokenKind::KwImport, "import"),
        (TokenKind::KwFor, "for"),
        (TokenKind::KwIn, "in"),
        (TokenKind::KwIf, "if"),
        (TokenKind::KwLet, "let"),
        (TokenKind::KwNull, "null"),
        (TokenKind::KwTrue, "true"),
        (TokenKind::KwFalse, "false"),
        (TokenKind::Ident, "a"),
        (TokenKind::Ident, "#Def"),
        (TokenKind::Ident, "_hidden"),
        (TokenKind::Ident, "_#hiddenDef"),
        (TokenKind::Ident, "_"),
        (TokenKind::Ident, "__kw"),
        (TokenKind::Ident, "$dollar"),
        (TokenKind::Ident, "#_x"),
        (TokenKind::Ident, "a۰۱۸"),
        (TokenKind::Ident, "foo६४"),
        (TokenKind::Ident, "ŝfoo"),
        (TokenKind::Plus, "+"),
        (TokenKind::Minus, "-"),
        (TokenKind::Star, "*"),
        (TokenKind::Slash, "/"),
        (TokenKind::Amp, "&"),
        (TokenKind::AmpAmp, "&&"),
        (TokenKind::Pipe, "|"),
        (TokenKind::PipePipe, "||"),
        (TokenKind::EqEq, "=="),
        (TokenKind::Ne, "!="),
        (TokenKind::Lt, "<"),
        (TokenKind::Le, "<="),
        (TokenKind::Gt, ">"),
        (TokenKind::Ge, ">="),
        (TokenKind::Match, "=~"),
        (TokenKind::NotMatch, "!~"),
        (TokenKind::Bang, "!"),
        (TokenKind::Eq, "="),
        (TokenKind::Colon, ":"),
        (TokenKind::Question, "?"),
        (TokenKind::Tilde, "~"),
        (TokenKind::Ellipsis, "..."),
        (TokenKind::Bottom, "_|_"),
        (TokenKind::Dot, "."),
        (TokenKind::Comma, ","),
        (TokenKind::Semicolon, ";"),
        (TokenKind::LParen, "("),
        (TokenKind::RParen, ")"),
        (TokenKind::LBracket, "["),
        (TokenKind::RBracket, "]"),
        (TokenKind::LBrace, "{"),
        (TokenKind::RBrace, "}"),
        (TokenKind::Attr, "@go(Field,omitempty)"),
        (TokenKind::Attr, "@embed(file=a/b.sql, type=text)"),
        (TokenKind::Attr, "@nested([{()}]())"),
        (TokenKind::Attr, "@quoted(\"a)b\", \"{\")"),
        (TokenKind::Comment, "// trailing comment"),
        (TokenKind::Eof, ""),
    ];
    let got: Vec<(TokenKind, &str)> = toks.iter().map(|(k, s)| (*k, s.as_str())).collect();
    assert_eq!(got, expected);
}

#[test]
fn lex_numeric_literals_and_float_si_following_rules() {
    let src = "0, 42, 1_000_000, 0xBad_Face, 0Xff_00, 0o755, 0b1010_0101, .5, 1., 1e6, 2.718e-2, 1.5G, 1.3Ki, .5K, 0M, 0Ki";
    let (toks, diags) = lex_no_commas(src);
    assert!(
        !diags.has_errors(),
        "unexpected errors: {:?}",
        diags.diagnostics()
    );

    let got_non_comma: Vec<(TokenKind, &str)> = toks
        .iter()
        .filter(|(k, _)| *k != TokenKind::Comma)
        .map(|(k, s)| (*k, s.as_str()))
        .collect();
    let expected = vec![
        (TokenKind::Int, "0"),
        (TokenKind::Int, "42"),
        (TokenKind::Int, "1_000_000"),
        (TokenKind::Int, "0xBad_Face"),
        (TokenKind::Int, "0Xff_00"),
        (TokenKind::Int, "0o755"),
        (TokenKind::Int, "0b1010_0101"),
        (TokenKind::Float, ".5"),
        (TokenKind::Float, "1."),
        (TokenKind::Float, "1e6"),
        (TokenKind::Float, "2.718e-2"),
        (TokenKind::Int, "1.5G"),
        (TokenKind::Int, "1.3Ki"),
        (TokenKind::Int, ".5K"),
        (TokenKind::Int, "0M"),
        (TokenKind::Int, "0Ki"),
        (TokenKind::Eof, ""),
    ];
    assert_eq!(got_non_comma, expected);

    // Every scanned number token should parse via rscue_core::parse_cue_number
    for (k, s) in &got_non_comma {
        if *k == TokenKind::Int || *k == TokenKind::Float {
            let n = parse_cue_number(s).unwrap();
            assert_eq!(n.is_int(), *k == TokenKind::Int);
        }
    }

    // Spec rule: float_lit / si_lit cannot follow ident, value keyword, bottom, number, string, ), ], }, ?, .
    let (toks_a, _) = lex_no_commas("a 3.2Ti");
    assert_eq!(
        toks_a,
        vec![
            (TokenKind::Ident, "a".into()),
            (TokenKind::Int, "3".into()),
            (TokenKind::Dot, ".".into()),
            (TokenKind::Int, "2".into()),
            (TokenKind::Ident, "Ti".into()),
            (TokenKind::Eof, String::new()),
        ]
    );

    let (toks_b, _) = lex_no_commas("a .5e3");
    assert_eq!(
        toks_b,
        vec![
            (TokenKind::Ident, "a".into()),
            (TokenKind::Dot, ".".into()),
            (TokenKind::Int, "5".into()),
            (TokenKind::Ident, "e3".into()),
            (TokenKind::Eof, String::new()),
        ]
    );

    let (toks_c, _) = lex_no_commas("a + 3.2Ti + .5e3");
    assert_eq!(
        toks_c,
        vec![
            (TokenKind::Ident, "a".into()),
            (TokenKind::Plus, "+".into()),
            (TokenKind::Int, "3.2Ti".into()),
            (TokenKind::Plus, "+".into()),
            (TokenKind::Float, ".5e3".into()),
            (TokenKind::Eof, String::new()),
        ]
    );

    // `1...` must tokenize as Int("1") followed by Ellipsis("..."), NOT Float("1.")
    let (toks_ell, _) = lex_no_commas("1...");
    assert_eq!(
        toks_ell,
        vec![
            (TokenKind::Int, "1".into()),
            (TokenKind::Ellipsis, "...".into()),
            (TokenKind::Eof, String::new()),
        ]
    );

    // `if .5 < 1` and `a\n.5` allow float after `if` and elided comma
    let (toks_if, _) = lex("if .5 < 1 {}");
    assert_eq!(toks_if[0].0, TokenKind::KwIf);
    assert_eq!(toks_if[1].0, TokenKind::Float);
    assert_eq!(toks_if[1].1, ".5");

    let (toks_nl, _) = lex("a\n.5");
    assert_eq!(toks_nl[0].0, TokenKind::Ident);
    assert!(toks_nl[1].2); // elided comma
    assert_eq!(toks_nl[2].0, TokenKind::Float);
    assert_eq!(toks_nl[2].1, ".5");
}

#[test]
#[expect(
    clippy::similar_names,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn lex_auto_comma_insertion_and_bang_vs_ne_not_match() {
    // Tokens that trigger automatic comma at EOL/EOF
    for (src, expected_first) in [
        ("foo\n", TokenKind::Ident),
        ("true\n", TokenKind::KwTrue),
        ("_|_\n", TokenKind::Bottom),
        ("42\n", TokenKind::Int),
        ("1.5\n", TokenKind::Float),
        ("\"s\"\n", TokenKind::String),
        ("'b'\n", TokenKind::Bytes),
        (")\n", TokenKind::RParen),
        ("]\n", TokenKind::RBracket),
        ("}\n", TokenKind::RBrace),
        ("?\n", TokenKind::Question),
        ("!\n", TokenKind::Bang),
        ("...\n", TokenKind::Ellipsis),
        ("@go(A)\n", TokenKind::Attr),
        (";\n", TokenKind::Semicolon),
    ] {
        let (toks, diags) = lex(src);
        assert!(
            !diags.has_errors(),
            "src={src:?}: {:?}",
            diags.diagnostics()
        );
        assert_eq!(toks[0].0, expected_first, "src={src:?}");
        assert_eq!(toks[1].0, TokenKind::Comma, "missing comma for {src:?}");
        assert!(toks[1].2, "expected elided comma for {src:?}");
        assert_eq!(toks[2].0, TokenKind::Eof);
    }

    // `!` triggers comma at EOL, whereas `!=` and `!~` do NOT!
    let (toks_ne, _) = lex("a !=\n1");
    assert_eq!(
        toks_ne,
        vec![
            (TokenKind::Ident, "a".into(), false),
            (TokenKind::Ne, "!=".into(), false),
            (TokenKind::Int, "1".into(), false),
            (TokenKind::Comma, String::new(), true),
            (TokenKind::Eof, String::new(), false),
        ]
    );

    let (toks_nm, _) = lex("a !~\n\"x\"");
    assert_eq!(
        toks_nm,
        vec![
            (TokenKind::Ident, "a".into(), false),
            (TokenKind::NotMatch, "!~".into(), false),
            (TokenKind::String, "\"x\"".into(), false),
            (TokenKind::Comma, String::new(), true),
            (TokenKind::Eof, String::new(), false),
        ]
    );

    // Comma is suppressed before `:` or `,` on the next line (even after `?` or `!`)
    let (toks_colon, _) = lex("a!\n: int\nb?\n: string");
    assert_eq!(
        toks_colon,
        vec![
            (TokenKind::Ident, "a".into(), false),
            (TokenKind::Bang, "!".into(), false),
            (TokenKind::Colon, ":".into(), false),
            (TokenKind::Ident, "int".into(), false),
            (TokenKind::Comma, String::new(), true),
            (TokenKind::Ident, "b".into(), false),
            (TokenKind::Question, "?".into(), false),
            (TokenKind::Colon, ":".into(), false),
            (TokenKind::Ident, "string".into(), false),
            (TokenKind::Comma, String::new(), true),
            (TokenKind::Eof, String::new(), false),
        ]
    );

    // Comment after a comma-triggering token emits the elided comma before the comment
    let (toks_cmt, _) = lex("foo // comment\nbar");
    assert_eq!(
        toks_cmt,
        vec![
            (TokenKind::Ident, "foo".into(), false),
            (TokenKind::Comma, String::new(), true),
            (TokenKind::Ident, "bar".into(), false),
            (TokenKind::Comma, String::new(), true),
            (TokenKind::Eof, String::new(), false),
        ]
    );
}

#[test]
fn strings_bytes_multiline_hash_and_escapes() {
    // Basic escapes
    assert_eq!(
        unquote_string(r#""\a\b\f\n\r\t\v\/\\\"""#).unwrap(),
        "\x07\x08\x0c\n\r\t\x0b/\\\""
    );
    assert_eq!(
        unquote_string(r#""\u65e5\U0000672c\u8a9e""#).unwrap(),
        "日本語"
    );
    // Surrogate pair folding
    assert_eq!(unquote_string(r#""\uD83D\uDE00""#).unwrap(), "😀");
    assert!(unquote_string(r#""\uD800""#).is_err());

    // Bytes escapes (octal and hex)
    assert_eq!(
        unquote_bytes(r"'a\000\377\xab\xff\'\/\u00FF'").unwrap(),
        vec![b'a', 0x00, 0xff, 0xab, 0xff, b'\'', b'/', 0xc3, 0xbf]
    );
    // Hex & octal escapes rejected in double-quoted string literals
    assert!(unquote_string(r#""\xab""#).is_err());
    assert!(unquote_string(r#""\007""#).is_err());

    // Hash-delimited literals
    assert_eq!(
        unquote_string("#\"hello \\(world) \\n \\#n \"\"#").unwrap(),
        "hello \\(world) \\n \n \""
    );
    assert_eq!(unquote_string(r###"##""# "##"###).unwrap(), "\"# ");
    assert_eq!(unquote_string(r##"#"""#"##).unwrap(), "\"");
    assert_eq!(unquote_string("#\"\"#").unwrap(), "");
    assert_eq!(unquote_string("#\"\"hello\"\"#").unwrap(), "\"hello\"");

    // Multiline indentation stripping, empty lines, CR stripping, and line continuation
    let haiku = "\"\"\"\n\tlily:\n\tout\n\n\t\t—Nick\n\t\"\"\"";
    assert_eq!(unquote_string(haiku).unwrap(), "lily:\nout\n\n\t—Nick");

    let crlf = "\"\"\"\r\n  line1\r\n  line2\r\n  \"\"\"";
    assert_eq!(unquote_string(crlf).unwrap(), "line1\nline2");

    let cont = "\"\"\"\n  hello \\\n  world\n  \"\"\"";
    assert_eq!(unquote_string(cont).unwrap(), "hello world");

    let hash_cont = "#\"\"\"\n  hello \\#\n  world\n  \"\"\"#";
    assert_eq!(unquote_string(hash_cont).unwrap(), "hello world");

    assert_eq!(unquote_string("\"\"\"\n\"\"\"").unwrap(), "");
    assert_eq!(unquote_string("\"\"\"\n\n\"\"\"").unwrap(), "");
    assert_eq!(unquote_string("\"\"\"\n  \n  \"\"\"").unwrap(), "");

    // Escaped last newline is invalid
    assert!(unquote_string("\"\"\"\n  abc\\\n  \"\"\"").is_err());
    // Mismatched indentation is invalid
    assert!(unquote_string("\"\"\"\n  abc\n\t\"\"\"").is_err());
}

#[test]
fn parse_nested_interpolations_and_multiline_interpolations() {
    let src = r##"
a: "hello, \(name)!"
b: #"raw \(not_interp) and \#({ x: "deep \(y)" }.x)!"#
c: """
    first: \(a)
    second: \(
        1 + 2
    )
    """
d: 'bytes \x00\(1)!'
"##;
    let mut diags = VecDiagnosticSink::new();
    let (file, arena) = parse_file(FileId::new(0), src, &mut diags);
    assert!(!diags.has_errors(), "errors: {:?}", diags.diagnostics());

    let decls = arena.decl_list(file.decls);
    assert_eq!(decls.len(), 4);

    // Verify multiline interpolation `c` stripped indentation from all literal parts
    let Decl::Field(c_fid) = arena.decl(decls[2]) else {
        panic!("expected field c");
    };
    let Expr::Interpolation(c_interp) = arena.expr(arena.field(*c_fid).value) else {
        panic!("expected interpolation");
    };
    let parts = arena.interp_parts(c_interp.parts);
    assert_eq!(parts.len(), 5);
    match parts[0] {
        rscue_parser::InterpPart::Str { value, .. } => assert_eq!(arena.str(value), "first: "),
        _ => panic!("expected Str part"),
    }
    match parts[2] {
        rscue_parser::InterpPart::Str { value, .. } => {
            assert_eq!(arena.str(value), "\nsecond: ");
        }
        _ => panic!("expected Str part"),
    }
    match parts[4] {
        rscue_parser::InterpPart::Str { value, .. } => assert_eq!(arena.str(value), ""),
        _ => panic!("expected Str part"),
    }

    // Verify bytes interpolation `d` decoded `\x00` properly
    let Decl::Field(d_fid) = arena.decl(decls[3]) else {
        panic!("expected field d");
    };
    let Expr::Interpolation(d_interp) = arena.expr(arena.field(*d_fid).value) else {
        panic!("expected bytes interpolation");
    };
    assert!(d_interp.is_bytes);
    let d_parts = arena.interp_parts(d_interp.parts);
    match d_parts[0] {
        rscue_parser::InterpPart::Bytes { value, .. } => {
            assert_eq!(arena.bytes(value), b"bytes \x00");
        }
        _ => panic!("expected Bytes part"),
    }
}

#[test]
#[expect(
    clippy::similar_names,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn parse_operator_precedence_unary_and_postfix_ellipsis() {
    let mut diags = VecDiagnosticSink::new();
    // `|` < `&` < `||` < `&&` < `==` < `+` < `*`
    let (expr, arena) = parse_expr(
        FileId::new(0),
        "a | b & c || d && e == f + g * h",
        &mut diags,
    );
    assert!(!diags.has_errors(), "{:?}", diags.diagnostics());

    let Expr::Binary {
        op: BinaryOp::Or,
        rhs: and_expr,
        ..
    } = arena.expr(expr)
    else {
        panic!("expected top-level `|`");
    };
    let Expr::Binary {
        op: BinaryOp::And,
        rhs: lor_expr,
        ..
    } = arena.expr(*and_expr)
    else {
        panic!("expected `&` under `|`");
    };
    let Expr::Binary {
        op: BinaryOp::LogOr,
        rhs: land_expr,
        ..
    } = arena.expr(*lor_expr)
    else {
        panic!("expected `||` under `&`");
    };
    let Expr::Binary {
        op: BinaryOp::LogAnd,
        rhs: eq_expr,
        ..
    } = arena.expr(*land_expr)
    else {
        panic!("expected `&&` under `||`");
    };
    let Expr::Binary {
        op: BinaryOp::Eq,
        rhs: add_expr,
        ..
    } = arena.expr(*eq_expr)
    else {
        panic!("expected `==` under `&&`");
    };
    let Expr::Binary {
        op: BinaryOp::Add,
        rhs: mul_expr,
        ..
    } = arena.expr(*add_expr)
    else {
        panic!("expected `+` under `==`");
    };
    assert!(matches!(
        arena.expr(*mul_expr),
        Expr::Binary {
            op: BinaryOp::Mul,
            ..
        }
    ));

    // Unary bounds, default *, postfix ..., postfix ?, selectors, index, slice, call
    let src = r#"
package demo

import (
    "strings"
    cf "registry.terraform.io/cloudflare/cloudflare:cloudflare_provider"
)

schema.#Base...
bounds: >=0 & <=255 & !=42 & =~"^[a-z]+$" & !~"bad"
def: *"tcp" | "udp"
chain: obj.sub.#Def._hidden."k-1"[0][1:3](a, b)...
optRef: obj.field?
idxOpt: list[0]?
mathDiv: div(10, 3)
div: 42
"#;
    let mut diags = VecDiagnosticSink::new();
    let (file, arena) = parse_file(FileId::new(0), src, &mut diags);
    assert!(!diags.has_errors(), "{:?}", diags.diagnostics());

    assert_eq!(arena.str(file.package.unwrap().name.name), "demo");
    let imports = arena.import_decls(file.imports);
    assert_eq!(imports.len(), 1);
    let specs = arena.import_specs(arena.import_decl(imports[0]).specs);
    assert_eq!(specs.len(), 2);
    let cf = arena.import_spec(specs[1]);
    assert_eq!(arena.str(cf.alias.unwrap().name), "cf");
    assert_eq!(
        arena.str(cf.path),
        "registry.terraform.io/cloudflare/cloudflare"
    );
    assert_eq!(arena.str(cf.pkg_qualifier.unwrap()), "cloudflare_provider");

    let decls = arena.decl_list(file.decls);
    // First decl: `schema.#Base...` embedding
    let Decl::Embedding(emb) = arena.decl(decls[0]) else {
        panic!("expected embedding");
    };
    let EmbeddingKind::Expr(emb_expr) = emb.kind else {
        panic!("expected expr embedding");
    };
    let Expr::Postfix {
        op: PostfixOp::Ellipsis,
        expr: inner,
        ..
    } = arena.expr(emb_expr)
    else {
        panic!("expected postfix ellipsis");
    };
    assert!(matches!(
        arena.expr(*inner),
        Expr::Selector {
            sel: Selector::Ident(_),
            ..
        }
    ));

    // `bounds` unary checks
    let Decl::Field(bounds_fid) = arena.decl(decls[1]) else {
        panic!("expected bounds field");
    };
    let Expr::Binary {
        op: BinaryOp::And,
        rhs: not_match_expr,
        ..
    } = arena.expr(arena.field(*bounds_fid).value)
    else {
        panic!("expected &");
    };
    assert!(matches!(
        arena.expr(*not_match_expr),
        Expr::Unary {
            op: UnaryOp::NotMatch,
            ..
        }
    ));

    // `chain` ends with Postfix(Ellipsis, Call(Slice(Index(Selector(...)))))
    let Decl::Field(chain_fid) = arena.decl(decls[3]) else {
        panic!("expected chain field");
    };
    let Expr::Postfix {
        op: PostfixOp::Ellipsis,
        expr: call_id,
        ..
    } = arena.expr(arena.field(*chain_fid).value)
    else {
        panic!("expected postfix ellipsis");
    };
    let Expr::Call { func: slice_id, .. } = arena.expr(*call_id) else {
        panic!("expected call");
    };
    assert!(matches!(arena.expr(*slice_id), Expr::Slice { .. }));
}

#[test]
fn parse_fields_aliases_multi_label_ellipsis_and_comprehensions() {
    let src = r#"
ci: pipelines: pullRequest?: provider: github: permissions!: {
    contents: "read"
    ...string
} @go(Permissions) @json(permissions)

prefixField: X="k-1": 1
dynAlias: Y=(k): 2
patOuterAlias: Z=[string]: 3
patInnerAlias: [K=string]: { key: K }
valAlias: foo: V={ a: V.b, b: 1 }
postfixSingle: tasks~T: { count: 1 }
postfixDual: zones: [string]~(Name, Val): { name: Name, v: Val }
interpLabel: "\(k)_suf"?: int
k: "dyn"

list1: [1, 2, ...]
list2: [1, 2, ...int]
listNewline: [
    1
    2
]
listComp: [
    _A,
    if cond { x },
    for idx, val in items if val > 0 let doubled = val * 2 { doubled },
    ...string
]

chainedComp: {
    for k, v in m if v > 0 let x = v + 1 for y in x {
        "\(k)": y
    }
}

tryElse: {
    if ok {
        a: 1
    } else {
        a: 2
    }
    for x in xs {
        "\(x)": x
    } otherwise {
        empty: true
    }
}
"#;
    let mut diags = VecDiagnosticSink::new();
    let (file, arena) = parse_file(FileId::new(0), src, &mut diags);
    assert!(!diags.has_errors(), "{:?}", diags.diagnostics());

    let decls = arena.decl_list(file.decls);
    // Inspect multi-label field `ci: pipelines: pullRequest?: provider: github: permissions!`
    let Decl::Field(f0) = arena.decl(decls[0]) else {
        panic!("expected field");
    };
    let field0 = arena.field(*f0);
    let labels = arena.field_labels(field0.labels);
    assert_eq!(labels.len(), 6);
    assert_eq!(labels[2].constraint, FieldConstraint::Optional);
    assert_eq!(labels[5].constraint, FieldConstraint::Required);
    assert_eq!(arena.attr_list(field0.attrs).len(), 2);

    // Check `...string` inside permissions struct
    let Expr::Struct(st) = arena.expr(field0.value) else {
        panic!("expected struct value");
    };
    let st_decls = arena.decl_list(st.decls);
    assert!(matches!(
        arena.decl(st_decls[1]),
        Decl::Ellipsis(e) if e.ty.is_some()
    ));

    // Check `patInnerAlias: [K=string]: ...`
    let Decl::Field(f_pat_inner) = arena.decl(decls[4]) else {
        panic!("expected patInnerAlias");
    };
    let pat_lbl = &arena.field_labels(arena.field(*f_pat_inner).labels)[1];
    let FieldLabelKind::Pattern(pat_expr) = pat_lbl.kind else {
        panic!("expected pattern label");
    };
    assert!(matches!(arena.expr(pat_expr), Expr::Alias { .. }));

    // Check `postfixDual: zones: [string]~(Name, Val): ...`
    let Decl::Field(f_dual) = arena.decl(decls[7]) else {
        panic!("expected postfixDual");
    };
    let dual_lbls = arena.field_labels(arena.field(*f_dual).labels);
    assert_eq!(dual_lbls.len(), 3);
    let pa = dual_lbls[2].postfix_alias.unwrap();
    assert_eq!(arena.str(pa.label_alias.unwrap().name), "Name");
    assert_eq!(arena.str(pa.value_alias.name), "Val");

    // Check `listComp` mixed elements + comprehensions + trailing `...string`
    let Decl::Field(f_lcomp) = arena.decl(decls[13]) else {
        panic!("expected listComp");
    };
    let Expr::List(lcomp) = arena.expr(arena.field(*f_lcomp).value) else {
        panic!("expected list");
    };
    let elems = arena.expr_list(lcomp.elems);
    assert_eq!(elems.len(), 3);
    assert!(matches!(arena.expr(elems[0]), Expr::Ident(_)));
    assert!(matches!(arena.expr(elems[1]), Expr::Comprehension(_)));
    let Expr::Comprehension(c) = arena.expr(elems[2]) else {
        panic!("expected comprehension");
    };
    let clauses = arena.stmt_list(c.clauses);
    assert_eq!(clauses.len(), 3);
    assert!(matches!(arena.stmt(clauses[0]), Stmt::For(_)));
    assert!(matches!(arena.stmt(clauses[1]), Stmt::If(_)));
    assert!(matches!(arena.stmt(clauses[2]), Stmt::Let(_)));
    assert!(lcomp.ellipsis.as_ref().unwrap().ty.is_some());

    // Check `chainedComp`
    let Decl::Field(f_chained) = arena.decl(decls[14]) else {
        panic!("expected chainedComp");
    };
    let Expr::Struct(chained_st) = arena.expr(arena.field(*f_chained).value) else {
        panic!("expected struct");
    };
    let Decl::Embedding(emb) = arena.decl(arena.decl_list(chained_st.decls)[0]) else {
        panic!("expected comprehension embedding");
    };
    let EmbeddingKind::Comprehension(cc) = &emb.kind else {
        panic!("expected comprehension");
    };
    assert_eq!(arena.stmt_list(cc.clauses).len(), 4);

    // Check `tryElse` fallback kinds
    let Decl::Field(f_fb) = arena.decl(decls[15]) else {
        panic!("expected tryElse");
    };
    let Expr::Struct(fb_st) = arena.expr(arena.field(*f_fb).value) else {
        panic!("expected struct");
    };
    let fb_decls = arena.decl_list(fb_st.decls);
    let Decl::Embedding(e0) = arena.decl(fb_decls[0]) else {
        panic!("expected emb");
    };
    let EmbeddingKind::Comprehension(c0) = &e0.kind else {
        panic!("expected comp");
    };
    assert_eq!(c0.fallback.unwrap().kind, FallbackKind::Else);
    let Decl::Embedding(e1) = arena.decl(fb_decls[1]) else {
        panic!("expected emb");
    };
    let EmbeddingKind::Comprehension(c1) = &e1.kind else {
        panic!("expected comp");
    };
    assert_eq!(c1.fallback.unwrap().kind, FallbackKind::Otherwise);
}

struct Counter {
    idents: usize,
    fields: usize,
}
impl AstVisitor for Counter {
    fn visit_ident(&mut self, _arena: &AstArena, _ident: rscue_parser::Ident) {
        self.idents += 1;
    }
    fn visit_field(&mut self, arena: &AstArena, field_id: FieldId) {
        self.fields += 1;
        rscue_parser::visit::walk_field(self, arena, field_id);
    }
}

#[test]
fn trait_static_dispatch_arena_and_visitor() {
    struct ParseViaTraitsArgs<'a0, 'a1, 'a2, S, P, D>
    where
        P: Parser,
        D: DiagnosticSink,
    {
        stream: S,
        arena: &'a0 mut AstArena,
        diags: &'a1 mut D,
        _parser: &'a2 mut P,
    }

    fn parse_via_traits<'src, S, P, D>(
        ParseViaTraitsArgs {
            mut stream,
            arena,
            diags,
            _parser,
        }: ParseViaTraitsArgs<'_, '_, '_, S, P, D>,
    ) -> rscue_parser::File
    where
        S: TokenStream<'src>,
        P: Parser,
        D: DiagnosticSink,
    {
        parse_file_from_stream(ParseFileFromStreamArgs {
            stream: &mut stream,
            config: ParserConfig::default(),
            arena,
            diags,
        })
    }

    fn make_stream<'src, L: Lexer<'src>, D: DiagnosticSink>(
        lexer: L,
        diags: &mut D,
    ) -> CueTokenStream<'src, L> {
        CueTokenStream::new(lexer, diags)
    }

    let src = "package t\na: b: 1\nc: [1, 2]\n";
    let mut map = InMemorySourceMap::new();
    let fid = map.add_file("t.cue", src);
    let mut arena = AstArena::new();
    let mut diags = VecDiagnosticSink::new();
    let mut parser = CueParser::new();

    let stream = make_stream(CueLexer::new(fid, src), &mut diags);
    let file = parse_via_traits(ParseViaTraitsArgs {
        stream,
        arena: &mut arena,
        diags: &mut diags,
        _parser: &mut parser,
    });
    assert!(!diags.has_errors());

    // Verify rscue_core::Arena trait implementations on AstArena
    let first_decl_id: DeclId = arena.decl_list(file.decls)[0];
    let first_decl: &Decl = <AstArena as Arena<DeclId, Decl>>::get(&arena, first_decl_id);
    let Decl::Field(field_id) = *first_decl else {
        panic!("expected field");
    };
    let field = <AstArena as Arena<FieldId, _>>::get(&arena, field_id);
    let val_expr_id: ExprId = field.value;
    let val_expr = <AstArena as Arena<ExprId, Expr>>::get(&arena, val_expr_id);
    assert!(matches!(val_expr, Expr::Int(_)));

    // Verify AstVisitor walks everything
    let mut counter = Counter {
        idents: 0,
        fields: 0,
    };
    counter.visit_file(&arena, &file);
    assert_eq!(counter.fields, 2);
    // package `t`, field labels `a`, `b`, `c`
    assert_eq!(counter.idents, 4);

    // Also test parse_expr_from_stream
    let mut diags2 = VecDiagnosticSink::new();
    let mut arena2 = AstArena::new();
    let mut stream2 = CueTokenStream::new(CueLexer::new(fid, "1 + 2"), &mut diags2);
    let eid = parse_expr_from_stream(ParseExprFromStreamArgs {
        stream: &mut stream2,
        config: ParserConfig::default(),
        arena: &mut arena2,
        diags: &mut diags2,
    });
    assert!(!diags2.has_errors());
    assert!(matches!(arena2.expr(eid), Expr::Binary { .. }));
}

#[test]
fn error_recovery_and_invalid_syntax_diagnostics() {
    let invalid_cases = [
        // Unclosed delimiters and strings
        "a: {\n  b: 1\n",
        "a: [1, 2\n",
        "a: (1 + 2\n",
        "a: \"unterminated\nb: 2\n",
        "a: \"interp \\(1 + 2\nb: 2\n",
        "a: \"\"\"\nno_opening_nl\"\"\"\n",
        "a: \"\"\"\n  bad\n\t\"\"\"\n",
        // Invalid attributes
        "a: 1 @foo\nb: 2\n",
        "a: 1 @foo(]) \nb: 2\n",
        "a: 1 @foo(\"\\(x)\")\nb: 2\n",
        // Invalid numbers / escapes / BOM / curly quotes / reserved idents
        "a: 01\nb: 0x\nc: 0b\nd: 0o\ne: 1e\nf: 1_\n",
        "a: \"\\q\"\nb: \"\\x00\"\nc: \"\\007\"\n",
        "a: “curly”\n",
        "__reserved: 1\n",
        // Invalid imports & package
        "package _\n",
        "import \"\\(dyn)\"\n",
        "import \"invalid path with spaces\"\n",
        // Invalid labels & syntax
        "[string]?: int\n",
        "[string]!: int\n",
        "a: {\n  b: @\n  c: 3\n}\n",
        "a: [1 2]\n",
        "a: {\n  x: + \n  y: 2\n}\n",
    ];

    let mut parser = CueParser::new();
    for (idx, src) in invalid_cases.iter().enumerate() {
        let mut arena = AstArena::new();
        let mut diags = VecDiagnosticSink::new();
        let file = parser.parse_file(ParserParseFileArgs {
            file_id: FileId::new(u32::try_from(idx).unwrap_or(u32::MAX)),
            source: src,
            arena: &mut arena,
            diags: &mut diags,
        });
        assert!(
            diags.has_errors(),
            "expected diagnostic for invalid case #{idx}: {src:?}"
        );
        assert_eq!(
            file.span,
            Span::new(
                FileId::new(u32::try_from(idx).unwrap_or(u32::MAX)),
                0,
                u32::try_from(src.len()).unwrap_or(u32::MAX)
            )
        );
    }

    // Verify recovery continues parsing valid subsequent declarations after an error!
    for recovery_src in [
        "bad: @\ngood: 42\n",
        "bad: [1 2]\ngood: 42\n",
        "bad: 1 + )\ngood: 42\n",
    ] {
        let mut diags = VecDiagnosticSink::new();
        let (file, arena) = parse_file(FileId::new(0), recovery_src, &mut diags);
        assert!(diags.has_errors(), "expected error for {recovery_src:?}");
        let decls = arena.decl_list(file.decls);
        assert!(
            decls.len() >= 2,
            "expected parser to recover and parse `good: 42` for {recovery_src:?}, got {} decls",
            decls.len()
        );
    }
}

#[test]
fn parse_keywords_as_labels_refs_and_selectors() {
    let src = r"
package pkg

if: 1
for: 2
let: 3
in: 4
package: 5
import: 6
null: 7
true: 8
false: 9
try: 10
else: 11
otherwise: 12
fallback: 13
if!: int
for?: int
let~L: { x: L }

let imp = 1
let pkg = 2

refs: if + for + let + in + package + import + try + else + otherwise + fallback + imp + pkg
sels: x.if + x.for + x.let + x.null + x.true + x.false + x.try + x.else + x.package + x.import
calls: try(1) + else(2) + otherwise(3) + fallback(4)
kwList: [if, for, let, in, package, import]
forVar: [for import in [1, 2] { import }]
lineEnd: {
    if
    b: 1
}
lineEndNeg: {
    if
    -1
}
tryBlock: {
    try
    #D: 1
}
";
    let mut diags = VecDiagnosticSink::new();
    let (file, arena) = parse_file(FileId::new(0), src, &mut diags);
    assert!(
        !diags.has_errors(),
        "unexpected errors: {:?}",
        diags.diagnostics()
    );
    assert!(arena.decl_list(file.decls).len() >= 25);
}

#[test]
fn parse_try_clauses_and_attr_comments_and_multiline_edge_cases() {
    let src = r###"
package edge

a?: int
l: [1]
b: {
    try for x in l {
        c: x
    }
    try if a? > 1 {
        d: 1
    }
    try let y = a? {
        e: y
    }
    try package = a? {
        v: package
    }
    for v in l try
    {
        g: v
    }
}
z: [
    for v in l try
    {c: v},
]
attrCmt: 1 @foo(x, // see f(
    y)
nextLineBody: {
    if true
    {
        k: 1
    }
}
interpNl: "x\(
    1 + 2
)y"
rawQuotes: {
    q1: #"""#
    q2: ##"""##
    q3: #'''#
}
"###;
    let mut diags = VecDiagnosticSink::new();
    let (file, arena) = parse_file(FileId::new(0), src, &mut diags);
    assert!(
        !diags.has_errors(),
        "unexpected errors: {:?}",
        diags.diagnostics()
    );
    assert_eq!(arena.decl_list(file.decls).len(), 8);
}

#[test]
fn complete_file_followed_by_unmatched_closing_brace_expects_eof() {
    let mut diagnostics = VecDiagnosticSink::new();
    parse_file(FileId::new(0), "a: 1\n}{\n", &mut diagnostics);

    let [diagnostic] = diagnostics.diagnostics() else {
        panic!("expected one diagnostic: {:?}", diagnostics.diagnostics());
    };
    assert_eq!(diagnostic.message, "expected 'EOF', found '}'");
    assert_eq!(diagnostic.span.start, 5);
}
