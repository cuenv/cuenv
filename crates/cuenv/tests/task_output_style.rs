//! How `cuenv task` prints a task's output: `--output-style` and the task's
//! own `outputStyle`. The style changes what the terminal shows and nothing
//! else, so the JSON event stream must not change with it.
use std::error::Error;
use std::fs;
use std::process::{Command, Output};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const PROJECT: &str = r#"package cuenv

name: "output-style"
tasks: {
	pass: {
		command: "sh"
		args: ["-c", "echo pass-li''ne; echo pass-er''ror >&2"]
		hermetic: false
	}
	fail: {
		command: "sh"
		args: ["-c", "echo fail-li''ne; echo fail-er''ror >&2; exit 3"]
		hermetic: false
	}
	quiet: {
		command: "sh"
		args: ["-c", "echo quiet-li''ne"]
		hermetic: false
		outputStyle: "none"
	}
	held: {
		command: "sh"
		args: ["-c", "echo held-li''ne"]
		hermetic: false
		outputStyle: "onFailure"
	}
}
"#;

fn run(arguments: &[&str]) -> TestResult<Output> {
    let directory = tempfile::tempdir()?;
    fs::create_dir(directory.path().join("cue.mod"))?;
    fs::write(
        directory.path().join("cue.mod/module.cue"),
        "module: \"example.com/output-style\"\nlanguage: version: \"v0.18.0\"\n",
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
fn a_task_streams_by_default() -> TestResult {
    let output = run(&["task", "pass"])?;
    assert!(output.status.success(), "{}", text(&output));
    let text = text(&output);
    assert!(
        text.contains("pass-line") && text.contains("pass-error"),
        "{text}"
    );
    assert!(!text.contains("[pass] output"), "{text}");
    Ok(())
}

#[test]
fn buffer_prints_the_output_as_one_block_under_a_header() -> TestResult {
    let output = run(&["task", "pass", "--output-style", "buffer"])?;
    assert!(output.status.success(), "{}", text(&output));
    let text = text(&output);
    assert!(text.contains("> [pass] output"), "{text}");
    assert!(
        text.contains("pass-line") && text.contains("pass-error"),
        "{text}"
    );
    Ok(())
}

#[test]
fn on_failure_prints_nothing_for_a_task_that_passes() -> TestResult {
    let output = run(&["task", "pass", "--output-style", "onFailure"])?;
    assert!(output.status.success(), "{}", text(&output));
    let text = text(&output);
    assert!(
        !text.contains("pass-line") && !text.contains("pass-error"),
        "{text}"
    );
    Ok(())
}

#[test]
fn on_failure_prints_the_output_of_a_task_that_fails() -> TestResult {
    let output = run(&["task", "fail", "--output-style", "onFailure"])?;
    assert!(!output.status.success());
    let text = text(&output);
    assert!(text.contains("> [fail] output"), "{text}");
    assert!(
        text.contains("fail-line") && text.contains("fail-error"),
        "{text}"
    );
    Ok(())
}

#[test]
fn none_prints_nothing() -> TestResult {
    let output = run(&["task", "pass", "--output-style", "none"])?;
    assert!(output.status.success(), "{}", text(&output));
    let text = text(&output);
    assert!(
        !text.contains("pass-line") && !text.contains("pass-error"),
        "{text}"
    );
    Ok(())
}

#[test]
fn a_task_can_choose_its_own_style() -> TestResult {
    let quiet = run(&["task", "quiet"])?;
    assert!(quiet.status.success(), "{}", text(&quiet));
    assert!(!text(&quiet).contains("quiet-line"), "{}", text(&quiet));

    let held = run(&["task", "held"])?;
    assert!(held.status.success(), "{}", text(&held));
    assert!(!text(&held).contains("held-line"), "{}", text(&held));
    Ok(())
}

#[test]
fn the_flag_wins_over_the_task() -> TestResult {
    let output = run(&["task", "quiet", "--output-style", "stream"])?;
    assert!(output.status.success(), "{}", text(&output));
    assert!(text(&output).contains("quiet-line"), "{}", text(&output));
    Ok(())
}

#[test]
fn the_json_events_do_not_depend_on_the_style() -> TestResult {
    let lines = |arguments: &[&str]| -> TestResult<Vec<String>> {
        let output = run(arguments)?;
        assert!(output.status.success(), "{}", text(&output));
        let events = String::from_utf8_lossy(&output.stdout);
        Ok(events
            .lines()
            .filter(|line| line.contains("pass-line"))
            .map(str::to_owned)
            .collect())
    };
    let streamed = lines(&["--json", "task", "pass"])?;
    assert!(!streamed.is_empty(), "the output event is missing");
    for style in ["buffer", "onFailure", "none"] {
        assert_eq!(
            lines(&["--json", "task", "pass", "--output-style", style])?.len(),
            streamed.len(),
            "{style}"
        );
    }
    Ok(())
}
