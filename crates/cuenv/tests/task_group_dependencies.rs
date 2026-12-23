//! A group runs its children together, except that a child waits for the
//! sibling it depends on, as the dry run's plan says it does.
use std::error::Error;
use std::fs;
use std::process::{Command, Output};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const PROJECT: &str = r#"package cuenv

name: "task-group-dependencies"
tasks: {
	grp: {
		type: "group"
		slow: {
			command: "sh"
			args: ["-c", "sleep 0.5; echo built > marker"]
			hermetic: false
		}
		after: {
			command: "sh"
			args: ["-c", "echo saw=$(cat marker)"]
			hermetic: false
			dependsOn: ["grp.slow"]
		}
	}
}
"#;

fn run(arguments: &[&str]) -> TestResult<Output> {
    let directory = tempfile::tempdir()?;
    fs::create_dir(directory.path().join("cue.mod"))?;
    fs::write(
        directory.path().join("cue.mod/module.cue"),
        "module: \"example.com/task-group-dependencies\"\nlanguage: version: \"v0.18.0\"\n",
    )?;
    fs::write(directory.path().join("env.cue"), PROJECT)?;
    Ok(Command::new(env!("CARGO_BIN_EXE_cuenv"))
        .args(arguments)
        .current_dir(directory.path())
        .env("HOME", directory.path().join(".test-home"))
        .env("CUENV_CACHE_DIR", directory.path().join(".test-home/cache"))
        .output()?)
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn the_dry_run_plans_the_dependency_and_the_run_keeps_to_it() -> TestResult {
    let plan = run(&["task", "--dry-run", "grp"])?;
    let plan = text(&plan);
    let slow = plan.find("grp.slow").ok_or("the plan names grp.slow")?;
    let after = plan.rfind("grp.after").ok_or("the plan names grp.after")?;
    assert!(slow < after, "{plan}");

    let output = run(&["task", "grp"])?;
    let text = text(&output);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("saw=built"), "{text}");
    Ok(())
}
