//! Criterion benchmark harness comparing `RscueEvalRunner`, compiled `rscue` CLI,
//! and `/go/bin/cue` across `baseline.json` packages and CUE `testdata`.
#![expect(
    clippy::expect_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]

use rscue_conformance::runner::TestCaseInputDiskArgs;
use std::path::Path;

use criterion::{Criterion, criterion_group, criterion_main};
use rscue_conformance::{
    BaselineReport, CueCommand, DiffOracle, GoCueOracle, RscueBinaryRunner, RscueEvalRunner,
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

fn bench_rscue_vs_go_cue_export(c: &mut Criterion) {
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

    let rscue_eval = RscueEvalRunner::new();
    let rscue_bin = RscueBinaryRunner::discover();

    let mut group = c.benchmark_group("export_json_rscue_vs_go_cue");
    group.sample_size(10);
    for target in sample_targets {
        let id = format!("{}:{}", target.repo, target.target);
        let case = TestCaseInput::disk(TestCaseInputDiskArgs {
            id: id.clone(),
            work_dir: target.work_dir,
            target: target.target,
            command: CueCommand::ExportJson,
        });

        group.bench_function(format!("rscue_eval/{id}"), |b| {
            b.iter(|| {
                let res = rscue_eval
                    .run_case(&case)
                    .expect("rscue_eval should execute");
                assert!(
                    res.passed,
                    "rscue_eval failed on {id}: {:?}",
                    res.failure_reason
                );
                std::hint::black_box(res.stdout.len())
            });
        });

        if let Some(ref bin) = rscue_bin {
            group.bench_function(format!("rscue_cli/{id}"), |b| {
                b.iter(|| {
                    let res = bin.run_case(&case).expect("rscue_cli should execute");
                    assert!(
                        res.passed,
                        "rscue_cli failed on {id}: {:?}",
                        res.failure_reason
                    );
                    std::hint::black_box(res.stdout.len())
                });
            });
        }

        group.bench_function(format!("go_cue/{id}"), |b| {
            b.iter(|| {
                let res = oracle
                    .run_reference(&case)
                    .expect("go cue sample target should run");
                assert!(
                    res.passed,
                    "go cue failed on {id}: {:?}",
                    res.failure_reason
                );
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
    bench_rscue_vs_go_cue_export
);
criterion_main!(benches);
