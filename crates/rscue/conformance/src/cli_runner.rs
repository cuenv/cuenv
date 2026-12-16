//! Fixture staging and execution shared by the conformance CLI runners.

use std::io;
use std::path::{Component, Path};
use std::process::Command;
use std::time::Duration;

use rscue_core::diag::Diagnostic;
use rscue_core::span::Span;
use tempfile::TempDir;

use crate::runner::{
    CaseOutcome, CaseSource, ConformanceError, CueCommand, TestCaseInput, exec_command_with_timeout,
};

pub fn run_cli_case(
    bin: &Path,
    case: &TestCaseInput,
    timeout: Option<Duration>,
) -> Result<(CaseOutcome, bool), ConformanceError> {
    let fixture;
    let archive_target;
    let (work_dir, target) = match &case.source {
        CaseSource::DiskTarget { work_dir, target } => (work_dir.as_path(), target.as_str()),
        CaseSource::Txtar { archive, .. } => {
            fixture = stage_fixture(
                "rscue-txtar-",
                archive
                    .input_files()
                    .map(|file| (file.name.as_str(), file.data.as_str())),
            )?;
            archive_target = archive.cli_target();
            (fixture.path(), archive_target.as_str())
        }
        CaseSource::InlineFiles { files, target, .. } => {
            fixture = stage_fixture(
                "rscue-inline-",
                files
                    .iter()
                    .map(|(name, data)| (name.as_str(), data.as_str())),
            )?;
            (fixture.path(), target.as_str())
        }
    };
    invoke_cli(InvokeCliArgs {
        bin,
        work_dir,
        command: case.command,
        target,
        extra_args: &case.extra_args,
        timeout,
    })
}

fn stage_fixture<'a>(
    prefix: &str,
    files: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> io::Result<TempDir> {
    let fixture = tempfile::Builder::new().prefix(prefix).tempdir()?;
    for (name, contents) in files {
        let path = Path::new(name);
        if !path
            .components()
            .any(|part| matches!(part, Component::Normal(_)))
            || path
                .components()
                .any(|part| !matches!(part, Component::CurDir | Component::Normal(_)))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid fixture path {name:?}"),
            ));
        }
        let path = fixture.path().join(path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, contents)?;
    }
    Ok(fixture)
}

struct InvokeCliArgs<'a0, 'a1, 'a2, 'a3> {
    bin: &'a0 Path,
    work_dir: &'a1 Path,
    command: CueCommand,
    target: &'a2 str,
    extra_args: &'a3 [String],
    timeout: Option<Duration>,
}

fn invoke_cli(
    InvokeCliArgs {
        bin,
        work_dir,
        command,
        target,
        extra_args,
        timeout,
    }: InvokeCliArgs<'_, '_, '_, '_>,
) -> Result<(CaseOutcome, bool), ConformanceError> {
    let mut cmd = Command::new(bin);
    cmd.current_dir(work_dir);
    cmd.args(command.cue_cli_args());
    for arg in extra_args {
        cmd.arg(arg);
    }
    if !target.is_empty() {
        cmd.arg(target);
    }

    let exec = exec_command_with_timeout(&mut cmd, timeout)?;
    let mut diagnostics = Vec::new();
    if !exec.passed && !exec.stderr.trim().is_empty() {
        diagnostics.push(Diagnostic::error(
            Span::dummy(),
            exec.stderr.trim().to_string(),
        ));
    }
    let failure_reason = if exec.timed_out {
        let ms = timeout.map_or(exec.elapsed_ms, |d| d.as_secs_f64() * 1000.0);
        Some(format!("timed out after {ms:.0} ms"))
    } else {
        (!exec.passed).then(|| {
            exec.stderr
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("non-zero exit code")
                .trim()
                .to_string()
        })
    };

    Ok((
        CaseOutcome {
            passed: exec.passed,
            skipped: false,
            exit_code: exec.exit_code,
            stdout: exec.stdout,
            stderr: exec.stderr,
            elapsed_ms: exec.elapsed_ms,
            diagnostics,
            failure_reason,
        },
        exec.timed_out,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::{TestCaseInputDiskArgs, TestCaseInputTxtarArgs};
    use crate::txtar::TxtarArchive;

    #[test]
    fn concurrent_fixtures_are_isolated_and_cleaned_up() {
        let fixtures = std::thread::scope(|scope| {
            let left = scope.spawn(|| stage_fixture("rscue-test-", [("dir/file.cue", "a: 1")]));
            let right = scope.spawn(|| stage_fixture("rscue-test-", [("dir/file.cue", "a: 2")]));
            [
                left.join().unwrap().unwrap(),
                right.join().unwrap().unwrap(),
            ]
        });
        let paths = fixtures
            .each_ref()
            .map(|fixture| fixture.path().to_path_buf());
        assert_ne!(paths[0], paths[1]);
        assert_eq!(
            std::fs::read_to_string(paths[0].join("dir/file.cue")).unwrap(),
            "a: 1"
        );
        assert_eq!(
            std::fs::read_to_string(paths[1].join("dir/file.cue")).unwrap(),
            "a: 2"
        );
        drop(fixtures);
        assert!(paths.iter().all(|path| !path.exists()));
    }

    #[test]
    fn fixture_paths_must_be_relative_to_the_fixture() {
        for name in [
            "",
            ".",
            "/absolute.cue",
            "../outside.cue",
            "nested/../file.cue",
        ] {
            let err = stage_fixture("rscue-test-", [(name, "a: 1")]).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{name:?}");
        }
        let fixture = stage_fixture("rscue-test-", [("./nested/file.cue", "a: 1")]).unwrap();
        assert!(fixture.path().join("nested/file.cue").is_file());
    }

    #[cfg(unix)]
    fn mock_cli(source: &str) -> (TempDir, std::path::PathBuf) {
        use std::os::unix::fs::PermissionsExt;

        let dir = stage_fixture("rscue-mock-", [("cli", source)]).unwrap();
        let bin = dir.path().join("cli");
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        (dir, bin)
    }

    #[cfg(unix)]
    #[test]
    fn cli_cases_stage_files_and_choose_targets() {
        let (_cli, bin) = mock_cli(
            "#!/bin/sh\n\
             set -e\n\
             printf '%s\\n' \"$@\"\n\
             test ! -e out/golden.cue\n\
             test ! -e stdin\n\
             if [ -f cue.mod/module.cue ]; then cat cue.mod/module.cue; fi\n\
             case \"$2\" in\n\
               .|'') cat main.cue ;;\n\
               *) cat \"$2\" ;;\n\
             esac\n",
        );
        let disk = stage_fixture("rscue-disk-", [("main.cue", "disk: 1\n")]).unwrap();
        let cases = [
            (
                TestCaseInput::disk(TestCaseInputDiskArgs {
                    id: "disk",
                    work_dir: disk.path(),
                    target: "",
                    command: CueCommand::Eval,
                }),
                "eval\ndisk: 1\n",
            ),
            (
                TestCaseInput {
                    id: "inline".to_string(),
                    command: CueCommand::Eval,
                    source: CaseSource::InlineFiles {
                        name: "inline".to_string(),
                        files: vec![("sub/input.cue".to_string(), "inline: 2\n".to_string())],
                        target: "./sub/input.cue".to_string(),
                    },
                    extra_args: Vec::new(),
                    include_tests: false,
                },
                "eval\n./sub/input.cue\ninline: 2\n",
            ),
            (
                TestCaseInput::txtar(TestCaseInputTxtarArgs {
                    id: "single",
                    archive: TxtarArchive::parse(
                        "-- input.cue --\nsingle: 3\n-- out/golden.cue --\nskipped\n-- stdin --\nskipped\n",
                    ),
                    section: "out/eval",
                    command: CueCommand::Eval,
                }),
                "eval\n./input.cue\nsingle: 3\n",
            ),
            (
                TestCaseInput::txtar(TestCaseInputTxtarArgs {
                    id: "module",
                    archive: TxtarArchive::parse(
                        "-- cue.mod/module.cue --\nmodule: \"example.com/mod\"\n-- main.cue --\nmoduleCase: 4\n",
                    ),
                    section: "out/eval",
                    command: CueCommand::Eval,
                }),
                "eval\n.\nmodule: \"example.com/mod\"\nmoduleCase: 4\n",
            ),
        ];
        for (case, expected) in cases {
            let (outcome, timed_out) = run_cli_case(&bin, &case, None).unwrap();
            assert!(outcome.passed, "{}: {}", case.id, outcome.stderr);
            assert!(!timed_out);
            assert_eq!(outcome.stdout, expected);
        }
    }

    #[cfg(unix)]
    #[test]
    fn cli_runners_keep_independent_skip_rules_and_share_failure_reporting() {
        use crate::{GoCueOracle, RscueBinaryRunner};

        let (dir, bin) = mock_cli(
            "#!/bin/sh\n\
             if [ \"$2\" = --slow ]; then exec sleep 2; fi\n\
             printf '\\n  rejected  \\nmore detail\\n' >&2\n\
             exit 7\n",
        );
        let oracle = GoCueOracle::with_bin(&bin);
        let rust = RscueBinaryRunner::with_bin(&bin);

        let skipped = TestCaseInput::txtar(TestCaseInputTxtarArgs {
            id: "skip-go",
            archive: TxtarArchive::parse("#skip-go-cue\n-- in.cue --\na: 1\n"),
            section: "out/eval",
            command: CueCommand::Eval,
        });
        assert!(
            oracle
                .run_reference_with_timeout(&skipped, None)
                .unwrap()
                .0
                .skipped
        );
        assert!(
            !rust
                .run_case_with_timeout(&skipped, None)
                .unwrap()
                .0
                .skipped
        );

        let mut case = TestCaseInput::disk(TestCaseInputDiskArgs {
            id: "failure",
            work_dir: dir.path(),
            target: "",
            command: CueCommand::Eval,
        });
        for result in [
            oracle.run_reference_with_timeout(&case, None),
            rust.run_case_with_timeout(&case, None),
        ] {
            let (outcome, timed_out) = result.unwrap();
            assert!(!timed_out);
            assert!(!outcome.passed);
            assert_eq!(outcome.exit_code, 7);
            assert_eq!(outcome.stderr, "\n  rejected  \nmore detail\n");
            assert_eq!(outcome.failure_reason.as_deref(), Some("rejected"));
            assert_eq!(outcome.diagnostics[0].message, "rejected  \nmore detail");
        }

        case.extra_args.push("--slow".to_string());
        let timeout = Some(Duration::from_millis(60));
        for result in [
            oracle.run_reference_with_timeout(&case, timeout),
            rust.run_case_with_timeout(&case, timeout),
        ] {
            let (outcome, timed_out) = result.unwrap();
            assert!(timed_out);
            assert!(!outcome.passed);
            assert_eq!(outcome.exit_code, -1);
            assert_eq!(
                outcome.failure_reason.as_deref(),
                Some("timed out after 60 ms")
            );
        }
    }
}
