//! A name is one task. Two definitions that end up under the same name are
//! refused before anything runs, because whichever one a dependency reached
//! would be a matter of chance, and a successful run of the wrong command is
//! worse than a refused one.
use std::error::Error;
use std::fs;
use std::process::{Command, Output};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const AMBIGUOUS: &str = r#"package cuenv

name: "task-name-ambiguity"
tasks: {
	"build.lib": {
		command: "sh"
		args: ["-c", "echo literal >> marker"]
		hermetic: false
	}
	build: {
		type: "group"
		lib: {
			command: "sh"
			args: ["-c", "echo nested >> marker"]
			hermetic: false
		}
	}
	finish: {
		command: "sh"
		args: ["-c", "echo finished >> marker"]
		hermetic: false
		dependsOn: ["build.lib"]
	}
}
"#;

const UNAMBIGUOUS: &str = r#"package cuenv

name: "task-name-clean"
tasks: {
	simple: {
		command: "echo"
		args: ["simple"]
		hermetic: false
	}
	nested: {
		type: "group"
		one: {
			command: "echo"
			args: ["one"]
			hermetic: false
		}
	}
}
"#;

fn module(project: &str) -> TestResult<tempfile::TempDir> {
    let directory = tempfile::tempdir()?;
    fs::create_dir(directory.path().join("cue.mod"))?;
    fs::write(
        directory.path().join("cue.mod/module.cue"),
        "module: \"example.com/task-name-ambiguity\"\nlanguage: version: \"v0.18.0\"\n",
    )?;
    fs::write(directory.path().join("env.cue"), project)?;
    Ok(directory)
}

fn run(directory: &tempfile::TempDir, arguments: &[&str]) -> TestResult<Output> {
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
fn two_tasks_under_one_name_run_nothing() -> TestResult {
    let directory = module(AMBIGUOUS)?;
    for arguments in [&["task", "finish"][..], &["task", "build.lib"], &["task"]] {
        let output = run(&directory, arguments)?;
        let text = text(&output);
        assert!(!output.status.success(), "{arguments:?}: {text}");
        assert!(
            text.contains("'build.lib' is ambiguous"),
            "{arguments:?}: {text}"
        );
        assert!(
            !directory.path().join("marker").exists(),
            "{arguments:?} ran a command: {text}"
        );
    }
    Ok(())
}

#[test]
fn a_name_that_is_not_one_is_refused_the_same_way_everywhere() -> TestResult {
    let directory = module(UNAMBIGUOUS)?;
    for name in ["nested..one", "simple.", ".simple", " simple"] {
        for flags in [&[][..], &["--help"], &["--dry-run"]] {
            let mut arguments = vec!["task", name];
            arguments.extend_from_slice(flags);
            let output = run(&directory, &arguments)?;
            assert!(
                !output.status.success(),
                "{arguments:?} was accepted: {}",
                text(&output)
            );
        }
    }
    for name in ["simple", "nested.one", "nested:one"] {
        let output = run(&directory, &["task", name])?;
        assert!(output.status.success(), "{name}: {}", text(&output));
    }
    Ok(())
}
