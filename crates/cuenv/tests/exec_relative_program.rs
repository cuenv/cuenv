//! `cuenv exec -- ./tool` runs the tool in the working directory, as the
//! shell would, even when the configured PATH has a different `tool` in it.
#![cfg(unix)]

use std::error::Error;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

fn script(path: &Path, label: &str) -> TestResult {
    fs::write(path, format!("#!/bin/sh\necho {label}\n"))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    Ok(())
}

struct Module {
    directory: tempfile::TempDir,
}

impl Module {
    fn new() -> TestResult<Self> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().canonicalize()?;
        fs::create_dir(root.join("cue.mod"))?;
        fs::write(
            root.join("cue.mod/module.cue"),
            "module: \"example.com/exec-relative\"\nlanguage: version: \"v0.18.0\"\n",
        )?;
        fs::create_dir(root.join("bin"))?;
        fs::create_dir(root.join("work"))?;
        fs::write(
            root.join("env.cue"),
            "package cuenv\n\nname: \"exec-relative\"\n",
        )?;
        script(&root.join("bin/which-copy"), "path-ok")?;
        script(&root.join("which-copy"), "cwd-ok")?;
        script(&root.join("work/which-copy"), "work-ok")?;
        Ok(Self { directory })
    }

    /// The directory with the `path-ok` tool first, then the system's.
    fn search_path(&self) -> TestResult<std::ffi::OsString> {
        let mut directories = vec![self.directory.path().canonicalize()?.join("bin")];
        directories.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        Ok(std::env::join_paths(directories)?)
    }

    fn exec(&self, program: &str) -> TestResult<Output> {
        Ok(Command::new(env!("CARGO_BIN_EXE_cuenv"))
            .args(["exec", "--", program])
            .current_dir(self.directory.path())
            .env("PATH", self.search_path()?)
            .env("HOME", self.directory.path().join(".test-home"))
            .env(
                "CUENV_CACHE_DIR",
                self.directory.path().join(".test-home/cache"),
            )
            .output()?)
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

#[test]
fn a_relative_path_runs_the_file_in_the_working_directory() -> TestResult {
    let module = Module::new()?;
    let direct = Command::new("./which-copy")
        .current_dir(module.directory.path())
        .output()?;
    assert_eq!(stdout(&direct), "cwd-ok");

    for (program, expected) in [("./which-copy", "cwd-ok"), ("work/which-copy", "work-ok")] {
        let output = module.exec(program)?;
        assert!(output.status.success(), "{program}");
        assert!(
            stdout(&output).ends_with(expected),
            "{program} printed {:?}",
            stdout(&output)
        );
    }
    Ok(())
}

#[test]
fn a_bare_name_is_still_found_on_the_configured_path() -> TestResult {
    let module = Module::new()?;
    let output = module.exec("which-copy")?;
    assert!(output.status.success());
    assert!(stdout(&output).ends_with("path-ok"), "{}", stdout(&output));
    Ok(())
}

#[test]
fn a_missing_relative_path_fails_even_if_the_name_is_on_the_path() -> TestResult {
    let module = Module::new()?;
    fs::remove_file(module.directory.path().join("which-copy"))?;
    let output = module.exec("./which-copy")?;
    assert!(!output.status.success(), "{}", stdout(&output));
    assert!(!stdout(&output).contains("path-ok"));
    Ok(())
}
