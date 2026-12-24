//! Git hooks sync provider.
//!
//! Syncs git hook scripts from CUE configuration.
//!
//! The `hooks.prePush` entries of every project become one `.git/hooks/pre-push`
//! script. It runs each hook's command in the hook's directory, in `order`
//! then name order, and aborts the push at the first one that fails. Every
//! hook sees the files the push changes in `CUENV_CHANGED_FILES`.
//!
//! A project's prePush steps are only installed once its hooks (onEnter,
//! onExit and prePush together, the same scope `cuenv allow` approves) are
//! approved: installing an executable git hook is exactly the kind of
//! automatic code execution the hook-approval gate exists to require consent
//! for, and `compute_approval_hash` already folds prePush into that hash.

use async_trait::async_trait;
use cuenv_core::Result;
use cuenv_hooks::{ApprovalManager, ApprovalStatus, check_approval_status};
use std::path::{Path, PathBuf};

use crate::commands::git_hooks;
use crate::commands::sync::provider::{SyncMode, SyncProvider, SyncRequest, SyncResult, SyncScope};

/// Sync provider for git hooks.
pub struct GitHooksSyncProvider;

#[async_trait]
impl SyncProvider for GitHooksSyncProvider {
    fn name(&self) -> &'static str {
        "git-hooks"
    }

    async fn sync(&self, request: SyncRequest<'_>) -> Result<SyncResult> {
        let mut approval_manager = ApprovalManager::with_default_file()?;
        approval_manager.load_approvals().await?;

        match request.scope {
            SyncScope::Path => sync_path(request, &approval_manager),
            SyncScope::Workspace => sync_workspace(request, &approval_manager),
        }
    }
}

fn sync_path(request: SyncRequest<'_>, approval_manager: &ApprovalManager) -> Result<SyncResult> {
    let SyncRequest {
        path,
        options,
        executor,
        ..
    } = request;
    let Ok(git_root) = git_hooks::find_git_root(path) else {
        return Ok(SyncResult::success(
            "Not in a git repository. Skipping git hooks sync.",
        ));
    };

    // Get path-local module and collect pre-push hooks
    let module = executor.module(path)?;
    let (steps, pending) = collect_pre_push_steps(&module, &git_root, approval_manager)?;

    if steps.is_empty() {
        // A project waiting for approval keeps the installed script as it is;
        // the script is only retired when no project has steps at all.
        let retired = if pending.is_some() {
            None
        } else {
            retire_pre_push_hook(&git_root, &options.mode)?
        };
        return Ok(SyncResult::success(match (retired, pending) {
            (Some(message), None) | (None, Some(message)) => message,
            (Some(retired), Some(pending)) => format!("{retired}\n{pending}"),
            (None, None) => "No pre-push hooks configured in this project.".to_string(),
        }));
    }

    let mut output = sync_pre_push_hook(&git_root, &options.mode, &steps)?;
    if let Some(message) = pending {
        output = format!("{output}\n{message}");
    }

    Ok(SyncResult::success(output))
}

fn sync_workspace(
    request: SyncRequest<'_>,
    approval_manager: &ApprovalManager,
) -> Result<SyncResult> {
    let SyncRequest {
        path,
        options,
        executor,
        ..
    } = request;

    // For git hooks, we sync at the repo root level
    // Find git root and sync there
    let Ok(git_root) = git_hooks::find_git_root(path) else {
        return Ok(SyncResult::success(
            "Not in a git repository. Skipping git hooks sync.",
        ));
    };

    // Get all projects across the workspace and collect pre-push hooks
    let module = executor.discover_all_modules(path)?;
    let (steps, pending) = collect_pre_push_steps(&module, &git_root, approval_manager)?;

    if steps.is_empty() {
        // A project waiting for approval keeps the installed script as it is;
        // the script is only retired when no project has steps at all.
        let retired = if pending.is_some() {
            None
        } else {
            retire_pre_push_hook(&git_root, &options.mode)?
        };
        return Ok(SyncResult::success(match (retired, pending) {
            (Some(message), None) | (None, Some(message)) => message,
            (Some(retired), Some(pending)) => format!("{retired}\n{pending}"),
            (None, None) => "No pre-push hooks configured in any project.".to_string(),
        }));
    }

    let mut output = sync_pre_push_hook(&git_root, &options.mode, &steps)?;
    if let Some(message) = pending {
        output = format!("{output}\n{message}");
    }

    Ok(SyncResult::success(output))
}

/// One command of the pre-push script.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PrePushStep {
    /// Hook name, prefixed with its project's name below the module root.
    name: String,
    /// Directory the command runs in, relative to the repository root.
    dir: PathBuf,
    command: String,
    args: Vec<String>,
}

/// Collect the `hooks.prePush` entries of every project of `module` whose
/// hooks are currently approved, in `order` and then name order. A project
/// whose hooks are not approved, or need re-approval, contributes no steps;
/// its name is returned alongside so the caller can report it as pending.
fn collect_pre_push_steps(
    module: &cuenv_core::module::ModuleEvaluation,
    git_root: &Path,
    approval_manager: &ApprovalManager,
) -> Result<(Vec<PrePushStep>, Option<String>)> {
    let io_error = |what: &'static str, path: &Path, error| {
        cuenv_core::Error::io_with_path(what, path.to_path_buf(), error)
    };
    // `gix` may report the root as `.`, so compare absolute paths.
    let repo_root = std::fs::canonicalize(git_root)
        .map_err(|error| io_error("resolve the repository root", git_root, error))?;
    let module_root = std::fs::canonicalize(&module.root)
        .map_err(|error| io_error("resolve the module root", &module.root, error))?;
    let mut ordered = Vec::new();
    let mut pending_projects = Vec::new();
    for instance in module.projects() {
        // A project that cannot be read must stop the sync: skipping it would
        // install a hook without its steps, or retire one it still needs.
        let project = instance
            .deserialize::<cuenv_core::manifest::Project>()
            .map_err(|error| {
                cuenv_core::Error::configuration(format!(
                    "cannot read the hooks of the project at '{}': {error}",
                    instance.path.display()
                ))
            })?;
        if project.pre_push_hooks_map().is_empty() {
            continue;
        }
        let project_dir = module_root.join(&instance.path);
        let status = check_approval_status(approval_manager, &project_dir, project.hooks.as_ref());
        if !matches!(status, ApprovalStatus::Approved) {
            pending_projects.push(project.name.clone());
            continue;
        }
        for (name, hook) in project.pre_push_hooks_map() {
            let dir = lexically_clean(&project_dir.join(hook.dir.as_deref().unwrap_or(".")));
            let dir = dir.strip_prefix(&repo_root).map_err(|_| {
                cuenv_core::Error::configuration(format!(
                    "pre-push hook '{name}' runs in {}, outside the repository",
                    dir.display()
                ))
            })?;
            let step = PrePushStep {
                name: format_hook_name(&instance.path, &project.name, name),
                dir: dir.to_path_buf(),
                command: hook.command,
                args: hook.args,
            };
            ordered.push((hook.order, step));
        }
    }
    ordered.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.name.cmp(&b.1.name)));
    let steps = ordered.into_iter().map(|(_, step)| step).collect();
    let pending = (!pending_projects.is_empty()).then(|| {
        pending_projects.sort_unstable();
        format!(
            "pre-push: {} project(s) have unapproved pre-push hooks and were not installed: {}. Run 'cuenv allow --path <project>' to approve.",
            pending_projects.len(),
            pending_projects.join(", ")
        )
    });
    Ok((steps, pending))
}

/// `path` without `.` components and with `..` components resolved.
fn lexically_clean(path: &Path) -> PathBuf {
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                clean.pop();
            }
            other => clean.push(other),
        }
    }
    clean
}

/// Format a hook name, prefixing with project name when the instance is not at the module root.
fn format_hook_name(instance_path: &Path, project_name: &str, name: String) -> String {
    if instance_path.as_os_str().is_empty() || instance_path == Path::new(".") {
        name
    } else {
        format!("{project_name}:{name}")
    }
}

/// Sync the pre-push hook script.
fn sync_pre_push_hook(git_root: &Path, mode: &SyncMode, steps: &[PrePushStep]) -> Result<String> {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    let hooks_dir = git_root.join(".git/hooks");
    let pre_push_path = hooks_dir.join("pre-push");

    // Generate the hook script content
    let hook_script = generate_pre_push_script(steps);

    let existed = pre_push_path.try_exists().map_err(|e| {
        cuenv_core::Error::io_with_path("check pre-push hook", pre_push_path.clone(), e)
    })?;

    // Dry-run mode: report what a write would do without touching the hook.
    if *mode == SyncMode::DryRun {
        if !existed {
            return Ok("pre-push: Would create".to_string());
        }
        let existing = read_hook(&pre_push_path)?;
        if !is_generated_hook(&existing) {
            return Err(unmanaged_hook_error(&pre_push_path));
        }
        if existing != hook_script {
            return Ok("pre-push: Would update".to_string());
        }
        #[cfg(unix)]
        if rustix::fs::access(&pre_push_path, rustix::fs::Access::EXEC_OK).is_err() {
            return Ok("pre-push: Would update permissions".to_string());
        }
        return Ok("pre-push: unchanged".to_string());
    }

    if existed {
        let existing = read_hook(&pre_push_path)?;
        if !is_generated_hook(&existing) {
            return Err(unmanaged_hook_error(&pre_push_path));
        }
        if existing == hook_script {
            #[cfg(unix)]
            {
                match rustix::fs::access(&pre_push_path, rustix::fs::Access::EXEC_OK) {
                    Ok(()) => {}
                    Err(rustix::io::Errno::ACCESS) if *mode == SyncMode::Check => {
                        return Err(cuenv_core::Error::configuration(
                            "pre-push hook is not executable. Run 'cuenv sync git-hooks' to update.",
                        ));
                    }
                    Err(rustix::io::Errno::ACCESS) => {
                        let mut permissions = fs::metadata(&pre_push_path)
                            .map_err(|e| {
                                cuenv_core::Error::io_with_path(
                                    "get hook permissions",
                                    pre_push_path.clone(),
                                    e,
                                )
                            })?
                            .permissions();
                        permissions.set_mode(permissions.mode() | 0o100);
                        fs::set_permissions(&pre_push_path, permissions).map_err(|e| {
                            cuenv_core::Error::io_with_path(
                                "set hook permissions",
                                pre_push_path.clone(),
                                e,
                            )
                        })?;
                        rustix::fs::access(&pre_push_path, rustix::fs::Access::EXEC_OK).map_err(
                            |e| {
                                cuenv_core::Error::io_with_path(
                                    "verify hook execute access",
                                    pre_push_path.clone(),
                                    e.into(),
                                )
                            },
                        )?;
                        return Ok("pre-push: Updated permissions".to_string());
                    }
                    Err(error) => {
                        return Err(cuenv_core::Error::io_with_path(
                            "check hook execute access",
                            pre_push_path.clone(),
                            error.into(),
                        ));
                    }
                }
            }
            return Ok(match mode {
                SyncMode::Check => "pre-push: in sync",
                SyncMode::Write | SyncMode::DryRun => "pre-push: unchanged",
            }
            .to_string());
        }
        if *mode == SyncMode::Check {
            return Err(cuenv_core::Error::configuration(
                "pre-push hook out of sync. Run 'cuenv sync git-hooks' to update.",
            ));
        }
    } else if *mode == SyncMode::Check {
        // Git hooks live in `.git/hooks`, which no clone shares. A hook that
        // was never installed is not drift: CI and fresh clones would fail
        // every `cuenv sync --check` otherwise. An installed hook that differs
        // is still reported above.
        return Ok(
            "pre-push: not installed (hooks are local to each clone; run 'cuenv sync git-hooks')"
                .to_string(),
        );
    }

    // Create hooks directory if needed
    if !hooks_dir.exists() {
        fs::create_dir_all(&hooks_dir).map_err(|e| {
            cuenv_core::Error::io_with_path("create hooks directory", hooks_dir.clone(), e)
        })?;
    }

    // Write the hook script: a private file next to the hook, made executable
    // before it takes the hook's place, so a failed or interrupted write never
    // leaves a partial hook that git would run.
    write_hook_atomically(&pre_push_path, &hook_script)?;

    if existed {
        Ok("pre-push: Updated".to_string())
    } else {
        Ok("pre-push: Created".to_string())
    }
}

/// First line a hook generated by cuenv carries after its shebang.
const GENERATED_MARKER: &str = "# Generated by cuenv - do not edit";

/// Whether `script` is a hook cuenv generated, as opposed to one somebody
/// wrote. Only a generated hook may be replaced or removed.
fn is_generated_hook(script: &str) -> bool {
    script.lines().take(3).any(|line| line == GENERATED_MARKER)
}

fn read_hook(path: &Path) -> Result<String> {
    // Not valid UTF-8 means somebody else's file (or a binary): the caller
    // sees an error, never the file replaced.
    std::fs::read_to_string(path)
        .map_err(|e| cuenv_core::Error::io_with_path("read pre-push hook", path.to_path_buf(), e))
}

fn unmanaged_hook_error(path: &Path) -> cuenv_core::Error {
    cuenv_core::Error::configuration(format!(
        "{} exists and was not generated by cuenv; it was left as it is. \
         Move it aside or add its commands to hooks.prePush, then run 'cuenv sync git-hooks' again.",
        path.display()
    ))
}

/// Replace `path` with `script`, executable, through a temporary file.
fn write_hook_atomically(path: &Path, script: &str) -> Result<()> {
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;

    let io_error = |what: &'static str, error| {
        cuenv_core::Error::io_with_path(what, path.to_path_buf(), error)
    };
    let temporary = path.with_file_name(format!(".pre-push.cuenv-{}.tmp", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    options.mode(0o755);
    let written = (|| -> std::io::Result<()> {
        let mut file = options.open(&temporary)?;
        file.write_all(script.as_bytes())?;
        file.sync_all()?;
        drop(file);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // The mode above is cut by the umask; the hook must be executable.
            std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o755))?;
        }
        std::fs::rename(&temporary, path)
    })();
    if let Err(error) = written {
        let _ = std::fs::remove_file(&temporary);
        return Err(io_error("write pre-push hook", error));
    }
    Ok(())
}

/// Remove the pre-push hook cuenv installed once no project configures one,
/// so it stops running commands that are no longer configured.
///
/// Returns what happened, or `None` when there was nothing of cuenv's to
/// retire. A hook cuenv did not generate is never touched.
fn retire_pre_push_hook(git_root: &Path, mode: &SyncMode) -> Result<Option<String>> {
    let path = git_root.join(".git/hooks/pre-push");
    let Some(existing) = (match std::fs::read_to_string(&path) {
        Ok(contents) => Some(contents),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(cuenv_core::Error::io_with_path(
                "read pre-push hook",
                path.clone(),
                error,
            ));
        }
    }) else {
        return Ok(None);
    };
    if !is_generated_hook(&existing) {
        return Ok(None);
    }
    match mode {
        SyncMode::DryRun => Ok(Some(
            "pre-push: Would remove (no hooks.prePush remain)".to_string(),
        )),
        SyncMode::Check => Err(cuenv_core::Error::configuration(
            "pre-push hook out of sync: no hooks.prePush remain but the installed hook still runs. \
             Run 'cuenv sync git-hooks' to remove it.",
        )),
        SyncMode::Write => {
            std::fs::remove_file(&path).map_err(|e| {
                cuenv_core::Error::io_with_path("remove pre-push hook", path.clone(), e)
            })?;
            Ok(Some(
                "pre-push: Removed (no hooks.prePush remain)".to_string(),
            ))
        }
    }
}

/// Quote `value` as one word for a POSIX shell.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// The `.git/hooks/pre-push` script that runs `steps`.
fn generate_pre_push_script(steps: &[PrePushStep]) -> String {
    let mut script = String::from(
        r#"#!/bin/sh
# Generated by cuenv - do not edit
# Source: hooks.prePush in env.cue
#
# Runs the pre-push hooks of the project, in order, and aborts the push at the
# first one that fails. Hooks see the files the push changes in
# CUENV_CHANGED_FILES, newline separated.

set -e

cd "$(git rev-parse --show-toplevel)"

while read local_ref local_sha remote_ref remote_sha
do
    # Get changed files between local and remote
    if [ "$remote_sha" = "0000000000000000000000000000000000000000" ]; then
        # New branch - compare against default branch
        remote_branch=$(git symbolic-ref refs/remotes/origin/HEAD 2>/dev/null | sed 's@^refs/remotes/origin/@@' || echo "main")
        base_sha=$(git merge-base "$local_sha" "origin/$remote_branch" 2>/dev/null || echo "$local_sha~1")
    else
        base_sha="$remote_sha"
    fi

    if ! changed_files=$(git diff --name-only "$base_sha" "$local_sha" 2>&1); then
        echo "Warning: Failed to get changed files: $changed_files" >&2
        changed_files=""
    fi

    if [ -z "$changed_files" ]; then
        echo "No files changed. Skipping pre-push hooks."
        continue
    fi

    export CUENV_CHANGED_FILES="$changed_files"
    export CUENV_PRE_PUSH_LOCAL_SHA="$local_sha"
    export CUENV_PRE_PUSH_REMOTE_SHA="$remote_sha"

"#,
    );

    for step in steps {
        let mut command = shell_quote(&step.command);
        for arg in &step.args {
            command.push(' ');
            command.push_str(&shell_quote(arg));
        }
        let name = shell_quote(&step.name);
        let rel = step.dir.to_string_lossy();
        let dir = shell_quote(if rel.is_empty() { "." } else { rel.as_ref() });
        for piece in [
            "    echo \"pre-push: \"",
            name.as_str(),
            "\n    if ! (cd ",
            dir.as_str(),
            " && ",
            command.as_str(),
            "); then\n        echo \"Pre-push hook \"",
            name.as_str(),
            "\" failed. Push aborted.\" >&2\n        exit 1\n    fi\n\n",
        ] {
            script.push_str(piece);
        }
    }

    script.push_str("done\n\nexit 0\n");
    script
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    #[cfg(unix)]
    use std::path::PathBuf;
    #[cfg(unix)]
    use std::time::{Duration, SystemTime};
    #[cfg(unix)]
    use tempfile::TempDir;

    #[cfg(unix)]
    type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

    #[cfg(unix)]
    fn matching_hook(mode: u32) -> TestResult<(TempDir, PathBuf)> {
        let repo = TempDir::new()?;
        let hooks = repo.path().join(".git/hooks");
        fs::create_dir_all(&hooks)?;
        let hook = hooks.join("pre-push");
        fs::write(&hook, generate_pre_push_script(&steps()))?;
        let times = fs::FileTimes::new()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000));
        fs::File::options()
            .write(true)
            .open(&hook)?
            .set_times(times)?;
        fs::set_permissions(&hook, fs::Permissions::from_mode(mode))?;
        Ok((repo, hook))
    }

    fn steps() -> Vec<PrePushStep> {
        vec![
            PrePushStep {
                name: "fmt".to_string(),
                dir: PathBuf::from("."),
                command: "cuenv".to_string(),
                args: vec!["fmt".to_string()],
            },
            PrePushStep {
                name: "docs:it's".to_string(),
                dir: PathBuf::from("apps/docs site"),
                command: "bash".to_string(),
                args: vec!["-c".to_string(), "echo 'a b'".to_string()],
            },
        ]
    }

    #[test]
    fn the_script_runs_each_hook_in_its_directory_and_aborts_on_failure() {
        let script = generate_pre_push_script(&steps());
        assert!(script.starts_with("#!/bin/sh\n"));
        assert!(script.contains("if ! (cd '.' && 'cuenv' 'fmt'); then"));
        assert!(
            script.contains(r"if ! (cd 'apps/docs site' && 'bash' '-c' 'echo '\''a b'\'''); then")
        );
        assert!(script.contains(r#"echo "Pre-push hook "'fmt'" failed. Push aborted." >&2"#));
        assert!(!script.contains("cuenv task hooks.pre-push"));
    }

    #[test]
    fn shell_quote_survives_a_quote_in_the_value() {
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
        assert_eq!(shell_quote(""), "''");
    }

    #[test]
    fn check_does_not_fail_when_the_hook_was_never_installed() -> TestResult {
        let repo = TempDir::new()?;
        fs::create_dir_all(repo.path().join(".git"))?;
        let message = sync_pre_push_hook(repo.path(), &SyncMode::Check, &steps())?;
        assert!(message.contains("not installed"), "{message}");
        assert!(!repo.path().join(".git/hooks/pre-push").exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn check_reports_missing_execute_permission_without_changes() -> TestResult {
        let (repo, hook) = matching_hook(0o640)?;
        let before = fs::metadata(&hook)?;

        let error = sync_pre_push_hook(repo.path(), &SyncMode::Check, &steps())
            .err()
            .ok_or("expected missing execute permission to be rejected")?;
        assert!(error.to_string().contains("not executable"));
        assert_eq!(
            fs::read_to_string(&hook)?,
            generate_pre_push_script(&steps())
        );
        let after = fs::metadata(&hook)?;
        assert_eq!(after.permissions().mode() & 0o777, 0o640);
        assert_eq!(after.modified()?, before.modified()?);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn write_repairs_permissions_without_rewriting_hook() -> TestResult {
        let (repo, hook) = matching_hook(0o640)?;
        let before = fs::metadata(&hook)?;

        assert_eq!(
            sync_pre_push_hook(repo.path(), &SyncMode::Write, &steps())?,
            "pre-push: Updated permissions"
        );
        assert_eq!(
            fs::read_to_string(&hook)?,
            generate_pre_push_script(&steps())
        );
        let after = fs::metadata(&hook)?;
        assert_eq!(after.permissions().mode() & 0o777, 0o740);
        assert_eq!(after.modified()?, before.modified()?);
        Ok(())
    }

    #[cfg(unix)]
    fn repo_with_hook(contents: &str, mode: u32) -> TestResult<(TempDir, PathBuf)> {
        let repo = TempDir::new()?;
        let hooks = repo.path().join(".git/hooks");
        fs::create_dir_all(&hooks)?;
        let hook = hooks.join("pre-push");
        fs::write(&hook, contents)?;
        fs::set_permissions(&hook, fs::Permissions::from_mode(mode))?;
        Ok((repo, hook))
    }

    #[cfg(unix)]
    #[test]
    fn an_existing_hook_cuenv_did_not_generate_is_never_replaced() -> TestResult {
        let local = "#!/bin/sh\n# my own checks\nmake lint\n";
        for mode in [SyncMode::Write, SyncMode::DryRun, SyncMode::Check] {
            let (repo, hook) = repo_with_hook(local, 0o640)?;
            let error = sync_pre_push_hook(repo.path(), &mode, &steps()).unwrap_err();
            assert!(
                error.to_string().contains("not generated by cuenv"),
                "{error}"
            );
            assert_eq!(fs::read_to_string(&hook)?, local);
            assert_eq!(fs::metadata(&hook)?.permissions().mode() & 0o777, 0o640);
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_generated_hook_is_replaced_atomically_and_executable() -> TestResult {
        let (repo, hook) = repo_with_hook(&generate_pre_push_script(&steps()[..1]), 0o644)?;
        assert_eq!(
            sync_pre_push_hook(repo.path(), &SyncMode::Write, &steps())?,
            "pre-push: Updated"
        );
        assert_eq!(
            fs::read_to_string(&hook)?,
            generate_pre_push_script(&steps())
        );
        assert_eq!(fs::metadata(&hook)?.permissions().mode() & 0o777, 0o755);
        let leftovers: Vec<_> = fs::read_dir(hook.parent().unwrap())?
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(leftovers, vec![std::ffi::OsString::from("pre-push")]);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn the_installed_hook_is_retired_once_no_pre_push_hooks_remain() -> TestResult {
        let (repo, hook) = repo_with_hook(&generate_pre_push_script(&steps()), 0o755)?;
        assert!(retire_pre_push_hook(repo.path(), &SyncMode::Check).is_err());
        assert!(hook.exists());
        assert!(
            retire_pre_push_hook(repo.path(), &SyncMode::DryRun)?
                .is_some_and(|message| message.contains("Would remove"))
        );
        assert!(hook.exists());
        assert!(
            retire_pre_push_hook(repo.path(), &SyncMode::Write)?
                .is_some_and(|message| message.contains("Removed"))
        );
        assert!(!hook.exists());
        assert!(retire_pre_push_hook(repo.path(), &SyncMode::Write)?.is_none());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn retiring_leaves_a_hook_cuenv_did_not_generate_alone() -> TestResult {
        let local = "#!/bin/sh\nmake lint\n";
        let (repo, hook) = repo_with_hook(local, 0o755)?;
        assert!(retire_pre_push_hook(repo.path(), &SyncMode::Write)?.is_none());
        assert_eq!(fs::read_to_string(&hook)?, local);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn dry_run_reports_an_identical_executable_hook_as_unchanged() -> TestResult {
        let (repo, _hook) = matching_hook(0o750)?;
        assert_eq!(
            sync_pre_push_hook(repo.path(), &SyncMode::DryRun, &steps())?,
            "pre-push: unchanged"
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn dry_run_does_not_repair_permissions_or_rewrite_hook() -> TestResult {
        let (repo, hook) = matching_hook(0o640)?;
        let before = fs::metadata(&hook)?;

        assert_eq!(
            sync_pre_push_hook(repo.path(), &SyncMode::DryRun, &steps())?,
            "pre-push: Would update permissions"
        );
        assert_eq!(
            fs::read_to_string(&hook)?,
            generate_pre_push_script(&steps())
        );
        let after = fs::metadata(&hook)?;
        assert_eq!(after.permissions().mode() & 0o777, 0o640);
        assert_eq!(after.modified()?, before.modified()?);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn executable_hook_keeps_restrictive_permissions() -> TestResult {
        let (repo, hook) = matching_hook(0o700)?;
        let before = fs::metadata(&hook)?;

        assert_eq!(
            sync_pre_push_hook(repo.path(), &SyncMode::Check, &steps())?,
            "pre-push: in sync"
        );
        assert_eq!(
            sync_pre_push_hook(repo.path(), &SyncMode::Write, &steps())?,
            "pre-push: unchanged"
        );
        assert_eq!(
            fs::read_to_string(&hook)?,
            generate_pre_push_script(&steps())
        );
        let after = fs::metadata(&hook)?;
        assert_eq!(after.permissions().mode() & 0o777, 0o700);
        assert_eq!(after.modified()?, before.modified()?);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn group_execute_does_not_replace_owner_execute() -> TestResult {
        let (repo, hook) = matching_hook(0o650)?;
        let before = fs::metadata(&hook)?;

        // Privileged users may execute any file with at least one execute bit.
        if rustix::fs::access(&hook, rustix::fs::Access::EXEC_OK).is_ok() {
            assert_eq!(
                sync_pre_push_hook(repo.path(), &SyncMode::Check, &steps())?,
                "pre-push: in sync"
            );
            assert_eq!(
                sync_pre_push_hook(repo.path(), &SyncMode::Write, &steps())?,
                "pre-push: unchanged"
            );
            assert_eq!(fs::metadata(&hook)?.permissions().mode() & 0o777, 0o650);
            return Ok(());
        }
        assert!(sync_pre_push_hook(repo.path(), &SyncMode::Check, &steps()).is_err());
        assert_eq!(fs::metadata(&hook)?.permissions().mode() & 0o777, 0o650);
        sync_pre_push_hook(repo.path(), &SyncMode::Write, &steps())?;
        let after = fs::metadata(&hook)?;
        assert_eq!(after.permissions().mode() & 0o777, 0o750);
        assert_eq!(after.modified()?, before.modified()?);
        assert_eq!(
            fs::read_to_string(&hook)?,
            generate_pre_push_script(&steps())
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn new_hook_is_installed_with_standard_permissions() -> TestResult {
        let repo = TempDir::new()?;
        assert_eq!(
            sync_pre_push_hook(repo.path(), &SyncMode::Write, &steps())?,
            "pre-push: Created"
        );
        let hook = repo.path().join(".git/hooks/pre-push");
        assert_eq!(
            fs::read_to_string(&hook)?,
            generate_pre_push_script(&steps())
        );
        assert_eq!(fs::metadata(hook)?.permissions().mode() & 0o777, 0o755);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn existing_hook_read_errors_are_reported() -> TestResult {
        let repo = TempDir::new()?;
        fs::create_dir_all(repo.path().join(".git/hooks/pre-push"))?;
        for mode in [SyncMode::Check, SyncMode::Write] {
            let error = sync_pre_push_hook(repo.path(), &mode, &steps())
                .err()
                .ok_or("expected directory read to fail")?;
            assert!(error.to_string().contains("read pre-push hook"));
        }
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod properties {
    use super::*;
    use proptest::prelude::*;
    use std::process::Command;

    type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

    /// Run `script` in a fresh repository, feeding it one pushed ref, and
    /// return its exit success.
    fn run_script(script: &str) -> std::result::Result<bool, Box<dyn std::error::Error>> {
        let repo = tempfile::TempDir::new()?;
        let git = |args: &[&str]| -> std::io::Result<()> {
            let status = Command::new("git")
                .args(args)
                .current_dir(repo.path())
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .status()?;
            status
                .success()
                .then_some(())
                .ok_or_else(|| std::io::Error::other("git failed"))
        };
        git(&["init", "-q"])?;
        std::fs::write(repo.path().join("a.txt"), "a")?;
        git(&["add", "."])?;
        git(&["commit", "-q", "-m", "c1"])?;
        std::fs::write(repo.path().join("a.txt"), "b")?;
        git(&["commit", "-q", "-am", "c2"])?;
        let head = Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(repo.path())
            .output()?;
        let head = String::from_utf8(head.stdout)?.trim().to_string();
        let path = repo.path().join("pre-push");
        std::fs::write(&path, script)?;
        let mut child = Command::new("sh")
            .arg(&path)
            .current_dir(repo.path())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()?;
        {
            use std::io::Write;
            let mut stdin = child.stdin.take().ok_or("no stdin")?;
            let zero = "0".repeat(40);
            writeln!(stdin, "refs/heads/m {head} refs/heads/m {zero}")?;
        }
        Ok(child.wait()?.success())
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(16))]

        /// Whatever the hook names and exit codes, the script runs the hooks
        /// in the given order, stops after the first failure and fails the
        /// push exactly when some hook failed.
        #[test]
        fn hooks_run_in_order_and_abort_on_first_failure(
            codes in proptest::collection::vec(0u8..3, 1..6),
            names in proptest::collection::vec("[a-z' ]{1,8}", 6),
        ) {
            let log = tempfile::NamedTempFile::new().map_err(|e| TestCaseError::fail(e.to_string()))?;
            let log_path = log.path().display().to_string();
            let steps: Vec<PrePushStep> = codes
                .iter()
                .enumerate()
                .map(|(index, code)| PrePushStep {
                    name: format!("{}{index}", names[index]),
                    dir: PathBuf::from("."),
                    command: "sh".to_string(),
                    args: vec![
                        "-c".to_string(),
                        format!("echo {index} >> '{log_path}'; exit {code}"),
                    ],
                })
                .collect();
            let passed = run_script(&generate_pre_push_script(&steps))
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let ran = std::fs::read_to_string(log.path())
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let ran: Vec<usize> = ran.lines().filter_map(|l| l.parse().ok()).collect();
            let first_failure = codes.iter().position(|code| *code != 0);
            let expected: Vec<usize> = match first_failure {
                Some(at) => (0..=at).collect(),
                None => (0..codes.len()).collect(),
            };
            prop_assert_eq!(ran, expected);
            prop_assert_eq!(passed, first_failure.is_none());
        }

        /// A quoted value is always read back as the single original word.
        #[test]
        fn shell_quote_round_trips_through_sh(value in "[ -~]{0,24}") {
            let out = Command::new("sh")
                .arg("-c")
                .arg(format!("printf %s {}", shell_quote(&value)))
                .output()
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            prop_assert_eq!(String::from_utf8_lossy(&out.stdout), value);
        }
    }

    #[test]
    fn harness_detects_a_passing_empty_script() -> TestResult {
        assert!(run_script(&generate_pre_push_script(&[]))?);
        Ok(())
    }
}
