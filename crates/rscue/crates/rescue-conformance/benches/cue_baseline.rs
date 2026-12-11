//! Criterion benchmark harness comparing `RescueEvalRunner`, compiled `rescue` CLI,
//! and `/go/bin/cue` across `baseline.json` packages and CUE `testdata`.

use std::path::Path;

use criterion::{Criterion, criterion_group, criterion_main};
use rescue_conformance::{
    BaselineReport, CueCommand, DiffOracle, GoCueOracle, RescueBinaryRunner, RescueEvalRunner,
    TestCaseInput, TestCaseRunner, load_txtar_dir,
};

fn bench_txtar_testdata_parse(c: &mut Criterion) {
    let dir = Path::new("/home/antigravity/fixtures/cue/cue/testdata");
    if !dir.exists() {
        return;
    }
    let mut group = c.benchmark_group("conformance_fixtures");
    group.sample_size(10);
    group.bench_function("load_and_parse_txtars", |b| {
        b.iter(|| {
            let archives = load_txtar_dir(dir).expect("txtar corpus should parse");
            std::hint::black_box(archives.len())
        });
    });
    group.finish();
}

fn bench_baseline_inventory(c: &mut Criterion) {
    let path = Path::new("/home/antigravity/fixtures/baseline.json");
    if !path.exists() {
        return;
    }
    c.bench_function("load_baseline_json_and_extract_targets", |b| {
        b.iter(|| {
            let report = BaselineReport::load_from_path(path).expect("baseline.json should parse");
            std::hint::black_box(report.passing_export_targets().len())
        });
    });
}

fn bench_rescue_vs_go_cue_export(c: &mut Criterion) {
    let path = Path::new("/home/antigravity/fixtures/baseline.json");
    let oracle = GoCueOracle::discover();
    if !path.exists() || !oracle.bin_path().exists() {
        return;
    }
    let report = BaselineReport::load_from_path(path).expect("baseline.json should parse");
    let mut seen = std::collections::BTreeSet::new();
    let sample_targets: Vec<_> = report
        .passing_export_targets()
        .into_iter()
        .filter(|t| {
            ((t.repo == "intar-dev" && t.target == ".")
                || (t.repo == "rawkode-academy"
                    && (t.target == "." || t.target == "./projects/rawkode.academy/"))
                || (t.repo == "cuenv" && t.target == "./examples/ci-aws-secrets/"))
                && seen.insert(format!("{}:{}", t.repo, t.target))
        })
        .collect();
    if sample_targets.is_empty() {
        return;
    }

    let rescue_eval = RescueEvalRunner::new();
    let rescue_bin = RescueBinaryRunner::discover();

    let mut group = c.benchmark_group("export_json_rescue_vs_go_cue");
    group.sample_size(10);
    for target in sample_targets {
        let id = format!("{}:{}", target.repo, target.target);
        let case = TestCaseInput::disk(
            id.clone(),
            target.work_dir,
            target.target,
            CueCommand::ExportJson,
        );

        group.bench_function(format!("rescue_eval/{id}"), |b| {
            b.iter(|| {
                let res = rescue_eval
                    .run_case(&case)
                    .expect("rescue_eval should execute");
                assert!(res.passed, "rescue_eval failed on {id}: {:?}", res.failure_reason);
                std::hint::black_box(res.stdout.len())
            });
        });

        if let Some(ref bin) = rescue_bin {
            group.bench_function(format!("rescue_cli/{id}"), |b| {
                b.iter(|| {
                    let res = bin.run_case(&case).expect("rescue_cli should execute");
                    assert!(res.passed, "rescue_cli failed on {id}: {:?}", res.failure_reason);
                    std::hint::black_box(res.stdout.len())
                });
            });
        }

        group.bench_function(format!("go_cue/{id}"), |b| {
            b.iter(|| {
                let res = oracle
                    .run_reference(&case)
                    .expect("go cue sample target should run");
                assert!(res.passed, "go cue failed on {id}: {:?}", res.failure_reason);
                std::hint::black_box(res.stdout.len())
            });
        });
    }
    group.finish();
}

criterion_group!(
    benches,
    bench_txtar_testdata_parse,
    bench_baseline_inventory,
    bench_rescue_vs_go_cue_export
);
criterion_main!(benches);
