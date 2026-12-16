//! Cooperative cancellation of evaluation.

use std::time::{Duration, Instant};

use rscue_core::CancelToken;
use rscue_evaluator::{CueEvaluator, EvalError, EvalOptions};

/// A small source whose evaluation is nonetheless long: a comprehension over the
/// square of a list, so time goes to evaluation rather than to parsing.
const HEAVY_SOURCE: &str = r#"package heavy

import "list"

xs: list.Range(0, 3000, 1)
pairs: [for x in xs for y in xs {x + y}]
"#;

fn options_with(cancel: &CancelToken) -> EvalOptions {
    EvalOptions {
        cancel: cancel.clone(),
        ..EvalOptions::default()
    }
}

#[test]
fn already_cancelled_evaluation_does_no_work() {
    let cancel = CancelToken::new();
    cancel.cancel();
    let started = Instant::now();
    let result = CueEvaluator::new().eval_source(HEAVY_SOURCE, &options_with(&cancel));
    assert!(matches!(result, Err(EvalError::Cancelled)));
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn cancelling_mid_evaluation_stops_it_promptly() {
    let source = HEAVY_SOURCE;
    let cancel = CancelToken::new();
    let options = options_with(&cancel);

    let canceller = {
        let cancel = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            cancel.cancel();
            Instant::now()
        })
    };
    let result = CueEvaluator::new().eval_source(source, &options);
    let returned = Instant::now();
    let cancelled_at = canceller.join().unwrap();

    // An evaluation that finished before the cancellation would be `Ok`.
    assert!(matches!(result, Err(EvalError::Cancelled)), "{result:?}");
    let latency = returned.saturating_duration_since(cancelled_at);
    assert!(
        latency < Duration::from_secs(2),
        "evaluation kept running {latency:?} after it was cancelled"
    );
}

#[test]
fn uncancelled_token_does_not_change_the_result() {
    let cancel = CancelToken::new();
    let output = CueEvaluator::new()
        .eval_source("package p\na: 1\nb: a + 1\n", &options_with(&cancel))
        .expect("evaluates");
    assert!(!cancel.is_cancelled());
    assert_eq!(output.diagnostics.len(), 0);
}
