//! A pipeline task is the same task however CUE spells the reference to it:
//! `_t."a-b"` and `_t["a-b"]` name one field.

use std::error::Error;
use std::fs;
use std::process::Command;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

#[test]
fn an_index_reference_names_the_same_task_as_a_selector() -> TestResult {
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    fs::create_dir(root.join("cue.mod"))?;
    fs::write(
        root.join("cue.mod/module.cue"),
        "module: \"test.example/spelling\"\nlanguage: version: \"v0.18.0\"\n",
    )?;
    fs::write(
        root.join("env.cue"),
        r#"package cuenv
name: "spelling"
let _t = tasks
ci: pipelines: dotted: tasks: [_t."qa-test"]
ci: pipelines: indexed: tasks: [_t["qa-test"]]
ci: pipelines: mixed: tasks: [_t["qa-test"], _t.plain]
tasks: {
	"qa-test": {hermetic: false, command: "echo", args: ["qa"]}
	plain: {hermetic: false, command: "echo", args: ["plain"]}
}
"#,
    )?;
    for (pipeline, expected) in [
        ("dotted", "qa-test\n"),
        ("indexed", "qa-test\n"),
        ("mixed", "plain\nqa-test\n"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_cuenv"))
            .current_dir(root)
            .env("HOME", root.join(".test-home"))
            .env("CUENV_CACHE_DIR", root.join(".test-home/cache"))
            .env_remove("GITHUB_ACTIONS")
            .env_remove("BUILDKITE")
            .args([
                "ci",
                "--pipeline",
                pipeline,
                "--all",
                "--dry-run",
                "--plan-format",
                "lines",
            ])
            .output()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{pipeline}: {stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            stdout.ends_with(expected),
            "{pipeline}: expected the plan to end with {expected:?}, got {stdout:?}"
        );
    }
    Ok(())
}
