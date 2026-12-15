//! Number literals outside the decimal exponent range are errors on their field, as in
//! cue v0.18.0 (cue/testdata/compile/numlit.txtar); expected messages captured from cue.
#![expect(
    clippy::unwrap_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn rscue(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rscue"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn out_of_range_exponents_are_field_errors() {
    let cases = [
        ("1e100001", "1e100001"),
        ("1e-100020", "1e-100020"),
        ("123e99999", "123e99999"),
        ("9e200000 + 1", "9e200000"),
        ("1e2147483648", "1e2147483648"),
        ("1.5e-100000", "1.5e-100000"),
        ("-1e100001", "1e100001"),
        ("0.1e100001", "0.1e100001"),
        ("0e2147483648", "0e2147483648"),
    ];
    let dir = tempfile::tempdir().unwrap();
    for (expr, literal) in cases {
        fs::write(dir.path().join("x.cue"), format!("x: {expr}\ny: 2\n")).unwrap();
        let message = format!(
            "x: error converting number to decimal: exponent out of range in number \"{literal}\""
        );
        for command in ["export", "eval", "vet"] {
            let output = rscue(dir.path(), &[command, "x.cue"]);
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert_eq!(output.status.code(), Some(1), "{command} {expr}: {stderr}");
            assert!(stderr.contains(&message), "{command} {expr}: {stderr}");
        }
    }
}

#[test]
fn exponents_at_the_limits_are_accepted() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("x.cue"),
        "maxExp: 1e100000\nminExp: 1e-100000\nzeroExp: 0e100001\nzeroI32Exp: 0e-2147483648\nfracExp: 0.1e-99999\nadjMax: 99.9e99999\n",
    )
    .unwrap();

    let output = rscue(dir.path(), &["export", "x.cue"]);

    assert!(output.status.success(), "{output:?}");
}
