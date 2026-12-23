//! Task parameters when nothing, or not everything, is supplied: a required
//! parameter that is missing is an error before the task runs, and a default
//! applies, whether the command line gives no argument at all or only some.
use std::error::Error;
use std::fs;
use std::process::{Command, Output};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const PROJECT: &str = r#"package cuenv

name: "task-arguments"
tasks: {
	greet: {
		command: "sh"
		args: ["-c", "echo name=$1 greeting=$2 flag=$3", "sh", "{{0}}", "{{1}}", "{{flag}}"]
		hermetic: false
		params: {
			positional: [{required: true, description: "who to greet"}, {default: "hello"}]
			flag: {default: "dflt"}
		}
	}
	defaults: {
		command: "sh"
		args: ["-c", "echo greeting=$1 flag=$2", "sh", "{{0}}", "{{flag}}"]
		hermetic: false
		params: {
			positional: [{default: "hello"}]
			flag: {default: "dflt"}
		}
	}
	plain: {
		command: "sh"
		args: ["-c", "echo plain-ran"]
		hermetic: false
	}
}
"#;

fn run(arguments: &[&str]) -> TestResult<Output> {
    let directory = tempfile::tempdir()?;
    fs::create_dir(directory.path().join("cue.mod"))?;
    fs::write(
        directory.path().join("cue.mod/module.cue"),
        "module: \"example.com/task-arguments\"\nlanguage: version: \"v0.18.0\"\n",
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
fn a_missing_required_argument_is_an_error_when_no_argument_is_given() -> TestResult {
    let output = run(&["task", "greet"])?;
    let text = text(&output);
    assert!(!output.status.success(), "{text}");
    assert!(text.contains("Missing required argument"), "{text}");
    assert!(
        !text.contains("{{0}}"),
        "the task must not run with a placeholder: {text}"
    );
    Ok(())
}

#[test]
fn defaults_apply_when_no_argument_is_given() -> TestResult {
    let output = run(&["task", "defaults"])?;
    let text = text(&output);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("greeting=hello flag=dflt"), "{text}");
    Ok(())
}

#[test]
fn a_supplied_argument_replaces_its_default_and_the_rest_keep_theirs() -> TestResult {
    let output = run(&["task", "greet", "bob"])?;
    let text = text(&output);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("name=bob greeting=hello flag=dflt"), "{text}");
    Ok(())
}

#[test]
fn a_task_without_params_still_runs_with_no_argument() -> TestResult {
    let output = run(&["task", "plain"])?;
    assert!(output.status.success(), "{}", text(&output));
    assert!(text(&output).contains("plain-ran"), "{}", text(&output));
    Ok(())
}
