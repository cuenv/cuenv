//! `cuenv audit` must evaluate every project under `examples/` and never
//! report one as not evaluated. This guards the evaluation path audit uses
//! (it must share the pipeline `cuenv env print`/`cuenv task` use, which
//! enriches `dependsOn` references) rather than calling the CUE engine
//! directly, and the `cuenv.lock` providers the examples pin staying synced.

use cuenv::commands::audit::{AuditOptions, execute_audit};
use std::path::Path;

#[test]
fn every_example_project_is_evaluated() {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let repo_root = Path::new(manifest_dir)
        .parent()
        .and_then(Path::parent)
        .expect("failed to find project root");
    let original_dir = std::env::current_dir().expect("current dir");
    std::env::set_current_dir(repo_root).expect("chdir to repo root");

    let outcome = execute_audit(AuditOptions {
        path: None,
        package: "examples",
        json_output: true,
    });

    std::env::set_current_dir(original_dir).expect("restore current dir");

    let outcome = outcome.expect("cuenv audit should succeed over examples/");
    assert!(
        !outcome.any_not_evaluated,
        "every example project must evaluate cleanly: {}",
        outcome.output
    );

    let report: serde_json::Value =
        serde_json::from_str(&outcome.output).expect("audit JSON output should parse");
    let evaluated = report["evaluated"]
        .as_array()
        .expect("evaluated should be an array");
    assert!(
        !evaluated.is_empty(),
        "expected at least one evaluated example project"
    );
}
