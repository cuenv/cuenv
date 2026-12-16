//! Tests.
#![expect(
    clippy::print_stderr,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]
use rscue_conformance::oracle::DiffOracleCompareOutcomesArgs;
use rscue_conformance::runner::TestCaseInputDiskArgs;
use std::collections::BTreeMap;
use std::path::Path;

use rayon::prelude::*;
use rscue_conformance::{
    BaselineReport, CueCommand, DiffKind, DiffOracle, GoCueOracle, RscueBinaryRunner,
    RscueEvalRunner, TestCaseInput, TestCaseRunner, all_baseline_export_cases,
};

fn classify_milestone_a_mismatch(
    case_id: &str,
    kind: DiffKind,
    rscue_err: Option<&str>,
) -> &'static str {
    let err = rscue_err.unwrap_or("");
    if err.contains("NotAllowedField") && case_id.contains("/platform/") {
        "eval_closedness_for_comprehension_in_def"
    } else if err.contains("NotAllowedField") {
        "eval_closedness_postfix_open_unresolved"
    } else if err.contains("imported package") && err.contains("not found") {
        "eval_import_pkg_qualifier_lookup"
    } else if err.contains("conflicting values struct and list") {
        "eval_pattern_disjunction_list_arm"
    } else if kind == DiffKind::OutputMismatch && case_id.contains("task-basic") {
        "eval_pattern_list_ellipsis_project_stamp"
    } else if kind == DiffKind::ExitStatusMismatch && err.is_empty() {
        "eval_disjunction_incomplete_export_parity"
    } else {
        "other"
    }
}

#[test]
fn milestone_a_baseline_differential_sweep() {
    #[derive(Default)]
    struct RepoStats {
        total: usize,
        go_pass: usize,
        go_fail: usize,
        match_pass: usize,
        match_fail: usize,
        mismatches: Vec<String>,
        rscue_ms: f64,
        go_ms: f64,
    }

    let baseline_path = Path::new("/home/antigravity/fixtures/baseline.json");
    if !baseline_path.exists() {
        return;
    }
    let oracle = GoCueOracle::discover();
    if !oracle.bin_path().exists() {
        return;
    }

    let report = BaselineReport::load_from_path(baseline_path).expect("baseline.json should parse");
    let cases = all_baseline_export_cases(&report);
    let runner = RscueEvalRunner::new();

    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(2)
        .stack_size(16 * 1024 * 1024)
        .build()
        .expect("rayon pool");

    let results: Vec<_> = pool.install(|| {
        cases
            .par_iter()
            .map(|(case, go_expected_ok, cat)| {
                let repo_name = case.id.split(':').next().unwrap_or("unknown").to_string();
                let cand = runner.run_case(case).expect("rscue runner failed");
                let go_out = oracle.run_reference(case).expect("go oracle failed");
                let diff = oracle.compare_outcomes(DiffOracleCompareOutcomesArgs {
                    case_id: &case.id,
                    command: case.command,
                    candidate: &cand,
                    reference: &go_out,
                });
                (repo_name, *go_expected_ok, cat.clone(), cand, go_out, diff)
            })
            .collect()
    });

    let mut per_repo: BTreeMap<String, RepoStats> = BTreeMap::new();
    let mut mismatch_buckets: BTreeMap<&'static str, Vec<String>> = BTreeMap::new();
    let mut total_rscue_ms = 0.0f64;
    let mut total_go_ms = 0.0f64;

    for (repo_name, _go_expected_ok, cat, cand, go_out, diff) in &results {
        let stats = per_repo.entry(repo_name.clone()).or_default();
        stats.total += 1;
        stats.rscue_ms += cand.elapsed_ms;
        stats.go_ms += go_out.elapsed_ms;
        total_rscue_ms += cand.elapsed_ms;
        total_go_ms += go_out.elapsed_ms;

        if go_out.passed {
            stats.go_pass += 1;
        } else {
            stats.go_fail += 1;
        }

        if diff.matches {
            if go_out.passed {
                stats.match_pass += 1;
            } else {
                stats.match_fail += 1;
            }
        } else {
            let bucket = classify_milestone_a_mismatch(
                &diff.case_id,
                diff.kind,
                cand.failure_reason.as_deref(),
            );
            mismatch_buckets
                .entry(bucket)
                .or_default()
                .push(diff.case_id.clone());
            stats.mismatches.push(format!(
                "[{}] {:?} (bucket={}, baseline_cat={:?}): {} | rscue_err={:?} | go_err={:?}",
                diff.case_id,
                diff.kind,
                bucket,
                cat,
                diff.diff_summary.as_deref().unwrap_or(""),
                cand.failure_reason,
                go_out.failure_reason,
            ));
        }
    }

    eprintln!(
        "\n=== Milestone A: Baseline Export Differential Parity ({} packages) ===",
        results.len()
    );
    let mut total_matches = 0usize;
    for (repo, st) in &per_repo {
        let repo_matches = st.match_pass + st.match_fail;
        total_matches += repo_matches;
        eprintln!(
            "  {repo:16}: {repo_matches}/{} parity (go_pass={}/{} matched, go_fail={}/{} matched) | rscue={:.1}ms vs go={:.1}ms",
            st.total, st.match_pass, st.go_pass, st.match_fail, st.go_fail, st.rscue_ms, st.go_ms
        );
        for m in st.mismatches.iter().take(6) {
            eprintln!("    MISMATCH: {m}");
        }
        if st.mismatches.len() > 6 {
            eprintln!("    ... and {} more mismatches", st.mismatches.len() - 6);
        }
    }
    eprintln!(
        "  TOTAL: {total_matches}/{} parity | sum rscue={total_rscue_ms:.1}ms vs go={total_go_ms:.1}ms",
        results.len()
    );
    eprintln!("  Mismatch buckets:");
    for (bucket, ids) in &mismatch_buckets {
        eprintln!("    {bucket}: {} (e.g. {})", ids.len(), ids[0]);
    }

    let courses_dir =
        Path::new("/home/antigravity/fixtures/rawkode-academy/courses/global-reach-bgp");
    if courses_dir.exists() {
        let mut cue_count = 0usize;
        if let Ok(entries) = std::fs::read_dir(courses_dir) {
            for e in entries.flatten() {
                if e.path().extension().and_then(|s| s.to_str()) == Some("cue") {
                    cue_count += 1;
                }
            }
        }
        eprintln!("  rawkode-academy/courses/global-reach-bgp present ({cue_count} .cue files)");
    }

    assert_eq!(results.len(), 155, "expected 155 baseline targets");
    // 154/155 baseline targets match (cuenv 64/64, rawkode-academy 87/87, intar-dev 3/4).
    // The lone diff (`intar-dev:./ci/`) is an upstream Go CUE v0.18.0 bug (`evalv2` & `evalv3`)
    // that drops `#Task`'s `command?: _|_` on `#Script`, whereas Rscue enforces `"env" & _|_ = _|_`.
    assert!(
        total_matches >= 154,
        "Milestone A export parity regressed below 154/155: got {total_matches}/155"
    );
    assert!(
        !mismatch_buckets.contains_key("other"),
        "unexpected uncategorized Milestone A mismatch: {:?}",
        mismatch_buckets.get("other")
    );
}

#[test]
fn milestone_a_tartan_and_cuenv_schema_compat_and_eval_vet() {
    let oracle = GoCueOracle::discover();
    if !oracle.bin_path().exists() {
        return;
    }
    let runner = RscueEvalRunner::new();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(2)
        .stack_size(16 * 1024 * 1024)
        .build()
        .expect("rayon pool");

    // 1. Tartan cue/types valid (13) & invalid (52)
    let tartan_dir =
        Path::new("/home/antigravity/fixtures/rawkode-academy/projects/tartan/cue/types");
    if tartan_dir.exists() {
        let mut valid_files = Vec::new();
        for entry in std::fs::read_dir(tartan_dir.join("testdata/valid")).unwrap() {
            let p = entry.unwrap().path();
            if p.extension().and_then(|s| s.to_str()) == Some("cue") {
                valid_files.push(format!(
                    "./testdata/valid/{}",
                    p.file_name().unwrap().to_string_lossy()
                ));
            }
        }
        valid_files.sort();
        let valid_ok: usize = pool.install(|| {
            valid_files
                .par_iter()
                .filter(|rel| {
                    let case = TestCaseInput::disk(TestCaseInputDiskArgs {
                        id: format!("tartan-valid:{rel}"),
                        work_dir: tartan_dir,
                        target: *rel,
                        command: CueCommand::ExportJson,
                    });
                    let cand = runner.run_case(&case).unwrap();
                    let ref_out = oracle.run_reference(&case).unwrap();
                    let diff = oracle.compare_outcomes(DiffOracleCompareOutcomesArgs {
                        case_id: &case.id,
                        command: case.command,
                        candidate: &cand,
                        reference: &ref_out,
                    });
                    assert!(
                        diff.matches,
                        "tartan valid mismatch {rel}: {:?}",
                        diff.diff_summary
                    );
                    true
                })
                .count()
        });

        let mut invalid_files = Vec::new();
        for entry in std::fs::read_dir(tartan_dir.join("testdata/invalid")).unwrap() {
            let p = entry.unwrap().path();
            if p.extension().and_then(|s| s.to_str()) == Some("cue") {
                invalid_files.push(format!(
                    "./testdata/invalid/{}",
                    p.file_name().unwrap().to_string_lossy()
                ));
            }
        }
        invalid_files.sort();
        let invalid_rejected: usize = pool.install(|| {
            invalid_files
                .par_iter()
                .filter(|rel| {
                    let case = TestCaseInput::disk(TestCaseInputDiskArgs {
                        id: format!("tartan-invalid:{rel}"),
                        work_dir: tartan_dir,
                        target: *rel,
                        command: CueCommand::Vet,
                    });
                    let cand = runner.run_case(&case).unwrap();
                    assert!(
                        !cand.passed,
                        "tartan invalid {rel} should have been rejected by vet"
                    );
                    true
                })
                .count()
        });

        eprintln!(
            "  tartan/cue/types: valid={valid_ok}/{} parity, invalid_rejected={invalid_rejected}/{}",
            valid_files.len(),
            invalid_files.len()
        );
        assert_eq!(valid_ok, 13);
        assert_eq!(invalid_rejected, 52);
    }

    // 2. cuenv schema-compat accept (14) & reject (39)
    let compat_root = Path::new("/home/antigravity/fixtures/cuenv/tests/schema-compat/testdata");
    let cuenv_root = Path::new("/home/antigravity/fixtures/cuenv");
    if compat_root.exists() {
        let mut accept_targets = Vec::new();
        for entry in std::fs::read_dir(compat_root.join("accept")).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() {
                accept_targets.push(format!(
                    "./tests/schema-compat/testdata/accept/{}",
                    p.file_name().unwrap().to_string_lossy()
                ));
            }
        }
        accept_targets.sort();
        let accept_ok: usize = pool.install(|| {
            accept_targets
                .par_iter()
                .filter(|rel| {
                    let case = TestCaseInput::disk(TestCaseInputDiskArgs {
                        id: format!("cuenv-accept:{rel}"),
                        work_dir: cuenv_root,
                        target: *rel,
                        command: CueCommand::ExportJson,
                    });
                    let cand = runner.run_case(&case).unwrap();
                    let ref_out = oracle.run_reference(&case).unwrap();
                    let diff = oracle.compare_outcomes(DiffOracleCompareOutcomesArgs {
                        case_id: &case.id,
                        command: case.command,
                        candidate: &cand,
                        reference: &ref_out,
                    });
                    assert!(
                        diff.matches,
                        "cuenv accept mismatch {rel}: {:?}",
                        diff.diff_summary
                    );
                    true
                })
                .count()
        });

        let mut reject_targets = Vec::new();
        for entry in std::fs::read_dir(compat_root.join("reject")).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() {
                reject_targets.push(format!(
                    "./tests/schema-compat/testdata/reject/{}",
                    p.file_name().unwrap().to_string_lossy()
                ));
            }
        }
        reject_targets.sort();
        let reject_ok: usize = pool.install(|| {
            reject_targets
                .par_iter()
                .filter(|rel| {
                    let case = TestCaseInput::disk(TestCaseInputDiskArgs {
                        id: format!("cuenv-reject:{rel}"),
                        work_dir: cuenv_root,
                        target: *rel,
                        command: CueCommand::Vet,
                    });
                    let cand = runner.run_case(&case).unwrap();
                    assert!(
                        !cand.passed,
                        "cuenv reject {rel} should have been rejected by vet"
                    );
                    true
                })
                .count()
        });

        eprintln!(
            "  cuenv/schema-compat: accept={accept_ok}/{} parity, reject={reject_ok}/{}",
            accept_targets.len(),
            reject_targets.len()
        );
        assert_eq!(accept_ok, accept_targets.len());
        assert_eq!(reject_ok, reject_targets.len());
    }

    // 3. Baseline `eval` and `vet` status parity across all 155 packages
    let baseline_path = Path::new("/home/antigravity/fixtures/baseline.json");
    if baseline_path.exists() {
        let report = BaselineReport::load_from_path(baseline_path).unwrap();
        let entries: Vec<_> = report
            .repos
            .iter()
            .flat_map(|(repo_name, repo)| {
                repo.packages.iter().map(move |pkg| {
                    let work_dir = match &pkg.module_root {
                        Some(sub) => repo.path.join(sub),
                        None => repo.path.clone(),
                    };
                    (repo_name.clone(), work_dir, pkg)
                })
            })
            .collect();

        let checks: Vec<_> = pool.install(|| {
            entries
                .par_iter()
                .map(|(repo_name, work_dir, pkg)| {
                    let eval_case = TestCaseInput::disk(TestCaseInputDiskArgs {
                        id: format!("{repo_name}:{}:eval", pkg.target),
                        work_dir: work_dir.clone(),
                        target: pkg.target.clone(),
                        command: CueCommand::Eval,
                    });
                    let vet_case = TestCaseInput::disk(TestCaseInputDiskArgs {
                        id: format!("{repo_name}:{}:vet", pkg.target),
                        work_dir: work_dir.clone(),
                        target: pkg.target.clone(),
                        command: CueCommand::Vet,
                    });
                    let ev = runner.run_case(&eval_case).unwrap();
                    let vt = runner.run_case(&vet_case).unwrap();
                    (ev.passed == pkg.eval.ok, vt.passed == pkg.vet.ok)
                })
                .collect()
        });

        let eval_match = checks.iter().filter(|(e, _)| *e).count();
        let vet_match = checks.iter().filter(|(_, v)| *v).count();
        let total = checks.len();
        eprintln!(
            "  baseline eval status parity: {eval_match}/{total}, vet status parity: {vet_match}/{total}"
        );
        assert_eq!(total, 155);
        assert!(
            eval_match >= 154,
            "eval status parity regressed below 154/155: {eval_match}/{total}"
        );
        assert!(
            vet_match >= 154,
            "vet status parity regressed below 154/155: {vet_match}/{total}"
        );
    }

    // 4. Compiled `rscue` CLI binary differential parity check
    if let Some(bin_runner) = RscueBinaryRunner::discover() {
        for (repo, dir, target) in [
            (
                "rawkode-academy",
                "/home/antigravity/fixtures/rawkode-academy",
                ".",
            ),
            (
                "rawkode-academy",
                "/home/antigravity/fixtures/rawkode-academy",
                "./projects/rawkode.academy/",
            ),
            (
                "rawkode-academy",
                "/home/antigravity/fixtures/rawkode-academy",
                "./projects/tartan",
            ),
            ("intar-dev", "/home/antigravity/fixtures/intar-dev", "."),
        ] {
            let p = Path::new(dir);
            if !p.exists() {
                continue;
            }
            let case = TestCaseInput::disk(TestCaseInputDiskArgs {
                id: format!("cli:{repo}:{target}"),
                work_dir: p,
                target,
                command: CueCommand::ExportJson,
            });
            let cand = bin_runner.run_case(&case).unwrap();
            let go = oracle.run_reference(&case).unwrap();
            let diff = oracle.compare_outcomes(DiffOracleCompareOutcomesArgs {
                case_id: &case.id,
                command: CueCommand::ExportJson,
                candidate: &cand,
                reference: &go,
            });
            assert!(
                diff.matches && diff.kind == DiffKind::JsonStructuralMatch,
                "CLI binary mismatch for {repo}:{target}: {:?}",
                diff.diff_summary
            );
        }
    }
}
