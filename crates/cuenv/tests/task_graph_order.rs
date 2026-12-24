//! The order a task graph runs in is the order its edges say, whichever way
//! the tasks were reached: a step that is a group is finished before the
//! next step starts, a group's own dependencies come before every child of
//! it, and a failure holds back everything that waits for the failed task,
//! whether it waits for it by name or through a group or a sequence.
use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const PROJECT: &str = r#"package cuenv

name: "task-graph-order"
tasks: {
	// A sequence whose first step is a group: both of its tasks must be
	// done before `tail` starts.
	seq: [
		{
			type: "group"
			slow: {
				command: "sh"
				args: ["-c", "sleep 0.6; echo done > slow.marker"]
				hermetic: false
			}
			quick: {
				command: "sh"
				args: ["-c", "echo done > quick.marker"]
				hermetic: false
			}
		},
		{
			command: "sh"
			args: ["-c", "echo tail-saw=$(cat slow.marker)"]
			hermetic: false
		},
	]
	afterSeq: {
		command: "echo"
		args: ["afterSeq"]
		hermetic: false
		dependsOn: ["seq"]
	}

	// A group that needs `pre`, asked for by its own name and by a child's.
	pre: {
		command: "sh"
		args: ["-c", "sleep 0.3; echo ready > pre.marker"]
		hermetic: false
	}
	grp: {
		type: "group"
		dependsOn: ["pre"]
		a: {
			command: "sh"
			args: ["-c", "echo a-saw=$(cat pre.marker)"]
			hermetic: false
		}
		b: {
			command: "sh"
			args: ["-c", "echo b-saw=$(cat pre.marker)"]
			hermetic: false
		}
	}
	both: {
		command: "echo"
		args: ["both"]
		hermetic: false
		dependsOn: ["grp", "grp.a"]
	}
	bothReversed: {
		command: "echo"
		args: ["bothReversed"]
		hermetic: false
		dependsOn: ["grp.a", "grp"]
	}

	// A failing child of a group and of a sequence.
	failingGroup: {
		type: "group"
		bad: {
			command: "sh"
			args: ["-c", "exit 17"]
			hermetic: false
		}
		good: {
			command: "echo"
			args: ["good"]
			hermetic: false
		}
	}
	afterGroup: {
		command: "sh"
		args: ["-c", "echo ran > afterGroup.marker"]
		hermetic: false
		dependsOn: ["failingGroup"]
	}
	failingSequence: [
		{command: "sh", args: ["-c", "exit 17"], hermetic: false},
		{command: "sh", args: ["-c", "echo ran > tail.marker"], hermetic: false},
	]
	afterSequence: {
		command: "sh"
		args: ["-c", "echo ran > afterSequence.marker"]
		hermetic: false
		dependsOn: ["failingSequence"]
	}
	// Children that must not overlap: each takes a lock directory and fails
	// when its sibling holds it. The group says one at a time.
	exclusive: {
		type: "group"
		maxConcurrency: 1
		one: {
			command: "sh"
			args: ["-c", "mkdir lock && sleep 0.5 && rmdir lock && echo one"]
			hermetic: false
		}
		two: {
			command: "sh"
			args: ["-c", "mkdir lock && sleep 0.5 && rmdir lock && echo two"]
			hermetic: false
		}
		three: {
			command: "sh"
			args: ["-c", "mkdir lock && sleep 0.5 && rmdir lock && echo three"]
			hermetic: false
		}
	}
	afterExclusive: {
		command: "echo"
		args: ["afterExclusive"]
		hermetic: false
		dependsOn: ["exclusive"]
	}
	unrelated: {
		command: "sh"
		args: ["-c", "echo ran > unrelated.marker"]
		hermetic: false
	}
	everything: {
		command: "echo"
		args: ["everything"]
		hermetic: false
		dependsOn: ["afterGroup", "afterSequence", "unrelated"]
	}
}
"#;

struct Module {
    directory: tempfile::TempDir,
}

impl Module {
    fn new() -> TestResult<Self> {
        let directory = tempfile::tempdir()?;
        fs::create_dir(directory.path().join("cue.mod"))?;
        fs::write(
            directory.path().join("cue.mod/module.cue"),
            "module: \"example.com/task-graph-order\"\nlanguage: version: \"v0.18.0\"\n",
        )?;
        fs::write(directory.path().join("env.cue"), PROJECT)?;
        Ok(Self { directory })
    }

    fn run(&self, arguments: &[&str]) -> TestResult<Output> {
        Ok(Command::new(env!("CARGO_BIN_EXE_cuenv"))
            .args(arguments)
            .current_dir(self.directory.path())
            .env("HOME", self.directory.path().join(".test-home"))
            .env(
                "CUENV_CACHE_DIR",
                self.directory.path().join(".test-home/cache"),
            )
            .output()?)
    }

    fn exists(&self, name: &str) -> bool {
        Path::new(self.directory.path()).join(name).exists()
    }
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn a_step_that_is_a_group_finishes_before_the_next_step() -> TestResult {
    let module = Module::new()?;
    let output = module.run(&["task", "afterSeq"])?;
    let text = text(&output);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("tail-saw=done"), "{text}");
    Ok(())
}

#[test]
fn a_group_dependency_comes_before_every_child_however_it_is_named() -> TestResult {
    let module = Module::new()?;
    for task in ["both", "bothReversed"] {
        let output = module.run(&["task", task])?;
        let text = text(&output);
        assert!(output.status.success(), "{task}: {text}");
        assert!(text.contains("a-saw=ready"), "{task}: {text}");
        assert!(text.contains("b-saw=ready"), "{task}: {text}");
        fs::remove_file(module.directory.path().join("pre.marker"))?;
    }
    Ok(())
}

#[test]
fn a_failed_group_child_holds_back_what_waits_for_the_group() -> TestResult {
    let module = Module::new()?;
    let output = module.run(&["task", "everything", "--continue-on-error"])?;
    let text = text(&output);
    assert!(!output.status.success(), "{text}");
    assert!(
        !module.exists("afterGroup.marker"),
        "a task that waits for the group ran after one of its children failed: {text}"
    );
    assert!(
        !module.exists("tail.marker"),
        "a step ran after the step before it failed: {text}"
    );
    assert!(
        !module.exists("afterSequence.marker"),
        "a task that waits for the sequence ran after a step failed: {text}"
    );
    assert!(
        module.exists("unrelated.marker"),
        "work that waits for nothing that failed still runs: {text}"
    );
    Ok(())
}

#[test]
fn a_groups_concurrency_limit_holds_when_a_task_depends_on_the_group() -> TestResult {
    let module = Module::new()?;
    for task in ["exclusive", "afterExclusive"] {
        let output = module.run(&["task", task])?;
        let text = text(&output);
        assert!(
            output.status.success(),
            "{task}: children overlapped: {text}"
        );
        assert!(!module.exists("lock"), "{task}: {text}");
    }
    Ok(())
}
