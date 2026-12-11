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
    ] {
        let fixture = fixtures.join(name);
        let expected = export_result(Path::new(&oracle), &fixture);
        assert_eq!(export_result(rscue, &fixture), expected, "{name}");
    }
}
