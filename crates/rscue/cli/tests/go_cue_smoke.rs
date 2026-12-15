//! Tests.
#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]
use std::path::Path;
use std::process::Command;

use serde_json::Value;

fn export_result(program: &Path, fixture: &Path) -> Value {
    let output = Command::new(program)
        .arg("export")
        .arg(fixture)
        .args(["-e", "result", "--out", "json"])
        .output()
        .unwrap_or_else(|err| panic!("could not run {}: {err}", program.display()));
    assert!(
        output.status.success(),
        "{} failed for {}: {}",
        program.display(),
        fixture.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("export must produce JSON")
}

#[test]
#[ignore = "requires the pinned Go CUE executable; run explicitly in differential CI"]
fn go_cue_differential_smoke() {
    let oracle =
        std::env::var_os("GO_CUE_BIN").expect("set GO_CUE_BIN to the pinned Go CUE binary");
    let rscue = Path::new(env!("CARGO_BIN_EXE_rscue"));
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/differential");

    for name in [
        "required_dynamic.cue",
        "html_entities.cue",
        "closed_definitions.cue",
        "match_n.cue",
    ] {
        let fixture = fixtures.join(name);
        let expected = export_result(Path::new(&oracle), &fixture);
        assert_eq!(export_result(rscue, &fixture), expected, "{name}");
    }
}

#[test]
#[ignore = "requires the pinned Go CUE executable; run explicitly in differential CI"]
fn go_cue_batch_validation() {
    let oracle =
        std::env::var_os("GO_CUE_BIN").expect("set GO_CUE_BIN to the pinned Go CUE binary");
    let rscue = Path::new(env!("CARGO_BIN_EXE_rscue"));
    let tmp = tempfile::tempdir().unwrap();
    for (name, ty) in [("a", "int"), ("b", "string")] {
        let dir = tmp.path().join(name);
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(
            dir.join("schema.cue"),
            format!("package {name}\nx: {ty}\n#Row: {{x: {ty}}}\n"),
        )
        .unwrap();
    }
    std::fs::write(tmp.path().join("ok.jsonl"), "{\"x\":1}\n{\"x\":2}\n").unwrap();
    std::fs::write(tmp.path().join("bad.yaml"), "x: wrong\n---\nx: 2\n").unwrap();
    for (target, file, expected) in [
        ("./a", "ok.jsonl", true),
        ("./a", "bad.yaml", false),
        ("./...", "ok.jsonl", false),
    ] {
        for schema in [&[][..], &["-d", "#Row"][..]] {
            for program in [Path::new(&oracle), rscue] {
                let out = Command::new(program)
                    .current_dir(tmp.path())
                    .arg("vet")
                    .args(schema)
                    .args([target, file])
                    .output()
                    .unwrap();
                assert_eq!(
                    out.status.success(),
                    expected,
                    "{program:?} {schema:?} {target} {file}: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
            }
        }
    }
}
