//! Criterion benchmark harness against `baseline.json` packages and CUE `testdata`.

use std::path::Path;

use criterion::{Criterion, criterion_group, criterion_main};
use rescue_conformance::{
    BaselineReport, CueCommand, DiffOracle, GoCueOracle, TestCaseInput, load_txtar_dir,
};

fn bench_txtar_testdata_parse(c: &mut Criterion) {
    let dir = Path::new("/home/antigravity/fixtures/cue/cue/testdata");
    if !dir.exists() {
        return;
    }
    let mut group = c.benchmark_group("conformance_fixtures");
    group.sample_size(10);
    group.bench_function("load_and_parse_310_txtars", |b| {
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

fn bench_go_cue_oracle_sample(c: &mut Criterion) {
    let path = Path::new("/home/antigravity/fixtures/baseline.json");
    let oracle = GoCueOracle::discover();
    if !path.exists() || !oracle.bin_path().exists() {
        return;
    }
    let report = BaselineReport::load_from_path(path).expect("baseline.json should parse");
    let sample_targets: Vec<_> = report
        .passing_export_targets()
        .into_iter()
        .filter(|t| t.repo == "intar-dev" || t.target == ".")
        .take(3)
        .collect();
    if sample_targets.is_empty() {
        return;
    }

    let mut group = c.benchmark_group("go_cue_oracle");
    group.sample_size(10);
    for target in sample_targets {
        let id = format!("{}:{}", target.repo, target.target);
        let case = TestCaseInput::disk(
            id.clone(),
            target.work_dir,
            target.target,
            CueCommand::ExportJson,
        );
        group.bench_function(id, |b| {
            b.iter(|| {
                let res = oracle
                    .run_reference(&case)
                    .expect("go cue sample target should run");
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
    bench_go_cue_oracle_sample
);
criterion_main!(benches);
