//! `cuenv sync git-hooks` installs an executable `.git/hooks/pre-push`
//! script straight from `hooks.prePush` in `env.cue`. Hook approval exists
//! so a directory's hooks never run without consent, and
//! `compute_approval_hash` already folds prePush into the same hash as
//! onEnter/onExit — so installing a prePush script is "protected work" that
//! must require the same approval before it starts.
//!
//! Each test uses its own `CUENV_APPROVAL_FILE`, never the real one, and a
//! clean environment with no CI variables, so these exercise the same path
//! an interactive, non-CI user hits.

use std::error::Error;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const CUENV_BIN: &str = env!("CARGO_BIN_EXE_cuenv");

fn repo_root() -> TestResult<PathBuf> {
    Ok(PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?)
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> TestResult {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if path.is_dir() {
            copy_dir_recursive(&path, &dst_path)?;
        } else {
            fs::copy(&path, &dst_path)?;
        }
    }
    Ok(())
}

/// A repository with its own module (`cue.mod` + vendored `schema`) and one
/// project whose `hooks.prePush` runs `payload_command`.
struct TestRepo {
    dir: TempDir,
    approval_file: PathBuf,
}

impl TestRepo {
    fn new(payload_command: &str) -> TestResult<Self> {
        let dir = tempfile::Builder::new()
            .prefix("cuenv_prepush_")
            .tempdir()?;
        let root = dir.path();

        let cue_mod_dir = root.join("cue.mod");
        fs::create_dir_all(&cue_mod_dir)?;
        fs::write(
            cue_mod_dir.join("module.cue"),
            "module: \"github.com/cuenv/cuenv\"\nlanguage: {\n\tversion: \"v0.18.0\"\n}\n",
        )?;
        copy_dir_recursive(&repo_root()?.join("schema"), &root.join("schema"))?;
        gix::init(root)?;

        fs::write(
            root.join("env.cue"),
            format!(
                r#"package cuenv

import "github.com/cuenv/cuenv/schema"

schema.#Project & {{
  name: "prepush-project"

  hooks: prePush: verify: {{
    command: "sh"
    args: ["-c", "{payload_command}"]
  }}
}}
"#
            ),
        )?;

        let approval_file = root.join("approved.json");
        Ok(Self { dir, approval_file })
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn installed_hook(&self) -> Option<String> {
        fs::read_to_string(self.root().join(".git/hooks/pre-push")).ok()
    }

    fn rewrite_env_cue(&self, payload_command: &str) -> TestResult {
        fs::write(
            self.root().join("env.cue"),
            format!(
                r#"package cuenv

import "github.com/cuenv/cuenv/schema"

schema.#Project & {{
  name: "prepush-project"

  hooks: prePush: verify: {{
    command: "sh"
    args: ["-c", "{payload_command}"]
  }}
}}
"#
            ),
        )?;
        Ok(())
    }

    /// Run `cuenv <args>` with a clean, non-CI environment and this repo's
    /// own isolated approval file.
    fn run(&self, args: &[&str]) -> TestResult<CuenvOutput> {
        run_cuenv_in(self.root(), &self.approval_file, args)
    }
}

struct CuenvOutput {
    stdout: String,
    success: bool,
}

fn run_cuenv_in(
    current_dir: &Path,
    approval_file: &Path,
    args: &[&str],
) -> TestResult<CuenvOutput> {
    fn clean_environment_command(bin: impl AsRef<OsStr>) -> Command {
        let mut cmd = Command::new(bin);
        cmd.env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", std::env::var("HOME").unwrap_or_default())
            .env("USER", std::env::var("USER").unwrap_or_default());
        cmd
    }

    let output = clean_environment_command(CUENV_BIN)
        .env("CUENV_APPROVAL_FILE", approval_file)
        .args(args)
        .current_dir(current_dir)
        .output()?;

    Ok(CuenvOutput {
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
        success: output.status.success(),
    })
}

#[test]
fn sync_refuses_to_install_an_unapproved_pre_push_hook() -> TestResult {
    let repo = TestRepo::new("echo ran >> pre-push-ran.txt")?;

    let output = repo.run(&["sync", "git-hooks"])?;

    assert!(output.success, "{}", output.stdout);
    assert!(
        output.stdout.contains("unapproved") && output.stdout.contains("prepush-project"),
        "{}",
        output.stdout
    );
    assert!(
        repo.installed_hook().is_none(),
        "an unapproved pre-push hook must never be installed"
    );
    Ok(())
}

#[test]
fn sync_installs_a_pre_push_hook_once_approved() -> TestResult {
    let repo = TestRepo::new("echo ran >> pre-push-ran.txt")?;

    let allow = repo.run(&["allow", "--yes"])?;
    assert!(allow.success, "{}", allow.stdout);

    let output = repo.run(&["sync", "git-hooks"])?;
    assert!(output.success, "{}", output.stdout);

    let hook = repo
        .installed_hook()
        .expect("an approved pre-push hook must be installed");
    assert!(hook.contains("echo ran >> pre-push-ran.txt"), "{hook}");
    Ok(())
}

#[test]
fn sync_refuses_a_changed_command_until_it_is_reapproved() -> TestResult {
    let repo = TestRepo::new("echo original >> pre-push-ran.txt")?;

    assert!(repo.run(&["allow", "--yes"])?.success);
    assert!(repo.run(&["sync", "git-hooks"])?.success);
    let approved_hook = repo.installed_hook().expect("hook installed");
    assert!(approved_hook.contains("echo original"));

    // Someone (or something) changes the hook's command after approval.
    repo.rewrite_env_cue("echo changed >> pre-push-ran.txt")?;

    let output = repo.run(&["sync", "git-hooks"])?;
    assert!(output.success, "{}", output.stdout);
    assert!(
        output.stdout.contains("unapproved") && output.stdout.contains("prepush-project"),
        "{}",
        output.stdout
    );

    let hook = repo.installed_hook().expect("the approved script stays");
    assert!(
        hook.contains("echo original") && !hook.contains("echo changed"),
        "a changed, unapproved command must never replace the approved script: {hook}"
    );
    Ok(())
}

#[test]
fn sync_refuses_to_install_after_approval_is_revoked() -> TestResult {
    let repo = TestRepo::new("echo ran >> pre-push-ran.txt")?;

    assert!(repo.run(&["allow", "--yes"])?.success);
    assert!(repo.run(&["sync", "git-hooks"])?.success);
    assert!(repo.installed_hook().is_some());

    let deny = repo.run(&["deny"])?;
    assert!(deny.success, "{}", deny.stdout);

    // Remove the already-installed hook to isolate what this sync does next
    // (whether a stale, previously approved install is left running is a
    // separate, already-known limitation, not what this test covers).
    fs::remove_file(repo.root().join(".git/hooks/pre-push"))?;

    let output = repo.run(&["sync", "git-hooks"])?;
    assert!(output.success, "{}", output.stdout);
    assert!(
        output.stdout.contains("unapproved"),
        "revoked approval must not be treated as approved: {}",
        output.stdout
    );
    assert!(
        repo.installed_hook().is_none(),
        "a revoked project's pre-push hook must not be reinstalled"
    );
    Ok(())
}
