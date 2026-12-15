//! Criterion benchmark harness for upstream `cue-lang/cue` scaling issues
//! (`#4512`, `#4513`, `#4540`), comparing `RscueEvalRunner`, `RscueBinaryRunner`,
//! and `/go/bin/cue` (`GoCueOracle`) via static dispatch.
#![expect(
    clippy::expect_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]

use std::time::Duration;

use criterion::measurement::WallTime;
use criterion::{BenchmarkGroup, Criterion, criterion_group, criterion_main};
use rscue_conformance::{
    GoCueOracle, Issue4512EmbeddedScenario, Issue4512FanInScenario, Issue4512UnionScenario,
    Issue4513OrderScenario, Issue4540InlineUnionScenario, PerfScenario, RscueBinaryRunner,
    RscueEvalRunner, ScalingRunner,
};

struct BenchScenarioDepthsArgs<'a0, 'a1, 'a2, 'a3, 'a4, S: PerfScenario, R: ScalingRunner> {
    group: &'a0 mut BenchmarkGroup<'a1, WallTime>,
    runner: &'a2 R,
    scenario: &'a3 S,
    depths: &'a4 [usize],
}

fn bench_scenario_depths<S: PerfScenario, R: ScalingRunner>(
    BenchScenarioDepthsArgs {
        group,
        runner,
        scenario,
        depths,
    }: BenchScenarioDepthsArgs<'_, '_, '_, '_, '_, S, R>,
) {
    for &depth in depths {
        let case = scenario.build_case(depth);
        let bench_id = format!("{}/{}/d={depth}", runner.runner_name(), scenario.id());
        group.bench_function(bench_id, |b| {
            b.iter(|| {
                let res = runner
                    .run_case(&case)
                    .expect("scaling benchmark case should execute");
                assert_eq!(
                    res.passed,
                    scenario.expect_success(),
                    "{} d={depth} failed on {}: {:?}",
                    scenario.id(),
                    runner.runner_name(),
                    res.failure_reason
                );
                std::hint::black_box(res.elapsed_ms)
            });
        });
    }
}

fn bench_issue_4512(c: &mut Criterion) {
    let eval_runner = RscueEvalRunner::new();
    let bin_runner = RscueBinaryRunner::discover();
    let go = GoCueOracle::discover();
    let has_go = go.bin_path().exists();

    let mut group = c.benchmark_group("issue_4512_scaling");
    group.sample_size(10);
    group.measurement_time(Duration::from_secs(3));

    let fanin = Issue4512FanInScenario;
    let embedded = Issue4512EmbeddedScenario;
    let union = Issue4512UnionScenario;

    bench_scenario_depths(BenchScenarioDepthsArgs {
        group: &mut group,
        runner: &eval_runner,
        scenario: &fanin,
        depths: &[4, 16, 40],
    });
    bench_scenario_depths(BenchScenarioDepthsArgs {
        group: &mut group,
        runner: &eval_runner,
        scenario: &embedded,
        depths: &[4, 16, 40],
    });
    bench_scenario_depths(BenchScenarioDepthsArgs {
        group: &mut group,
        runner: &eval_runner,
        scenario: &union,
        depths: &[4, 16, 30],
    });

    if let Some(ref cli) = bin_runner {
        bench_scenario_depths(BenchScenarioDepthsArgs {
            group: &mut group,
            runner: cli,
            scenario: &fanin,
            depths: &[4, 40],
        });
        bench_scenario_depths(BenchScenarioDepthsArgs {
            group: &mut group,
            runner: cli,
            scenario: &embedded,
            depths: &[4, 40],
        });
        bench_scenario_depths(BenchScenarioDepthsArgs {
            group: &mut group,
            runner: cli,
            scenario: &union,
            depths: &[4, 30],
        });
    }

    if has_go {
        // Restrict Go `cue` Criterion points to fast small depths (larger depths blow up >60s).
        bench_scenario_depths(BenchScenarioDepthsArgs {
            group: &mut group,
            runner: &go,
            scenario: &fanin,
            depths: &[4, 8],
        });
        bench_scenario_depths(BenchScenarioDepthsArgs {
            group: &mut group,
            runner: &go,
            scenario: &embedded,
            depths: &[4, 8],
        });
        bench_scenario_depths(BenchScenarioDepthsArgs {
            group: &mut group,
            runner: &go,
            scenario: &union,
            depths: &[4],
        });
    }

    group.finish();
}

fn bench_issue_4513(c: &mut Criterion) {
    let eval_runner = RscueEvalRunner::new();
    let bin_runner = RscueBinaryRunner::discover();
    let go = GoCueOracle::discover();
    let has_go = go.bin_path().exists();

    let mut group = c.benchmark_group("issue_4513_order_scaling");
    group.sample_size(10);
    group.measurement_time(Duration::from_secs(3));

    let fwd = Issue4513OrderScenario::forward();
    let rev = Issue4513OrderScenario::reverse();

    bench_scenario_depths(BenchScenarioDepthsArgs {
        group: &mut group,
        runner: &eval_runner,
        scenario: &fwd,
        depths: &[8, 20, 50],
    });
    bench_scenario_depths(BenchScenarioDepthsArgs {
        group: &mut group,
        runner: &eval_runner,
        scenario: &rev,
        depths: &[8, 20, 50],
    });

    if let Some(ref cli) = bin_runner {
        bench_scenario_depths(BenchScenarioDepthsArgs {
            group: &mut group,
            runner: cli,
            scenario: &fwd,
            depths: &[8, 50],
        });
        bench_scenario_depths(BenchScenarioDepthsArgs {
            group: &mut group,
            runner: cli,
            scenario: &rev,
            depths: &[8, 50],
        });
    }

    if has_go {
        bench_scenario_depths(BenchScenarioDepthsArgs {
            group: &mut group,
            runner: &go,
            scenario: &fwd,
            depths: &[8],
        });
        bench_scenario_depths(BenchScenarioDepthsArgs {
            group: &mut group,
            runner: &go,
            scenario: &rev,
            depths: &[8, 20, 50],
        });
    }

    group.finish();
}

fn bench_issue_4540(c: &mut Criterion) {
    let eval_runner = RscueEvalRunner::new();
    let bin_runner = RscueBinaryRunner::discover();
    let go = GoCueOracle::discover();
    let has_go = go.bin_path().exists();

    let mut group = c.benchmark_group("issue_4540_inline_union_scaling");
    group.sample_size(10);
    group.measurement_time(Duration::from_secs(3));

    let inline = Issue4540InlineUnionScenario::inline();
    let inline_rev = Issue4540InlineUnionScenario::inline_reversed();
    let named = Issue4540InlineUnionScenario::named();

    bench_scenario_depths(BenchScenarioDepthsArgs {
        group: &mut group,
        runner: &eval_runner,
        scenario: &inline,
        depths: &[4, 20, 50, 100],
    });
    bench_scenario_depths(BenchScenarioDepthsArgs {
        group: &mut group,
        runner: &eval_runner,
        scenario: &inline_rev,
        depths: &[4, 20, 50, 100],
    });
    bench_scenario_depths(BenchScenarioDepthsArgs {
        group: &mut group,
        runner: &eval_runner,
        scenario: &named,
        depths: &[4, 20, 50, 100],
    });

    if let Some(ref cli) = bin_runner {
        bench_scenario_depths(BenchScenarioDepthsArgs {
            group: &mut group,
            runner: cli,
            scenario: &inline,
            depths: &[4, 100],
        });
        bench_scenario_depths(BenchScenarioDepthsArgs {
            group: &mut group,
            runner: cli,
            scenario: &inline_rev,
            depths: &[4, 100],
        });
        bench_scenario_depths(BenchScenarioDepthsArgs {
            group: &mut group,
            runner: cli,
            scenario: &named,
            depths: &[4, 100],
        });
    }

    if has_go {
        bench_scenario_depths(BenchScenarioDepthsArgs {
            group: &mut group,
            runner: &go,
            scenario: &inline,
            depths: &[4, 8],
        });
        bench_scenario_depths(BenchScenarioDepthsArgs {
            group: &mut group,
            runner: &go,
            scenario: &inline_rev,
            depths: &[4, 8],
        });
        bench_scenario_depths(BenchScenarioDepthsArgs {
            group: &mut group,
            runner: &go,
            scenario: &named,
            depths: &[4, 20, 100],
        });
    }

    group.finish();
}

criterion_group!(
    benches,
    bench_issue_4512,
    bench_issue_4513,
    bench_issue_4540
);
criterion_main!(benches);
