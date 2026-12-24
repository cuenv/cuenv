//! `cuenv audit` must evaluate every project under `examples/` and never
//! report one as not evaluated. This guards the evaluation path audit uses
//! (it must share the pipeline `cuenv env print`/`cuenv task` use, which
//! enriches `dependsOn` references) rather than calling the CUE engine
//! directly, and the `cuenv.lock` providers the examples pin staying synced.
//!
//! Evaluation has side effects (AutoSync writes `scripts.gen.cue` and updates
//! `.gitignore`), so this copies the module into its own directory rather
//! than running in the real repo checkout: another test evaluating the same
//! `examples/` tree concurrently (`examples_dag_tests`) made this flaky under
//! full nextest parallelism when both wrote to the same shared files.

mod examples_module_support;

use cuenv::commands::audit::{AuditOptions, execute_audit};
use examples_module_support::TestResult;

#[test]
fn every_example_project_is_evaluated() -> TestResult {
    let directory = examples_module_support::isolated_examples_module()?;
    let original_dir = std::env::current_dir()?;
    std::env::set_current_dir(directory.path())?;

    let outcome = execute_audit(AuditOptions {
        path: None,
        package: "examples",
        json_output: true,
    });

    std::env::set_current_dir(original_dir)?;

    let outcome = outcome.expect("cuenv audit should succeed over examples/");
    assert!(
        !outcome.any_not_evaluated,
        "every example project must evaluate cleanly: {}",
        outcome.output
    );

    let report: serde_json::Value = serde_json::from_str(&outcome.output)?;
    let evaluated = report["evaluated"]
        .as_array()
        .expect("evaluated should be an array");
    assert!(
        !evaluated.is_empty(),
        "expected at least one evaluated example project"
    );
    Ok(())
}
