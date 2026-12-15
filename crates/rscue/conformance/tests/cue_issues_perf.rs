//! Tests.
#![expect(
    clippy::expect_used,
    clippy::print_stderr,
    clippy::unwrap_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]
use rscue_conformance::perf_issues::{
    FormatScalingTableArgs, MeasureCurveWithCutoffArgs, MeasureDepthMedianArgs,
    VerifyExportParityAtDepthArgs,
};
use std::time::Duration;

use rscue_conformance::{
    DiffKind, GoCueOracle, ISSUE_4512_CHAIN_DEPTHS, ISSUE_4512_UNION_DEPTHS,
    ISSUE_4513_ORDER_DEPTHS, ISSUE_4540_DEPTHS, Issue4512EmbeddedScenario, Issue4512FanInScenario,
    Issue4512UnionScenario, Issue4513OrderScenario, Issue4540InlineUnionScenario,
    Issue4548LetConflictSuite, PerfScenario, RscueBinaryRunner, RscueEvalRunner,
    ScalingMeasurement, ScalingRunner, TestCaseRunner, format_scaling_table,
    measure_curve_with_cutoff, measure_depth_median, verify_export_parity_at_depth,
};

struct AssertScenarioExportParityArgs<'a0, 'a1, 'a2, 'a3, S: PerfScenario> {
    scenario: &'a0 S,
    depth: usize,
    eval_runner: &'a1 RscueEvalRunner,
    bin_runner: Option<&'a2 RscueBinaryRunner>,
    oracle: Option<&'a3 GoCueOracle>,
}

fn assert_scenario_export_parity<S: PerfScenario>(
    AssertScenarioExportParityArgs {
        scenario,
        depth,
        eval_runner,
        bin_runner,
        oracle,
    }: AssertScenarioExportParityArgs<'_, '_, '_, '_, S>,
) {
    assert!(scenario.check_export_parity());
    let export_case = scenario.build_export_case(depth);
    let eval_out = eval_runner
        .run_case(&export_case)
        .expect("RscueEvalRunner export should execute");
    assert!(
        eval_out.passed,
        "{} d={depth} export failed on rscue-evaluator: {:?}",
        scenario.id(),
        eval_out.failure_reason
    );

    if let Some(go) = oracle {
        let diff = verify_export_parity_at_depth(VerifyExportParityAtDepthArgs {
            scenario,
            depth,
            runner: eval_runner,
            oracle: go,
        })
        .expect("GoCueOracle diff should execute");
        assert!(
            diff.matches && diff.kind == DiffKind::JsonStructuralMatch,
            "{} d={depth} JSON parity mismatch vs go-cue: {:?}",
            scenario.id(),
            diff.diff_summary
        );

        if let Some(cli) = bin_runner {
            let cli_diff = verify_export_parity_at_depth(VerifyExportParityAtDepthArgs {
                scenario,
                depth,
                runner: cli,
                oracle: go,
            })
            .expect("GoCueOracle CLI diff should execute");
            assert!(
                cli_diff.matches && cli_diff.kind == DiffKind::JsonStructuralMatch,
                "{} d={depth} CLI JSON parity mismatch vs go-cue: {:?}",
                scenario.id(),
                cli_diff.diff_summary
            );
        }
    }
}

struct MeasureEvalCurveMedianArgs<'a0, 'a1, 'a2, S: PerfScenario> {
    runner: &'a0 RscueEvalRunner,
    scenario: &'a1 S,
    depths: &'a2 [usize],
    timeout: Duration,
}

fn measure_eval_curve_median<S: PerfScenario>(
    MeasureEvalCurveMedianArgs {
        runner,
        scenario,
        depths,
        timeout,
    }: MeasureEvalCurveMedianArgs<'_, '_, '_, S>,
) -> Vec<ScalingMeasurement> {
    depths
        .iter()
        .map(|&d| {
            measure_depth_median(MeasureDepthMedianArgs {
                runner,
                scenario,
                depth: d,
                timeout,
                warmup: 1,
                samples: 3,
            })
            .expect("RscueEvalRunner measurement should execute")
        })
        .collect()
}

struct AssertNearLinearCurveArgs<'a0, 'a1, 'a2, 'a3, S: PerfScenario, R: ScalingRunner> {
    runner: &'a0 R,
    scenario: &'a1 S,
    eval_curve: &'a2 [ScalingMeasurement],
    cli_curve: Option<&'a3 [ScalingMeasurement]>,
}

#[expect(
    clippy::cast_precision_loss,
    reason = "float and counter conversions here are intentional and bounded"
)]
fn assert_near_linear_curve<S: PerfScenario, R: ScalingRunner>(
    AssertNearLinearCurveArgs {
        runner,
        scenario,
        eval_curve,
        cli_curve,
    }: AssertNearLinearCurveArgs<'_, '_, '_, '_, S, R>,
) {
    assert!(
        eval_curve.len() >= 2,
        "expected >= 2 depths for {}",
        scenario.id()
    );
    for m in eval_curve {
        assert_eq!(
            m.passed,
            scenario.expect_success(),
            "{} d={} unexpected status (timed_out={}, reason={:?})",
            scenario.id(),
            m.depth,
            m.timed_out,
            m.failure_reason
        );
        assert!(
            !m.timed_out,
            "{} d={} timed out on rscue-evaluator",
            scenario.id(),
            m.depth
        );
    }

    if let Some(cli) = cli_curve {
        for m in cli {
            assert_eq!(
                m.passed,
                scenario.expect_success(),
                "{} d={} unexpected CLI status (timed_out={}, reason={:?})",
                scenario.id(),
                m.depth,
                m.timed_out,
                m.failure_reason
            );
            assert!(
                !m.timed_out,
                "{} d={} timed out on rscue-cli",
                scenario.id(),
                m.depth
            );
        }
    }

    let first = eval_curve.first().unwrap();
    let last = eval_curve.last().unwrap();
    let raw_ratio = runner
        .growth_ratio(eval_curve)
        .expect("valid curve should yield a finite growth_ratio");
    let norm_ratio = runner
        .normalized_growth_ratio(eval_curve)
        .expect("valid curve should yield a finite normalized_growth_ratio");
    assert!(raw_ratio.is_finite() && norm_ratio.is_finite());
    let depth_ratio = last.depth as f64 / first.depth.max(1) as f64;

    #[cfg(debug_assertions)]
    {
        let base_ms = first.elapsed_ms.max(2.0);
        let max_allowed = base_ms * (depth_ratio * 6.0);
        assert!(
            last.elapsed_ms <= max_allowed && last.elapsed_ms < 5_000.0,
            "{} debug scaling exceeded near-linear bound: d={} ({:.2}ms) -> d={} ({:.2}ms), norm={norm_ratio:.2}, max_allowed={:.2}ms",
            scenario.id(),
            first.depth,
            first.elapsed_ms,
            last.depth,
            last.elapsed_ms,
            max_allowed
        );
    }

    #[cfg(not(debug_assertions))]
    {
        let base_ms = first.elapsed_ms.max(0.30);
        let max_allowed = base_ms * (depth_ratio * 4.0);
        assert!(
            last.elapsed_ms <= max_allowed && last.elapsed_ms < 50.0,
            "{} release scaling exceeded near-linear bound: d={} ({:.2}ms) -> d={} ({:.2}ms), norm={norm_ratio:.2}, max_allowed={:.2}ms",
            scenario.id(),
            first.depth,
            first.elapsed_ms,
            last.depth,
            last.elapsed_ms,
            max_allowed
        );
    }
}

struct RunAndCheckScenarioArgs<'a0, 'a1, 'a2, 'a3, 'a4, S: PerfScenario> {
    scenario: &'a0 S,
    depths: &'a1 [usize],
    eval_runner: &'a2 RscueEvalRunner,
    bin_runner: Option<&'a3 RscueBinaryRunner>,
    oracle: Option<&'a4 GoCueOracle>,
}

fn run_and_check_scenario<S: PerfScenario>(
    RunAndCheckScenarioArgs {
        scenario,
        depths,
        eval_runner,
        bin_runner,
        oracle,
    }: RunAndCheckScenarioArgs<'_, '_, '_, '_, '_, S>,
) -> Vec<ScalingMeasurement> {
    let eval_timeout = if cfg!(debug_assertions) {
        Duration::from_secs(30)
    } else {
        Duration::from_secs(5)
    };
    let cli_timeout = Duration::from_secs(10);
    let go_timeout = Duration::from_millis(1500);

    let eval_curve = measure_eval_curve_median(MeasureEvalCurveMedianArgs {
        runner: eval_runner,
        scenario,
        depths,
        timeout: eval_timeout,
    });
    let cli_curve = bin_runner.map(|cli| {
        depths
            .iter()
            .map(|&d| {
                measure_depth_median(MeasureDepthMedianArgs {
                    runner: cli,
                    scenario,
                    depth: d,
                    timeout: cli_timeout,
                    warmup: 1,
                    samples: 3,
                })
                .expect("RscueBinaryRunner measurement should execute")
            })
            .collect::<Vec<_>>()
    });
    let go_curve = oracle.map(|go| {
        measure_curve_with_cutoff(MeasureCurveWithCutoffArgs {
            runner: go,
            scenario,
            depths,
            timeout: go_timeout,
        })
        .expect("GoCueOracle curve should execute")
    });

    eprintln!(
        "\n{}",
        format_scaling_table(FormatScalingTableArgs {
            scenario_id: scenario.id(),
            eval_curve: &eval_curve,
            cli_curve: cli_curve.as_deref(),
            go_curve: go_curve.as_deref()
        },)
    );

    assert_near_linear_curve(AssertNearLinearCurveArgs {
        runner: eval_runner,
        scenario,
        eval_curve: &eval_curve,
        cli_curve: cli_curve.as_deref(),
    });
    eval_curve
}

#[test]
fn cue_issues_export_parity_at_depth_4() {
    let eval_runner = RscueEvalRunner::new();
    let bin_runner = RscueBinaryRunner::discover();
    let go_oracle = GoCueOracle::discover();
    let oracle = go_oracle.bin_path().exists().then_some(&go_oracle);

    assert_scenario_export_parity(AssertScenarioExportParityArgs {
        scenario: &Issue4512FanInScenario,
        depth: 4,
        eval_runner: &eval_runner,
        bin_runner: bin_runner.as_ref(),
        oracle,
    });
    assert_scenario_export_parity(AssertScenarioExportParityArgs {
        scenario: &Issue4512EmbeddedScenario,
        depth: 4,
        eval_runner: &eval_runner,
        bin_runner: bin_runner.as_ref(),
        oracle,
    });
    assert_scenario_export_parity(AssertScenarioExportParityArgs {
        scenario: &Issue4512UnionScenario,
        depth: 4,
        eval_runner: &eval_runner,
        bin_runner: bin_runner.as_ref(),
        oracle,
    });
    assert_scenario_export_parity(AssertScenarioExportParityArgs {
        scenario: &Issue4513OrderScenario::forward(),
        depth: 4,
        eval_runner: &eval_runner,
        bin_runner: bin_runner.as_ref(),
        oracle,
    });
    assert_scenario_export_parity(AssertScenarioExportParityArgs {
        scenario: &Issue4513OrderScenario::reverse(),
        depth: 4,
        eval_runner: &eval_runner,
        bin_runner: bin_runner.as_ref(),
        oracle,
    });
    assert_scenario_export_parity(AssertScenarioExportParityArgs {
        scenario: &Issue4540InlineUnionScenario::inline(),
        depth: 4,
        eval_runner: &eval_runner,
        bin_runner: bin_runner.as_ref(),
        oracle,
    });
    assert_scenario_export_parity(AssertScenarioExportParityArgs {
        scenario: &Issue4540InlineUnionScenario::inline_reversed(),
        depth: 4,
        eval_runner: &eval_runner,
        bin_runner: bin_runner.as_ref(),
        oracle,
    });
    assert_scenario_export_parity(AssertScenarioExportParityArgs {
        scenario: &Issue4540InlineUnionScenario::named(),
        depth: 4,
        eval_runner: &eval_runner,
        bin_runner: bin_runner.as_ref(),
        oracle,
    });
}

#[expect(
    clippy::similar_names,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn run_all_scaling_curves() {
    let eval_runner = RscueEvalRunner::new();
    let bin_runner = RscueBinaryRunner::discover();
    let go_oracle = GoCueOracle::discover();
    let oracle = go_oracle.bin_path().exists().then_some(&go_oracle);

    // #4512: fan-in (4..40), embedded (4..40), union (4..30)
    run_and_check_scenario(RunAndCheckScenarioArgs {
        scenario: &Issue4512FanInScenario,
        depths: ISSUE_4512_CHAIN_DEPTHS,
        eval_runner: &eval_runner,
        bin_runner: bin_runner.as_ref(),
        oracle,
    });
    run_and_check_scenario(RunAndCheckScenarioArgs {
        scenario: &Issue4512EmbeddedScenario,
        depths: ISSUE_4512_CHAIN_DEPTHS,
        eval_runner: &eval_runner,
        bin_runner: bin_runner.as_ref(),
        oracle,
    });
    run_and_check_scenario(RunAndCheckScenarioArgs {
        scenario: &Issue4512UnionScenario,
        depths: ISSUE_4512_UNION_DEPTHS,
        eval_runner: &eval_runner,
        bin_runner: bin_runner.as_ref(),
        oracle,
    });

    // #4513: forward vs reverse order (8..50)
    let fwd_4513 = run_and_check_scenario(RunAndCheckScenarioArgs {
        scenario: &Issue4513OrderScenario::forward(),
        depths: ISSUE_4513_ORDER_DEPTHS,
        eval_runner: &eval_runner,
        bin_runner: bin_runner.as_ref(),
        oracle,
    });
    let rev_4513 = run_and_check_scenario(RunAndCheckScenarioArgs {
        scenario: &Issue4513OrderScenario::reverse(),
        depths: ISSUE_4513_ORDER_DEPTHS,
        eval_runner: &eval_runner,
        bin_runner: bin_runner.as_ref(),
        oracle,
    });

    let fwd_d50 = fwd_4513.last().unwrap().elapsed_ms;
    let rev_d50 = rev_4513.last().unwrap().elapsed_ms;
    let order_floor = if cfg!(debug_assertions) { 3.0 } else { 0.5 };
    let order_ratio = fwd_d50 / rev_d50.max(order_floor);
    assert!(
        order_ratio <= 4.0,
        "4513 forward/reverse parity ratio too high at d=50: forward={fwd_d50:.2}ms vs reverse={rev_d50:.2}ms"
    );

    // #4540: inline, inline-rev, named control (4..100)
    let inline_4540 = run_and_check_scenario(RunAndCheckScenarioArgs {
        scenario: &Issue4540InlineUnionScenario::inline(),
        depths: ISSUE_4540_DEPTHS,
        eval_runner: &eval_runner,
        bin_runner: bin_runner.as_ref(),
        oracle,
    });
    let inline_rev_4540 = run_and_check_scenario(RunAndCheckScenarioArgs {
        scenario: &Issue4540InlineUnionScenario::inline_reversed(),
        depths: ISSUE_4540_DEPTHS,
        eval_runner: &eval_runner,
        bin_runner: bin_runner.as_ref(),
        oracle,
    });
    let named_4540 = run_and_check_scenario(RunAndCheckScenarioArgs {
        scenario: &Issue4540InlineUnionScenario::named(),
        depths: ISSUE_4540_DEPTHS,
        eval_runner: &eval_runner,
        bin_runner: bin_runner.as_ref(),
        oracle,
    });

    let inline_d100 = inline_4540.last().unwrap().elapsed_ms;
    let inline_rev_d100 = inline_rev_4540.last().unwrap().elapsed_ms;
    let named_d100 = named_4540.last().unwrap().elapsed_ms;
    let floor_4540 = if cfg!(debug_assertions) { 3.0 } else { 0.5 };
    assert!(
        inline_d100 / named_d100.max(floor_4540) <= 4.0,
        "4540 inline vs named ratio too high at d=100: inline={inline_d100:.2}ms vs named={named_d100:.2}ms"
    );
    assert!(
        inline_rev_d100 / named_d100.max(floor_4540) <= 4.0,
        "4540 inline-rev vs named ratio too high at d=100: inline_rev={inline_rev_d100:.2}ms vs named={named_d100:.2}ms"
    );
}

#[test]
fn cue_issues_scaling_4512_4513_4540() {
    if cfg!(debug_assertions) {
        // Cargo's default test-runner thread stack (2 MiB) is smaller than the CLI main
        // thread (8 MiB) for unoptimized debug frames on small (<1 KiB) deep-chain inputs.
        std::thread::Builder::new()
            .name("cue_issues_scaling_debug".to_string())
            .stack_size(32 * 1024 * 1024)
            .spawn(run_all_scaling_curves)
            .expect("spawn scaling test thread")
            .join()
            .expect("scaling test panicked");
    } else {
        run_all_scaling_curves();
    }
}

#[test]
fn cue_issue_4548_let_conflicts_all_rejected() {
    let suite = Issue4548LetConflictSuite::new();
    let eval_runner = RscueEvalRunner::new();
    let bin_runner = RscueBinaryRunner::discover();
    let go_oracle = GoCueOracle::discover();
    let oracle = go_oracle.bin_path().exists().then_some(&go_oracle);

    let eval_results = suite
        .run_all(&eval_runner)
        .expect("4548 eval suite should execute");
    let cli_results = bin_runner
        .as_ref()
        .map(|cli| suite.run_all(cli).expect("4548 cli suite should execute"));
    let go_results = oracle.map(|go| suite.run_all(go).expect("4548 go suite should execute"));

    eprintln!("\n=== cue-lang/cue #4548 let-conflict suite (11 cases) ===");
    eprintln!(
        "  {:18} | {:14} | {:14} | {:18}",
        "Case", "rscue-evaluator", "rscue-cli", "go-cue v0.18.0"
    );
    eprintln!("  {:-<18}-+-{:-<14}-+-{:-<14}-+-{:-<18}", "", "", "", "");

    for (idx, res) in eval_results.iter().enumerate() {
        let cli_status = cli_results.as_ref().map_or("-", |v| {
            if v[idx].rejected_with_conflict {
                "REJECT (ok)"
            } else {
                "PASS/OTHER"
            }
        });
        let go_status = go_results.as_ref().map_or("-", |v| {
            if v[idx].rejected_with_conflict {
                "REJECT (ok)"
            } else if v[idx].outcome.passed {
                "PASS (BUG)"
            } else {
                "OTHER ERR"
            }
        });
        eprintln!(
            "  {:18} | {:14} | {:14} | {:18}",
            res.case.filename,
            if res.rejected_with_conflict {
                "REJECT (ok)"
            } else {
                "FAILED"
            },
            cli_status,
            go_status
        );

        assert!(
            res.rejected_with_conflict,
            "rscue-evaluator must reject {} with 'conflicting values', got passed={}, stderr={:?}, reason={:?}",
            res.case.filename, res.outcome.passed, res.outcome.stderr, res.outcome.failure_reason
        );
        if let Some(ref cli) = cli_results {
            assert!(
                cli[idx].rejected_with_conflict,
                "rscue-cli must reject {} with 'conflicting values', got passed={}, stderr={:?}",
                cli[idx].case.filename, cli[idx].outcome.passed, cli[idx].outcome.stderr
            );
        }
    }

    // Also verify `cue eval` and `cue vet -c` on `compare.cue` per #4548
    for extra in suite.compare_extra_commands() {
        let eval_res = suite
            .run_single(&eval_runner, extra)
            .expect("compare extra command should run");
        assert!(
            eval_res.rejected_with_conflict,
            "rscue-evaluator must reject {} with 'conflicting values', got {:?}",
            extra.id, eval_res.outcome
        );
        if let Some(ref cli) = bin_runner {
            let cli_res = suite
                .run_single(cli, extra)
                .expect("compare extra command on CLI should run");
            assert!(
                cli_res.rejected_with_conflict,
                "rscue-cli must reject {} with 'conflicting values', got {:?}",
                extra.id, cli_res.outcome
            );
        }
    }
}
