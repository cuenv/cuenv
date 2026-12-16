//! Tests.
#![expect(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]
use std::path::{Path, PathBuf};
use std::process::Command;

fn rscue_bin() -> &'static str {
    env!("CARGO_BIN_EXE_rscue")
}

struct FixtureDir(tempfile::TempDir);

impl FixtureDir {
    fn new(prefix: &str) -> Self {
        let dir = tempfile::Builder::new()
            .prefix(&format!("rscue-cli-{prefix}-"))
            .tempdir()
            .unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        self.0.path()
    }

    fn write(&self, rel: &str, contents: &str) -> PathBuf {
        let full = self.path().join(rel);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&full, contents).unwrap();
        full
    }
}

fn run_rscue(work_dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new(rscue_bin())
        .args(args)
        .current_dir(work_dir)
        .output()
        .expect("failed to execute rscue binary")
}

fn run_go_cue(work_dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new("/go/bin/cue")
        .args(args)
        .current_dir(work_dir)
        .output()
        .expect("failed to execute /go/bin/cue")
}

#[test]
fn e2e_version_command() {
    let dir = FixtureDir::new("version");
    let out = run_rscue(dir.path(), &["version"]);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains(concat!("rscue version ", env!("CARGO_PKG_VERSION"))),
        "stdout: {stdout}"
    );
    assert!(
        stdout.contains("CUE language version v0.18.0"),
        "stdout: {stdout}"
    );
    assert!(stdout.contains("Rust version"), "stdout: {stdout}");
    assert!(stdout.contains("TARGET"), "stdout: {stdout}");
}

#[test]
fn e2e_eval_flags_formats_multiroot_tags_and_outfile() {
    let dir = FixtureDir::new("eval");
    dir.write(
        "main.cue",
        r#"package app
a: 1 @tag(custom)
b: "hello"
env: string @tag(env)
os: string @tag(os, var=os)
flagTag: bool | *false @tag(enable, type=bool)
opt?: string
_hidden: 99
#Def: {
    x: string
}
inc: int
"#,
    );
    dir.write("main_test.cue", "package app\nfromTest: true\n");
    dir.write("main_tool.cue", "package app\nfromTool: true\n");
    dir.write("multi_pkg/p1.cue", "package p1\nx: 10\n");
    dir.write("multi_pkg/p2.cue", "package alt\ny: 20\n");
    dir.write("tree/one/a.cue", "package one\nv: 1\n");
    dir.write("tree/two/b.cue", "package two\nv: 2\n");

    // 1. Default `.` with `-t` and `-T`
    let out = run_rscue(
        dir.path(),
        &["eval", "-t", "env=prod", "-t", "enable", "-T"],
    );
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("env: \"prod\""), "stdout: {s}");
    assert!(
        s.contains(&format!("os: \"{}\"", std::env::consts::OS)),
        "stdout: {s}"
    );
    assert!(s.contains("flagTag: true"), "stdout: {s}");
    assert!(s.contains("#Def:"), "stdout: {s}");
    assert!(s.contains("inc: int"), "stdout: {s}");
    assert!(!s.contains("_hidden:"), "stdout: {s}");
    assert!(!s.contains("opt?:"), "stdout: {s}");
    assert!(!s.contains("@tag"), "stdout: {s}");
    assert!(!s.contains("fromTest"), "stdout: {s}");
    assert!(!s.contains("fromTool"), "stdout: {s}");

    // 2. `-a`, `-A`, `-H`, `-O`, `--tests`, `--tools`
    let out_all = run_rscue(
        dir.path(),
        &[
            "eval", "-t", "env=dev", "-T", "-a", "-A", "--tests", "--tools",
        ],
    );
    assert!(
        out_all.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_all.stderr)
    );
    let sa = String::from_utf8_lossy(&out_all.stdout);
    assert!(sa.contains("_hidden: 99"), "stdout: {sa}");
    assert!(sa.contains("opt?:"), "stdout: {sa}");
    assert!(sa.contains("@tag(custom)"), "stdout: {sa}");
    assert!(sa.contains("fromTest: true"), "stdout: {sa}");
    assert!(sa.contains("fromTool: true"), "stdout: {sa}");

    let out_ho = run_rscue(dir.path(), &["eval", "-t", "env=dev", "-T", "-H", "-O"]);
    assert!(out_ho.status.success());
    let sho = String::from_utf8_lossy(&out_ho.stdout);
    assert!(sho.contains("_hidden: 99"));
    assert!(sho.contains("opt?:"));

    // 3. `-c` fails on `inc: int`, succeeds with `-e b`
    let out_c_fail = run_rscue(dir.path(), &["eval", "-t", "env=dev", "-T", "-c"]);
    assert!(!out_c_fail.status.success());
    assert_eq!(out_c_fail.stdout, [] as [u8; 0]);
    assert_ne!(out_c_fail.stderr, [] as [u8; 0]);

    let out_expr_c = run_rscue(
        dir.path(),
        &["eval", "-t", "env=dev", "-T", "-c", "-e", "a", "-e", "b"],
    );
    assert!(
        out_expr_c.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_expr_c.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out_expr_c.stdout),
        "// a\n1\n// b\n\"hello\"\n"
    );

    // 4. `--out json`, `--out yaml`, `--out text`, `-o <file>`, `-o -`
    let out_text = run_rscue(
        dir.path(),
        &["eval", "-t", "env=dev", "-T", "-e", "b", "--out", "text"],
    );
    assert!(out_text.status.success());
    assert_eq!(String::from_utf8_lossy(&out_text.stdout), "hello\n");

    let out_file = run_rscue(
        dir.path(),
        &[
            "eval",
            "-t",
            "env=dev",
            "-T",
            "-e",
            "env",
            "--out",
            "json",
            "-o",
            "result.json",
        ],
    );
    assert!(out_file.status.success());
    assert_eq!(out_file.stdout, [] as [u8; 0]);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("result.json")).unwrap(),
        "\"dev\"\n"
    );

    let out_dash = run_rscue(
        dir.path(),
        &[
            "eval", "-t", "env=dev", "-T", "-e", "a", "--out", "yaml", "-o", "-",
        ],
    );
    assert!(out_dash.status.success());
    assert_eq!(String::from_utf8_lossy(&out_dash.stdout), "1\n");

    // 5. `:pkg` qualifier and `-p` package output header
    let out_qual = run_rscue(dir.path(), &["eval", "./multi_pkg:alt", "-p", "custom"]);
    assert!(
        out_qual.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_qual.stderr)
    );
    let sq = String::from_utf8_lossy(&out_qual.stdout);
    assert!(sq.starts_with("package custom\n\n"), "stdout: {sq}");
    assert!(sq.contains("y: 20"), "stdout: {sq}");

    // 6. `./...` multi-root output
    let out_tree = run_rscue(dir.path(), &["eval", "./tree/..."]);
    assert!(
        out_tree.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_tree.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out_tree.stdout),
        "v: 1\n// ---\nv: 2\n"
    );

    let out_tree_yaml = run_rscue(dir.path(), &["eval", "./tree/...", "--out", "yaml"]);
    assert!(out_tree_yaml.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out_tree_yaml.stdout),
        "v: 1\n---\nv: 2\n"
    );

    // 7. Rich diagnostic with line/col snippet and `-E` all-errors
    dir.write("bad.cue", "x: 1 & 2\ny: \"a\" & \"b\"\n");
    let out_bad = run_rscue(dir.path(), &["eval", "-E", "bad.cue"]);
    assert!(!out_bad.status.success());
    assert_eq!(out_bad.stdout, [] as [u8; 0]);
    let err_s = String::from_utf8_lossy(&out_bad.stderr);
    assert!(err_s.contains("bad.cue:"), "stderr: {err_s}");
    assert!(err_s.contains("conflicting"), "stderr: {err_s}");

    // 8. `-e` emits empty stderr with no spurious `__` diagnostics, while real user `__` errors surface
    let out_clean_e = run_rscue(dir.path(), &["eval", "-t", "env=dev", "-T", "-e", "a"]);
    assert!(out_clean_e.status.success());
    assert!(
        out_clean_e.stderr.is_empty(),
        "unexpected stderr on -e: {}",
        String::from_utf8_lossy(&out_clean_e.stderr)
    );

    dir.write("reserved.cue", "__user_bad: 1\n");
    let out_reserved_file = run_rscue(dir.path(), &["eval", "reserved.cue"]);
    assert!(!out_reserved_file.status.success());
    let res_err = String::from_utf8_lossy(&out_reserved_file.stderr);
    assert!(
        res_err.contains("identifiers starting with '__' are reserved"),
        "expected __ reserved error for file, got: {res_err}"
    );

    let out_reserved_expr = run_rscue(
        dir.path(),
        &["eval", "-t", "env=dev", "-T", "-e", "{ __user_bad: 1 }"],
    );
    assert!(!out_reserved_expr.status.success());
    let expr_err = String::from_utf8_lossy(&out_reserved_expr.stderr);
    assert!(
        expr_err.contains("identifiers starting with '__' are reserved"),
        "expected __ reserved error for -e, got: {expr_err}"
    );
}

#[test]
fn e2e_export_formats_escape_compact_and_data_inputs() {
    let dir = FixtureDir::new("export");
    dir.write(
        "cfg.cue",
        r#"package cfg
#User: {
    name: string
    age: int & >=0
}
greeting: "<b>hi & bye</b>"
num: 42
"#,
    );
    dir.write("user.json", r#"{"name": "Alice", "age": 30}"#);
    dir.write("users.yaml", "name: A\nage: 1\n---\nname: B\nage: 2\n");

    // Pretty 4-space default JSON
    let out_pretty = run_rscue(dir.path(), &["export", "cfg.cue"]);
    assert!(
        out_pretty.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_pretty.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out_pretty.stdout),
        "{\n    \"greeting\": \"<b>hi & bye</b>\",\n    \"num\": 42\n}\n"
    );

    // `--compact` and `--escape`
    let out_cmp = run_rscue(dir.path(), &["export", "--compact", "--escape", "cfg.cue"]);
    assert!(out_cmp.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out_cmp.stdout),
        "{\"greeting\":\"\\u003cb\\u003ehi \\u0026 bye\\u003c/b\\u003e\",\"num\":42}\n"
    );

    // `--out yaml`, `--out cue`, `--out text`
    let out_yaml = run_rscue(
        dir.path(),
        &["export", "--out", "yaml", "-e", "num", "cfg.cue"],
    );
    assert!(out_yaml.status.success());
    assert_eq!(String::from_utf8_lossy(&out_yaml.stdout), "42\n");

    let out_cue = run_rscue(dir.path(), &["export", "--out", "cue", "cfg.cue"]);
    assert!(out_cue.status.success());
    assert!(!String::from_utf8_lossy(&out_cue.stdout).contains("#User"));

    let out_text = run_rscue(
        dir.path(),
        &["export", "--out", "text", "-e", "greeting", "cfg.cue"],
    );
    assert!(out_text.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out_text.stdout),
        "<b>hi & bye</b>\n"
    );

    // `-d #User` with JSON & multi-doc YAML
    let out_schema = run_rscue(
        dir.path(),
        &["export", "-d", "#User", "cfg.cue", "user.json"],
    );
    assert!(
        out_schema.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_schema.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&out_schema.stdout).unwrap();
    assert_eq!(v, serde_json::json!({"name": "Alice", "age": 30}));

    let out_yaml_docs = run_rscue(
        dir.path(),
        &[
            "export",
            "-d",
            "#User",
            "--out",
            "yaml",
            "cfg.cue",
            "users.yaml",
        ],
    );
    assert!(
        out_yaml_docs.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_yaml_docs.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out_yaml_docs.stdout),
        "name: A\nage: 1\n---\nname: B\nage: 2\n"
    );
}

#[test]
fn e2e_vet_valid_invalid_and_mixed_json_yaml() {
    let dir = FixtureDir::new("vet");
    dir.write(
        "schema.cue",
        r"name: string
port: int & >=1 & <=65535
",
    );
    dir.write("ok1.json", r#"{"name": "api", "port": 8080}"#);
    dir.write("ok2.json", r#"{"name": "web", "port": 443}"#);
    dir.write("bad.json", r#"{"name": "bad", "port": 99999}"#);
    dir.write(
        "multi.yaml",
        "name: svc1\nport: 80\n---\nname: svc2\nport: 443\n",
    );
    dir.write(
        "defs.cue",
        "#Cfg: {\n    name: string\n    port: int & >=1\n}\n",
    );
    dir.write("inc.cue", "x: string\n");

    // Incomplete CUE: default `vet` fails, `-c` shows diagnostic and fails, `-c=false` passes
    let v_def = run_rscue(dir.path(), &["vet", "inc.cue"]);
    assert!(!v_def.status.success());
    assert!(String::from_utf8_lossy(&v_def.stderr).contains("incomplete"));

    let v_c = run_rscue(dir.path(), &["vet", "-c", "inc.cue"]);
    assert!(!v_c.status.success());
    assert!(String::from_utf8_lossy(&v_c.stderr).contains("x: incomplete value string"));

    let v_cf = run_rscue(dir.path(), &["vet", "-c=false", "inc.cue"]);
    assert!(v_cf.status.success());
    assert_eq!(v_cf.stdout, [] as [u8; 0]);
    assert_eq!(v_cf.stderr, [] as [u8; 0]);

    // Multiple JSON files validated independently against schema.cue
    let v_ok = run_rscue(dir.path(), &["vet", "schema.cue", "ok1.json", "ok2.json"]);
    assert!(
        v_ok.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&v_ok.stderr)
    );

    let v_multi = run_rscue(dir.path(), &["vet", "schema.cue", "multi.yaml"]);
    assert!(
        v_multi.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&v_multi.stderr)
    );

    let v_bad = run_rscue(dir.path(), &["vet", "schema.cue", "bad.json"]);
    assert!(!v_bad.status.success());
    assert_ne!(v_bad.stderr, [] as [u8; 0]);

    // `-d #Cfg` against defs.cue
    let v_def_ok = run_rscue(dir.path(), &["vet", "-d", "#Cfg", "defs.cue", "ok1.json"]);
    assert!(
        v_def_ok.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&v_def_ok.stderr)
    );

    let v_def_bad = run_rscue(dir.path(), &["vet", "-d", "#Cfg", "defs.cue", "bad.json"]);
    assert!(v_def_bad.status.success()); // 99999 >= 1 passes #Cfg
    dir.write("neg.json", r#"{"name": "neg", "port": 0}"#);
    let v_def_neg = run_rscue(dir.path(), &["vet", "-d", "#Cfg", "defs.cue", "neg.json"]);
    assert!(!v_def_neg.status.success());

    // Data without schema fails
    let v_no_schema = run_rscue(dir.path(), &["vet", "ok1.json"]);
    assert!(!v_no_schema.status.success());
}

#[test]
fn e2e_differential_rawkode_academy_and_intar_dev_and_tartan_vet() {
    let has_go_cue = Path::new("/go/bin/cue").exists();
    let rawkode = Path::new("/home/antigravity/fixtures/rawkode-academy");
    if rawkode.exists() {
        for (rscue_target, go_target) in [
            (".", "."),
            ("./projects/rawkode.academy", "./projects/rawkode.academy/"),
            (
                "./projects/rawkode.academy/website",
                "./projects/rawkode.academy/website",
            ),
            (
                "./projects/rawkode.academy/api",
                "./projects/rawkode.academy/api",
            ),
            (
                "./projects/rawkode.academy/content",
                "./projects/rawkode.academy/content",
            ),
            (
                "./projects/rawkode.academy/identity",
                "./projects/rawkode.academy/identity",
            ),
            ("./projects/dern", "./projects/dern"),
            ("./projects/sough", "./projects/sough"),
            ("./projects/tartan", "./projects/tartan"),
        ] {
            let r_out = run_rscue(rawkode, &["export", rscue_target]);
            assert!(
                r_out.status.success(),
                "rscue export {rscue_target} failed: {}",
                String::from_utf8_lossy(&r_out.stderr)
            );
            let r_json: serde_json::Value = serde_json::from_slice(&r_out.stdout)
                .unwrap_or_else(|e| panic!("invalid JSON from rscue on {rscue_target}: {e}"));
            if has_go_cue {
                let g_out = run_go_cue(rawkode, &["export", "--out", "json", go_target]);
                assert!(
                    g_out.status.success(),
                    "/go/bin/cue export {go_target} failed: {}",
                    String::from_utf8_lossy(&g_out.stderr)
                );
                let g_json: serde_json::Value = serde_json::from_slice(&g_out.stdout)
                    .unwrap_or_else(|e| panic!("invalid JSON from go cue on {go_target}: {e}"));
                assert_eq!(
                    r_json, g_json,
                    "JSON mismatch for rawkode-academy {rscue_target}"
                );
            }

            // `rscue eval --out json` and `rscue vet` must also succeed on concrete packages
            let r_eval = run_rscue(rawkode, &["eval", "--out", "json", rscue_target]);
            assert!(r_eval.status.success(), "rscue eval {rscue_target} failed");
            let r_vet = run_rscue(rawkode, &["vet", rscue_target]);
            assert!(
                r_vet.status.success(),
                "rscue vet {rscue_target} failed: {}",
                String::from_utf8_lossy(&r_vet.stderr)
            );
        }
    }

    let intar = Path::new("/home/antigravity/fixtures/intar-dev");
    if intar.exists() {
        let r_out = run_rscue(intar, &["export", "."]);
        assert!(
            r_out.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&r_out.stderr)
        );
        let r_json: serde_json::Value = serde_json::from_slice(&r_out.stdout).unwrap();
        if has_go_cue {
            let g_out = run_go_cue(intar, &["export", "--out", "json", "."]);
            assert!(g_out.status.success());
            let g_json: serde_json::Value = serde_json::from_slice(&g_out.stdout).unwrap();
            assert_eq!(r_json, g_json, "JSON mismatch for intar-dev");
        }

        assert!(run_rscue(intar, &["vet", "."]).status.success());
        assert!(run_rscue(intar, &["eval", "./ci"]).status.success());
        assert!(
            run_rscue(intar, &["vet", "-c=false", "./ci"])
                .status
                .success()
        );
    }

    let tartan_types =
        Path::new("/home/antigravity/fixtures/rawkode-academy/projects/tartan/cue/types");
    if tartan_types.exists() {
        let mut valid_count = 0usize;
        for entry in std::fs::read_dir(tartan_types.join("testdata/valid")).unwrap() {
            let p = entry.unwrap().path();
            if p.extension().and_then(|e| e.to_str()) != Some("cue") {
                continue;
            }
            valid_count += 1;
            let rel = format!(
                "./testdata/valid/{}",
                p.file_name().unwrap().to_string_lossy()
            );
            let vet = run_rscue(tartan_types, &["vet", &rel]);
            assert!(
                vet.status.success(),
                "tartan valid vet failed on {rel}: {}",
                String::from_utf8_lossy(&vet.stderr)
            );
        }
        assert_eq!(valid_count, 13);

        let mut invalid_count = 0usize;
        for entry in std::fs::read_dir(tartan_types.join("testdata/invalid")).unwrap() {
            let p = entry.unwrap().path();
            if p.extension().and_then(|e| e.to_str()) != Some("cue") {
                continue;
            }
            invalid_count += 1;
            let rel = format!(
                "./testdata/invalid/{}",
                p.file_name().unwrap().to_string_lossy()
            );
            let vet = run_rscue(tartan_types, &["vet", "-c", &rel]);
            assert!(
                !vet.status.success(),
                "tartan invalid case {rel} unexpectedly passed rscue vet -c"
            );
            assert!(
                !vet.stderr.is_empty(),
                "tartan invalid case {rel} exited non-zero but produced empty stderr"
            );
        }
        assert_eq!(invalid_count, 52);
    }
}

#[test]
fn eval_and_export_render_multiple_expressions_as_a_batch() {
    let dir = FixtureDir::new("batch-render");
    dir.write("main.cue", "a: {x: \"<&>\"}\nb: {x: 2}\nbad: string\n");
    for (flags, expected) in [
        (&["eval"][..], "// a\nx: \"<&>\"\n// b\nx: 2\n"),
        (&["export", "--out", "cue"], "x: \"<&>\"\n// ---\nx: 2\n"),
        (&["eval", "--out", "yaml"], "x: <&>\n---\nx: 2\n"),
        (
            &["export", "--compact", "--escape"],
            "{\"x\":\"\\u003c\\u0026\\u003e\"}\n{\"x\":2}\n",
        ),
    ] {
        let mut args = flags.to_vec();
        args.extend(["-e", "a", "-e", "b", "main.cue"]);
        let output = run_rscue(dir.path(), &args);
        assert!(output.status.success(), "{:?}", output.stderr);
        assert_eq!(output.stdout, expected.as_bytes());
        assert_eq!(output.stderr, [] as [u8; 0]);
    }

    dir.write("output.json", "existing\n");
    dir.write("text.cue", "ok: \"first\"\nwrong: 1\n");
    for (args, error) in [
        (
            &["-e", "a", "-e", "bad", "main.cue"][..],
            "error: incomplete value string\n",
        ),
        (
            &["--out", "text", "-e", "ok", "-e", "wrong", "text.cue"],
            "error: cannot export Int as text (expected concrete string)\n",
        ),
    ] {
        let mut command = vec!["export", "-o", "output.json"];
        command.extend_from_slice(args);
        let output = run_rscue(dir.path(), &command);
        assert!(!output.status.success());
        assert_eq!(output.stdout, [] as [u8; 0]);
        assert_eq!(output.stderr, error.as_bytes());
        assert_eq!(
            std::fs::read(dir.path().join("output.json")).unwrap(),
            b"existing\n"
        );
    }
}

#[test]
fn data_files_require_a_single_package_root() {
    let dir = FixtureDir::new("mixed-roots");
    dir.write("tree/a/a.cue", "package a\nx: int\n#Row: {x: int}\n");
    dir.write("tree/b/b.cue", "package b\nx: string\n#Row: {x: string}\n");
    dir.write("row.json", r#"{"x":1}"#);
    for cmd in ["vet", "eval", "export"] {
        for schema in [vec![], vec!["-d", "#Row"]] {
            let mut args = vec![cmd, "./tree/...", "row.json"];
            args.extend(schema);
            let result = run_rscue(dir.path(), &args);
            assert!(!result.status.success(), "{args:?}");
            assert!(String::from_utf8_lossy(&result.stderr).contains("multiple packages"));
        }
    }
    assert!(
        run_rscue(dir.path(), &["vet", "./tree/a", "row.json"])
            .status
            .success()
    );
    assert!(
        run_rscue(dir.path(), &["vet", "-c=false", "./tree/..."])
            .status
            .success()
    );
}

#[test]
fn yaml_document_markers_round_trip_as_strings() {
    use rscue_core::{MaterializedValue, ValueView};
    use rscue_export::{Exporter, YamlExporter};
    use rscue_stdlib::yaml::{marshal_yaml, unmarshal_yaml};

    for s in ["---", "...", "--- hello", "... end", "---flag", "...suffix"] {
        let value = MaterializedValue::string(s);
        for yaml in [
            YamlExporter::default().export_to_string(&value).unwrap(),
            marshal_yaml(&value).unwrap(),
        ] {
            let parsed = unmarshal_yaml(yaml.as_bytes()).unwrap();
            assert_eq!(parsed.as_str(), Some(s), "{yaml:?}");
            if s.ends_with("flag") || s.ends_with("suffix") {
                assert_eq!(yaml.trim_end(), s);
            }
        }
    }
}

#[test]
fn vet_collects_errors_across_independent_rows() {
    let dir = FixtureDir::new("row-errors");
    dir.write("schema.cue", "x: int\n#Row: {x: int}\n");
    dir.write("rows.jsonl", "{\"x\":\"bad\"}\n{\"x\":2}\n{\"x\":false}\n");
    for schema in [&[][..], &["-d", "#Row"][..]] {
        let mut args = vec!["vet", "-E", "schema.cue", "rows.jsonl"];
        args.extend(schema);
        let output = run_rscue(dir.path(), &args);
        let errors = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success());
        assert_eq!(errors.matches("conflicting values").count(), 2, "{errors}");
        assert!(
            errors.contains("string") && errors.contains("bool"),
            "{errors}"
        );
    }
}

#[test]
fn match_n_preserves_values_and_counts_every_schema() {
    let dir = FixtureDir::new("match-n");
    dir.write(
        "main.cue",
        include_str!("testdata/differential/match_n.cue"),
    );
    let out = run_rscue(dir.path(), &["export", "main.cue"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap(),
        serde_json::json!({"result": {
            "ports": [8080, "http"], "choice": {"http": 80}, "overlap": 42,
            "flag": true, "negative": -1, "nested": ["x"], "untouched": {}
        }})
    );

    for (expr, matches) in [
        ("matchN(1, [int, string]) & true", 0),
        ("1 & matchN(1, [int, number])", 2),
        ("matchN(1, [int, int]) & 3", 2),
        ("matchN(1, [{x!: int}]) & {}", 0),
        ("matchN(1, [{x: {y: int}}]) & {x: {y: false}}", 0),
        ("matchN(1, [[int]]) & [false]", 0),
        ("matchN(0, [>0]) & 1", 1),
        ("bool & matchN(1, [true]) & false", 0),
    ] {
        dir.write("main.cue", &format!("value: {expr}"));
        let out = run_rscue(dir.path(), &["export", "main.cue"]);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{expr}");
        assert!(err.contains(&format!("{matches} matched")), "{expr}: {err}");
    }
}

#[test]
fn match_n_retains_unapplied_arguments_and_checks_arity() {
    let dir = FixtureDir::new("match-n");
    dir.write("main.cue", "v: matchN(1, [int, string])");
    let out = run_rscue(dir.path(), &["eval", "main.cue"]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("matchN(1, [int, string])"));
    for expr in [
        "matchN()",
        "matchN(1)",
        "matchN(1, 2)",
        "matchN(1, 1, [int])",
    ] {
        dir.write("main.cue", &format!("v: {expr} & 1"));
        let out = run_rscue(dir.path(), &["export", "main.cue"]);
        assert!(!out.status.success(), "{expr}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("matchN"));
    }
}

#[test]
fn recursive_match_n_checks_each_subject_once() {
    let dir = FixtureDir::new("recursive-match-n");
    dir.write("main.cue", "#A: matchN(1, [#A, int])\na: #A & 1");
    let out = run_rscue(dir.path(), &["export", "main.cue"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("2 matched"));
}

#[test]
fn e2e_export_points_at_the_required_field_that_is_not_present() {
    let dir = FixtureDir::new("required");
    let file = dir.write("a.cue", "package a\n\n#S: {name!: string}\nx: #S & {}\n");
    let out = run_rscue(dir.path(), &["export", file.to_str().unwrap()]);
    let stderr = String::from_utf8_lossy(&out.stderr);

    assert!(!out.status.success(), "{stderr}");
    assert!(
        stderr.contains("x.name: field is required but not present"),
        "{stderr}"
    );
    assert!(stderr.contains("a.cue:3:6"), "{stderr}");
}
