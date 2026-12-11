use std::collections::BTreeMap;
use std::path::Path;

use rayon::prelude::*;
use rescue_conformance::{
    CaseOutcome, CueCommand, DiffKind, DiffOracle, DiffResult, GoCueOracle, RescueEvalRunner,
    TestCaseInput, load_txtar_dir,
};

const MILESTONE_B_DIRS: &[&str] = &[
    "scalars",
    "lists",
    "eval",
    "export",
    "fulleval",
    "disjunctions",
    "comprehensions",
    "definitions",
    "references",
    "resolve",
    "builtins",
    "cycle",
    "choosedefault",
    "interpolation",
    "packages",
    "basicrewrite",
    "compile",
];

/// Known upstream `cue/testdata` cases that currently trigger unbounded recursion / stack overflow
/// in `rescue-eval` (reported as categorized reproducers for `eval` follow-up).
const KNOWN_RECURSION_HANGS: &[(&str, &str)] = &[
    ("eval/issue494.txtar", "pattern self-slice recursion a[rn] -> len(a[rn])"),
    ("cycle/issue494.txtar", "pattern self-slice recursion a[rn] -> len(a[rn])"),
    ("cycle/structural.txtar", "list structural cycle f: [f] / a: [a|int]"),
    ("comprehensions/errors.txtar", "recursive disjunction #list { tail: #list | *null, if tail != null {} }"),
    ("export/030.txtar", "recursive disjunction #Foo { ref: null | #Foo }"),
];

#[derive(Default)]
struct DirSweepStats {
    total: usize,
    skipped: usize,
    recursion_bug: usize,
    export_match: usize,
    export_exit_mismatch: usize,
    export_output_mismatch: usize,
    eval_status_match: usize,
    eval_status_mismatch: usize,
    parse_match: usize,
    parse_mismatch: usize,
    samples: Vec<String>,
}

fn classify_mismatch_bucket(summary: &str, go_err: Option<&str>, rescue_err: Option<&str>) -> &'static str {
    let go = go_err.unwrap_or("");
    let res = rescue_err.unwrap_or("");
    if go.contains("old-style alias syntax (=) is not allowed") {
        "legacy_v0_17_prefix_alias"
    } else if go.contains("no language version declared in module.cue") {
        "missing_module_language_version"
    } else if go.contains("Addition of lists is superseded")
        || go.contains("Multiplication of lists is superseded")
    {
        "deprecated_v0_11_list_arithmetic"
    } else if go.contains("field not allowed") || res.contains("NotAllowedField") {
        "closedness_or_optional_set"
    } else if go.contains("undefined field") || res.contains("undefined") {
        "undefined_field_or_selector"
    } else if go.contains("cyclic") || go.contains("cycle") || res.contains("Cycle") {
        "cycle_detection"
    } else if res.contains("incomplete") || go.contains("incomplete") || summary.contains("disjunction") {
        "incomplete_or_disjunction"
    } else if res.contains("conflicting") || go.contains("conflicting") {
        "type_or_value_conflict"
    } else {
        "other_eval_parity"
    }
}

#[test]
fn milestone_b_upstream_cue_testdata_differential_sweep() {
    let testdata_root = Path::new("/home/antigravity/fixtures/cue/cue/testdata");
    if !testdata_root.exists() {
        return;
    }
    let oracle = GoCueOracle::discover();
    if !oracle.bin_path().exists() {
        return;
    }

    let filter_dir = std::env::var("MILESTONE_B_DIR").ok();
    let include_hangs = std::env::var("MILESTONE_B_INCLUDE_HANGS").is_ok();
    let trace = std::env::var("MILESTONE_B_TRACE").is_ok();
    let runner = RescueEvalRunner::new();
    let mut all_cases = Vec::new();

    for &dir in MILESTONE_B_DIRS {
        if let Some(ref only) = filter_dir
            && only != dir
        {
            continue;
        }
        let sub = testdata_root.join(dir);
        if !sub.exists() {
            continue;
        }
        let archives = load_txtar_dir(&sub).expect("txtar dir should load");
        for (path, archive) in archives {
            let rel = path
                .strip_prefix(testdata_root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            all_cases.push((dir.to_string(), rel, archive));
        }
    }

    let run_one = |(dir, rel, archive): &(String, String, rescue_conformance::TxtarArchive)| {
        if trace {
            eprintln!("TRACE START: {rel}");
        }
        if !include_hangs
            && let Some((_, reason)) = KNOWN_RECURSION_HANGS.iter().find(|(p, _)| p == &rel.as_str())
        {
            let stub_fail = DiffResult {
                case_id: rel.clone(),
                kind: DiffKind::ExitStatusMismatch,
                matches: false,
                candidate: CaseOutcome {
                    passed: false,
                    skipped: false,
                    exit_code: -1,
                    stdout: String::new(),
                    stderr: (*reason).to_string(),
                    elapsed_ms: 0.0,
                    diagnostics: Vec::new(),
                    failure_reason: Some((*reason).to_string()),
                },
                reference: CaseOutcome::ok("", 0.0),
                diff_summary: Some(format!("known recursion/stack overflow bug: {reason}")),
                speedup_ratio: None,
            };
            return (dir.clone(), rel.clone(), Some(*reason), stub_fail.clone(), stub_fail, None);
        }

        let export_case = TestCaseInput::txtar(
            rel.clone(),
            archive.clone(),
            "out/json",
            CueCommand::ExportJson,
        );
        let eval_case =
            TestCaseInput::txtar(rel.clone(), archive.clone(), "out/eval", CueCommand::Eval);

        let exp_diff = oracle
            .diff_case(&runner, &export_case)
            .expect("diff ExportJson");
        let eval_diff = oracle
            .diff_case(&runner, &eval_case)
            .expect("diff Eval");

        let parse_ok = if dir == "compile" {
            let p_case = TestCaseInput::txtar(
                rel.clone(),
                archive.clone(),
                "out/compile",
                CueCommand::Parse,
            );
            let p_diff = oracle.diff_case(&runner, &p_case).expect("diff Parse");
            Some(p_diff.candidate.passed == p_diff.reference.passed || p_diff.kind == DiffKind::Skipped)
        } else {
            None
        };

        (dir.clone(), rel.clone(), None, exp_diff, eval_diff, parse_ok)
    };

    let outcomes: Vec<_> = if trace {
        all_cases.iter().map(run_one).collect()
    } else {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .stack_size(16 * 1024 * 1024)
            .build()
            .expect("rayon pool");
        pool.install(|| all_cases.par_iter().map(run_one).collect())
    };

    let mut by_dir: BTreeMap<String, DirSweepStats> = BTreeMap::new();
    for &dir in MILESTONE_B_DIRS {
        by_dir.insert(dir.to_string(), DirSweepStats::default());
    }
    let mut mismatch_buckets: BTreeMap<&'static str, Vec<String>> = BTreeMap::new();

    for (dir, rel, recursion_reason, exp_diff, eval_diff, parse_ok) in &outcomes {
        let st = by_dir.entry(dir.clone()).or_default();
        st.total += 1;
        if let Some(reason) = recursion_reason {
            st.recursion_bug += 1;
            mismatch_buckets
                .entry("recursion_or_stack_overflow")
                .or_default()
                .push(format!("{rel}: {reason}"));
            if st.samples.len() < 4 {
                st.samples.push(format!("[recursion:{rel}] {reason}"));
            }
            continue;
        }

        if exp_diff.kind == DiffKind::Skipped {
            st.skipped += 1;
        } else if exp_diff.matches {
            st.export_match += 1;
        } else {
            match exp_diff.kind {
                DiffKind::ExitStatusMismatch => st.export_exit_mismatch += 1,
                _ => st.export_output_mismatch += 1,
            }
            let bucket = classify_mismatch_bucket(
                exp_diff.diff_summary.as_deref().unwrap_or(""),
                exp_diff.reference.failure_reason.as_deref(),
                exp_diff.candidate.failure_reason.as_deref(),
            );
            mismatch_buckets
                .entry(bucket)
                .or_default()
                .push(format!(
                    "{rel} (rescue={:?} vs go={:?})",
                    exp_diff.candidate.failure_reason,
                    exp_diff.reference.failure_reason
                ));
            if st.samples.len() < 4 {
                st.samples.push(format!(
                    "[export:{rel}] {:?}: {} | rescue={:?} | go={:?}",
                    exp_diff.kind,
                    exp_diff.diff_summary.as_deref().unwrap_or(""),
                    exp_diff.candidate.failure_reason,
                    exp_diff.reference.failure_reason,
                ));
            }
        }

        if eval_diff.kind != DiffKind::Skipped {
            if eval_diff.candidate.passed == eval_diff.reference.passed {
                st.eval_status_match += 1;
            } else {
                st.eval_status_mismatch += 1;
                if st.samples.len() < 4 {
                    st.samples.push(format!(
                        "[eval-status:{rel}] rescue_passed={} (err={:?}) vs go_passed={} (err={:?})",
                        eval_diff.candidate.passed,
                        eval_diff.candidate.failure_reason,
                        eval_diff.reference.passed,
                        eval_diff.reference.failure_reason,
                    ));
                }
            }
        }

        if let Some(p_ok) = parse_ok {
            if *p_ok {
                st.parse_match += 1;
            } else {
                st.parse_mismatch += 1;
            }
        }
    }

    eprintln!(
        "\n=== Milestone B: Upstream CUE testdata Differential Sweep ({} archives) ===",
        outcomes.len()
    );
    let mut sum_total = 0usize;
    let mut sum_skipped = 0usize;
    let mut sum_exp_match = 0usize;
    let mut sum_eval_match = 0usize;

    for dir in MILESTONE_B_DIRS {
        let st = &by_dir[*dir];
        let active = st.total - st.skipped;
        sum_total += st.total;
        sum_skipped += st.skipped;
        sum_exp_match += st.export_match;
        sum_eval_match += st.eval_status_match;
        eprintln!(
            "  {dir:15}: total={:3}, active={:3}, export_parity={:3}/{:3} (exit_diff={}, out_diff={}, rec_hang={}), eval_status_parity={:3}/{:3}{}",
            st.total,
            active,
            st.export_match,
            active,
            st.export_exit_mismatch,
            st.export_output_mismatch,
            st.recursion_bug,
            st.eval_status_match,
            active,
            if *dir == "compile" {
                format!(", compile_status={}/{}", st.parse_match, st.parse_match + st.parse_mismatch)
            } else {
                String::new()
            }
        );
        for s in &st.samples {
            eprintln!("    SAMPLE: {s}");
        }
    }
    let sum_active = sum_total - sum_skipped;
    eprintln!(
        "  TOTAL: {sum_total} archives ({sum_active} active, {sum_skipped} skipped) | export_parity={sum_exp_match}/{sum_active} | eval_status_parity={sum_eval_match}/{sum_active}"
    );
    eprintln!("  Mismatch buckets:");
    for (bucket, items) in &mismatch_buckets {
        eprintln!("    {bucket}: {} (e.g. {})", items.len(), items.first().map(String::as_str).unwrap_or(""));
    }

    if filter_dir.is_none() {
        assert_eq!(sum_total, 306, "expected all 306 Milestone B archives");
        assert!(
            sum_exp_match >= 220,
            "expected >= 220 export parity across active Milestone B archives, got {sum_exp_match}/{sum_active}"
        );
    }
}
