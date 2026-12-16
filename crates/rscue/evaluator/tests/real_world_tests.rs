//! Tests.
#![expect(
    clippy::print_stderr,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]
use std::path::Path;
use std::process::Command;

use rscue_evaluator::{CueEvaluator, EvalOptions};
use rscue_export::export_json;

fn go_cue_export_json(work_dir: &Path, target: &str) -> Result<serde_json::Value, String> {
    let output = Command::new("/go/bin/cue")
        .arg("export")
        .arg("--out")
        .arg("json")
        .arg(target)
        .current_dir(work_dir)
        .output()
        .map_err(|e| format!("failed to run /go/bin/cue: {e}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|e| format!("invalid json from /go/bin/cue: {e}"))
}

#[test]
fn real_world_tartan_types_valid_and_invalid_and_differential_oracle() {
    let tartan_dir =
        Path::new("/home/antigravity/fixtures/rawkode-academy/projects/tartan/cue/types");
    if !tartan_dir.exists() {
        return;
    }

    let has_go_cue = Path::new("/go/bin/cue").exists();
    let evaluator = CueEvaluator::new();
    let opts = EvalOptions::default();

    // 1. All valid cases must evaluate and export matching Go cue export --out json!
    let mut valid_count = 0usize;
    for entry in std::fs::read_dir(tartan_dir.join("testdata/valid")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("cue") {
            continue;
        }
        valid_count += 1;
        let rel = format!(
            "./testdata/valid/{}",
            path.file_name().unwrap().to_string_lossy()
        );
        let out = evaluator
            .eval_dir(tartan_dir, &[&rel], &opts)
            .unwrap_or_else(|e| panic!("tartan valid {rel} load/eval failed: {e}"));
        let rscue_json_str = export_json(&out.value)
            .unwrap_or_else(|e| panic!("tartan valid {rel} export_json failed: {e}"));
        let rscue_json: serde_json::Value = serde_json::from_str(&rscue_json_str).unwrap();
        if has_go_cue {
            let go_json = go_cue_export_json(tartan_dir, &rel)
                .unwrap_or_else(|e| panic!("go cue failed on {rel}: {e}"));
            assert_eq!(
                rscue_json, go_json,
                "JSON mismatch for tartan valid case {rel}"
            );
        }
    }
    assert_eq!(valid_count, 13, "expected 13 tartan valid cases");

    // 2. All 52 invalid cases must fail evaluation / export!
    let mut invalid_count = 0usize;
    for entry in std::fs::read_dir(tartan_dir.join("testdata/invalid")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("cue") {
            continue;
        }
        invalid_count += 1;
        let rel = format!(
            "./testdata/invalid/{}",
            path.file_name().unwrap().to_string_lossy()
        );
        let res = evaluator.eval_dir(tartan_dir, &[&rel], &opts);
        let rejected = match res {
            Err(_) => true,
            Ok(out) => out.has_errors() || export_json(&out.value).is_err(),
        };
        assert!(
            rejected,
            "tartan invalid case {rel} should have been rejected"
        );
    }
    assert_eq!(invalid_count, 52, "expected 52 tartan invalid cases");
}

#[test]
fn real_world_rawkode_academy_and_intar_dev_differential() {
    let has_go_cue = Path::new("/go/bin/cue").exists();
    let rawkode_root = Path::new("/home/antigravity/fixtures/rawkode-academy");
    if rawkode_root.exists() {
        let evaluator = CueEvaluator::new();
        let opts = EvalOptions::default();

        for target in [
            ".",
            "./projects/dern",
            "./projects/sough",
            "./projects/tartan",
            "./projects/rawkode.academy/api",
            "./projects/rawkode.academy/codegen",
            "./projects/rawkode.academy/content",
            "./projects/rawkode.academy/identity",
            "./projects/rawkode.academy/website",
        ] {
            let out = evaluator
                .eval_dir(rawkode_root, &[target], &opts)
                .unwrap_or_else(|e| panic!("rawkode-academy {target} eval failed: {e}"));
            let rscue_json_str = export_json(&out.value)
                .unwrap_or_else(|e| panic!("rawkode-academy {target} export_json failed: {e}"));
            let rscue_json: serde_json::Value = serde_json::from_str(&rscue_json_str).unwrap();
            if has_go_cue {
                let go_json = go_cue_export_json(rawkode_root, target)
                    .unwrap_or_else(|e| panic!("go cue failed on {target}: {e}"));
                if rscue_json != go_json {
                    print_json_diff("", &rscue_json, &go_json);
                }
                assert_eq!(
                    rscue_json, go_json,
                    "JSON mismatch for rawkode-academy target {target}"
                );
            }
        }

        // `./infrastructure/bootstrap` imports dynamically generated Terraform provider schemas
        // (`registry.terraform.io/...`) that are not present in `cue.mod`; both Rscue and Go `cue`
        // must fail loading it with a missing-module error.
        let bootstrap_rscue =
            evaluator.eval_dir(rawkode_root, &["./infrastructure/bootstrap"], &opts);
        assert!(bootstrap_rscue.is_err());
        if has_go_cue {
            let bootstrap_go = go_cue_export_json(rawkode_root, "./infrastructure/bootstrap");
            assert!(bootstrap_go.is_err());
        }
    }

    let intar_root = Path::new("/home/antigravity/fixtures/intar-dev");
    if intar_root.exists() {
        let evaluator = CueEvaluator::new();
        let out = evaluator
            .eval_dir(intar_root, &["."], &EvalOptions::default())
            .expect("intar-dev eval failed");
        let rscue_json_str = export_json(&out.value).expect("intar-dev export_json failed");
        let rscue_json: serde_json::Value = serde_json::from_str(&rscue_json_str).unwrap();
        if has_go_cue {
            let go_json = go_cue_export_json(intar_root, ".").expect("go cue intar-dev failed");
            if rscue_json != go_json {
                print_json_diff("", &rscue_json, &go_json);
            }
            assert_eq!(rscue_json, go_json, "JSON mismatch for intar-dev");
        }
    }
}

fn print_json_diff(path: &str, lhs: &serde_json::Value, rhs: &serde_json::Value) {
    if lhs == rhs {
        return;
    }
    match (lhs, rhs) {
        (serde_json::Value::Object(a), serde_json::Value::Object(b)) => {
            for (k, va) in a {
                let p = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                if let Some(vb) = b.get(k) {
                    print_json_diff(&p, va, vb);
                } else {
                    eprintln!("DIFF EXTRA IN RSCUE at {p}: {va}");
                }
            }
            for (k, vb) in b {
                if !a.contains_key(k) {
                    let p = if path.is_empty() {
                        k.clone()
                    } else {
                        format!("{path}.{k}")
                    };
                    eprintln!("DIFF MISSING IN RSCUE at {p}: {vb}");
                }
            }
        }
        (serde_json::Value::Array(a), serde_json::Value::Array(b)) if a.len() == b.len() => {
            let pairs = a.iter().zip(b.iter()).enumerate();
            for (i, (va, vb)) in pairs {
                print_json_diff(&format!("{path}[{i}]"), va, vb);
            }
        }
        _ => {
            eprintln!("DIFF VALUE at {path}: rscue={lhs} vs cue={rhs}");
        }
    }
}

#[test]
fn real_world_cuenv_schema_compat_accept_and_reject() {
    let compat_root = Path::new("/home/antigravity/fixtures/cuenv/tests/schema-compat/testdata");
    if !compat_root.exists() {
        return;
    }
    let has_go_cue = Path::new("/go/bin/cue").exists();
    let cuenv_root = Path::new("/home/antigravity/fixtures/cuenv");
    let evaluator = CueEvaluator::new();
    let opts = EvalOptions::default();

    let mut accepted = 0usize;
    for entry in std::fs::read_dir(compat_root.join("accept")).unwrap() {
        let path = entry.unwrap().path();
        if !path.is_dir() {
            continue;
        }
        let target = format!(
            "./tests/schema-compat/testdata/accept/{}",
            path.file_name().unwrap().to_string_lossy()
        );
        let out = evaluator
            .eval_dir(cuenv_root, &[&target], &opts)
            .unwrap_or_else(|e| panic!("cuenv accept {target} eval failed: {e}"));
        let rscue_json_str = export_json(&out.value)
            .unwrap_or_else(|e| panic!("cuenv accept {target} export_json failed: {e}"));
        let rscue_json: serde_json::Value = serde_json::from_str(&rscue_json_str).unwrap();
        if has_go_cue {
            let go_json = go_cue_export_json(cuenv_root, &target)
                .unwrap_or_else(|e| panic!("go cue failed on accept {target}: {e}"));
            assert_eq!(
                rscue_json, go_json,
                "JSON mismatch for cuenv accept {target}"
            );
        }
        accepted += 1;
    }
    assert!(accepted >= 10, "expected >= 10 cuenv accept cases");

    let mut rejected_count = 0usize;
    for entry in std::fs::read_dir(compat_root.join("reject")).unwrap() {
        let path = entry.unwrap().path();
        if !path.is_dir() {
            continue;
        }
        let target = format!(
            "./tests/schema-compat/testdata/reject/{}",
            path.file_name().unwrap().to_string_lossy()
        );
        let res = evaluator.eval_dir(cuenv_root, &[&target], &opts);
        let rejected = match res {
            Err(_) => true,
            Ok(out) => out.has_errors() || export_json(&out.value).is_err(),
        };
        assert!(
            rejected,
            "cuenv reject case {target} should have been rejected"
        );
        rejected_count += 1;
    }
    assert!(rejected_count >= 30, "expected >= 30 cuenv reject cases");
}
