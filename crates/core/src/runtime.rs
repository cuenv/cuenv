//! Environment variables contributed by a project's configured runtime.
//!
//! Nix and devenv runtimes supply their development shell environment by
//! running the runtime's own `print-dev-env` command. Activation can take
//! minutes when a devShell has to be built, so it runs as an [`Activity`]:
//! once it outlasts a short delay, cuenv shows on stderr what it is
//! activating and the latest line the runtime wrote to stderr.

use crate::Result;
use crate::manifest::{DevenvRuntime, NixRuntime, Runtime};
use cuenv_events::Activity;
use cuenv_hooks::{Hook, SourceEnvironmentOptions};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use tokio::process::Command;

const RUNTIME_ENV_TIMEOUT_SECONDS: u64 = 600;

/// Resolve environment variables provided by the configured runtime.
///
/// Supports `Runtime::Nix` (runs `nix print-dev-env`) and `Runtime::Devenv`
/// (runs `devenv print-dev-env`). Other runtime types return an empty map.
///
/// # Errors
///
/// Returns an error if the configured runtime environment cannot be acquired.
pub async fn resolve_runtime_environment(
    project_root: &Path,
    runtime: Option<&Runtime>,
) -> Result<HashMap<String, String>> {
    resolve_runtime_environment_withheld(project_root, runtime, &BTreeSet::new()).await
}

/// The runtime a task declares for itself, when it is not the project's.
///
/// A task's `runtime` replaces its project's for that task. Declaring the
/// project's own runtime again changes nothing, so it is not an override.
#[must_use]
pub fn task_runtime_override<'a>(
    task: &'a crate::tasks::Task,
    project: Option<&Runtime>,
) -> Option<&'a Runtime> {
    task.runtime
        .as_ref()
        .filter(|runtime| Some(*runtime) != project)
}

/// Resolve the environment of a runtime a task declares for itself.
///
/// Only the runtimes that supply a shell environment, Nix and devenv, can be
/// chosen per task. The others are set up for a whole project (a locked tool
/// set, images) and are refused here instead of being silently ignored.
///
/// # Errors
///
/// Returns an error if the runtime is not a Nix or devenv runtime, or its
/// environment cannot be acquired.
pub async fn resolve_task_runtime_environment(
    project_root: &Path,
    runtime: &Runtime,
    withheld_env: &BTreeSet<String>,
) -> Result<HashMap<String, String>> {
    match runtime {
        Runtime::Nix(_) | Runtime::Devenv(_) => {
            resolve_runtime_environment_withheld(project_root, Some(runtime), withheld_env).await
        }
        Runtime::Container(_) | Runtime::Oci(_) | Runtime::Tools(_) => {
            Err(crate::Error::configuration(
                "a task's own `runtime` can be a Nix or devenv runtime; container, OCI and \
                 tools runtimes are set for the whole project",
            ))
        }
    }
}

/// Resolve runtime variables with explicit subprocess environment exclusions.
///
/// # Errors
/// Returns an error if the configured runtime environment cannot be acquired.
pub async fn resolve_runtime_environment_withheld(
    project_root: &Path,
    runtime: Option<&Runtime>,
    withheld_env: &BTreeSet<String>,
) -> Result<HashMap<String, String>> {
    match runtime {
        Some(Runtime::Nix(nix_runtime)) => {
            resolve_nix_runtime_environment(project_root, nix_runtime, withheld_env).await
        }
        Some(Runtime::Devenv(devenv_runtime)) => {
            resolve_devenv_runtime_environment(project_root, devenv_runtime, withheld_env).await
        }
        _ => Ok(HashMap::new()),
    }
}

async fn resolve_nix_runtime_environment(
    project_root: &Path,
    runtime: &NixRuntime,
    withheld_env: &BTreeSet<String>,
) -> Result<HashMap<String, String>> {
    let hook = Hook {
        order: 10,
        propagate: false,
        command: "nix".to_string(),
        args: nix_print_dev_env_args(runtime),
        dir: Some(project_root.to_string_lossy().to_string()),
        inputs: vec!["flake.nix".to_string(), "flake.lock".to_string()],
        source: Some(true),
    };

    let activity = Activity::new(nix_activation_message(runtime));
    let mut environment = capture_runtime_environment(hook, withheld_env, &activity)
        .await
        .map_err(|e| {
            crate::Error::configuration(format!("Failed to acquire Nix runtime environment: {e}"))
        })?;
    drop_activation_scratch(&mut environment);
    Ok(environment)
}

/// Variables `nix print-dev-env` points at the scratch directory it makes for
/// each activation.
const NIX_SCRATCH_VARS: [&str; 5] = ["NIX_BUILD_TOP", "TMP", "TMPDIR", "TEMP", "TEMPDIR"];

/// Remove the per-activation scratch directory `nix print-dev-env` records.
///
/// `print-dev-env` names a fresh `nix-shell.XXXXXX` directory in `NIX_BUILD_TOP`,
/// `TMP`, `TMPDIR`, `TEMP` and `TEMPDIR` on every run. Left in, the value
/// differs on every activation, so it enters each task's action key and no
/// cached task ever hits again. The directory is not part of the development
/// shell. A variable that names some other directory is kept.
fn drop_activation_scratch(environment: &mut HashMap<String, String>) {
    let is_scratch = |value: &str| {
        Path::new(value)
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("nix-shell"))
    };
    for name in NIX_SCRATCH_VARS {
        if environment.get(name).is_some_and(|value| is_scratch(value)) {
            environment.remove(name);
        }
    }
}

async fn resolve_devenv_runtime_environment(
    project_root: &Path,
    runtime: &DevenvRuntime,
    withheld_env: &BTreeSet<String>,
) -> Result<HashMap<String, String>> {
    let devenv_dir = if runtime.path.is_empty() || runtime.path == "." {
        project_root.to_path_buf()
    } else {
        project_root.join(&runtime.path)
    };

    let devenv_cmd = resolve_devenv_command(withheld_env).await?;

    let hook = Hook {
        order: 10,
        propagate: false,
        command: devenv_cmd,
        args: vec!["print-dev-env".to_string()],
        dir: Some(devenv_dir.to_string_lossy().to_string()),
        inputs: vec!["devenv.nix".to_string(), "devenv.lock".to_string()],
        source: Some(true),
    };

    let activity = Activity::new(devenv_activation_message(runtime));
    capture_runtime_environment(hook, withheld_env, &activity)
        .await
        .map_err(|e| {
            crate::Error::configuration(format!(
                "Failed to acquire devenv runtime environment: {e}"
            ))
        })
}

/// Run the runtime's `print-dev-env` hook as `activity`, forwarding each
/// line the runtime writes to stderr (for Nix: what it evaluates, builds and
/// copies) as progress.
async fn capture_runtime_environment(
    hook: Hook,
    withheld_env: &BTreeSet<String>,
    activity: &Activity,
) -> cuenv_hooks::Result<HashMap<String, String>> {
    let stderr_lines = activity.lines();
    activity
        .track(cuenv_hooks::capture_source_environment_with_options(
            hook,
            SourceEnvironmentOptions {
                stderr_lines: Some(&stderr_lines),
                prior_env: &HashMap::new(),
                timeout_seconds: RUNTIME_ENV_TIMEOUT_SECONDS,
                withheld_env,
            },
        ))
        .await
}

/// Resolve devenv command path, installing via `nix profile install` if needed.
///
/// Returns the command string to invoke devenv — either `"devenv"` if already
/// on PATH, or the absolute path to the nix profile binary after installation.
async fn resolve_devenv_command(withheld_env: &BTreeSet<String>) -> Result<String> {
    if runtime_command("devenv", withheld_env)
        .arg("version")
        .output()
        .await
        .is_ok_and(|o| o.status.success())
    {
        return Ok("devenv".to_string());
    }

    tracing::info!("devenv not found, installing via nix profile install");
    Activity::new("Installing devenv (nix profile install nixpkgs#devenv)")
        .track(async {
            let output = runtime_command("nix", withheld_env)
                .args([
                    "--extra-experimental-features",
                    "nix-command flakes",
                    "profile",
                    "install",
                    "nixpkgs#devenv",
                ])
                .output()
                .await
                .map_err(|e| {
                    crate::Error::configuration(format!("Failed to install devenv: {e}"))
                })?;
            if output.status.success() {
                Ok(())
            } else {
                let stderr = String::from_utf8_lossy(&output.stderr);
                Err(crate::Error::configuration(format!(
                    "Failed to install devenv: {stderr}"
                )))
            }
        })
        .await?;

    // Return absolute path so we don't need to mutate the process PATH
    if let Ok(home) = std::env::var("HOME") {
        let devenv_path = format!("{home}/.nix-profile/bin/devenv");
        if std::path::Path::new(&devenv_path).exists() {
            return Ok(devenv_path);
        }
    }

    Ok("devenv".to_string())
}

fn runtime_command(program: &str, withheld_env: &BTreeSet<String>) -> Command {
    let mut command = Command::new(program);
    for name in withheld_env {
        command.env_remove(name);
    }
    command
}

fn nix_print_dev_env_args(runtime: &NixRuntime) -> Vec<String> {
    let mut args = vec![
        "--extra-experimental-features".to_string(),
        "nix-command flakes".to_string(),
        "print-dev-env".to_string(),
    ];
    args.push(nix_runtime_target(runtime));
    args
}

/// What the user sees while the Nix runtime activates.
fn nix_activation_message(runtime: &NixRuntime) -> String {
    format!(
        "Activating Nix flake runtime (nix print-dev-env {})",
        nix_runtime_target(runtime)
    )
}

/// What the user sees while the devenv runtime activates.
fn devenv_activation_message(runtime: &DevenvRuntime) -> String {
    let path = if runtime.path.is_empty() {
        "."
    } else {
        runtime.path.as_str()
    };
    format!("Activating devenv runtime (devenv print-dev-env in {path})")
}

fn nix_runtime_target(runtime: &NixRuntime) -> String {
    match &runtime.output {
        Some(output) => format!("{}#{}", runtime.flake, output),
        None => runtime.flake.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activation_messages_name_the_runtime_command() {
        let nix = NixRuntime {
            output: Some("devShells.x86_64-linux.ci".to_string()),
            ..NixRuntime::default()
        };
        assert_eq!(
            nix_activation_message(&nix),
            "Activating Nix flake runtime (nix print-dev-env .#devShells.x86_64-linux.ci)"
        );
        let devenv = DevenvRuntime {
            path: String::new(),
        };
        assert_eq!(
            devenv_activation_message(&devenv),
            "Activating devenv runtime (devenv print-dev-env in .)"
        );
    }

    #[test]
    fn the_activation_scratch_directory_is_dropped_from_a_nix_environment() {
        let mut environment: HashMap<String, String> = [
            ("NIX_BUILD_TOP", "/tmp/nix-shell.OAwpQs"),
            ("TMP", "/tmp/nix-shell.OAwpQs"),
            ("TMPDIR", "/tmp/nix-shell.OAwpQs"),
            ("TEMP", "/tmp/nix-shell.OAwpQs"),
            ("TEMPDIR", "/tmp/nix-shell.OAwpQs"),
            ("PATH", "/nix/store/x-rust/bin"),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();

        drop_activation_scratch(&mut environment);

        assert_eq!(environment.len(), 1);
        assert_eq!(environment["PATH"], "/nix/store/x-rust/bin");
    }

    #[test]
    fn a_temporary_directory_the_user_chose_is_kept() {
        let mut environment: HashMap<String, String> =
            HashMap::from([("TMPDIR".to_string(), "/var/tmp/cache".to_string())]);

        drop_activation_scratch(&mut environment);

        assert_eq!(environment["TMPDIR"], "/var/tmp/cache");
    }

    #[test]
    fn nix_runtime_defaults_to_local_flake() {
        let runtime = NixRuntime::default();

        assert_eq!(
            nix_print_dev_env_args(&runtime),
            vec![
                "--extra-experimental-features",
                "nix-command flakes",
                "print-dev-env",
                ".",
            ]
        );
    }

    #[test]
    fn devenv_runtime_from_cue_defaults_to_current_dir() {
        // When deserialized from CUE/JSON via the Runtime enum, serde default gives "."
        let runtime: Runtime = serde_json::from_str(r#"{"type":"devenv"}"#).unwrap();
        match runtime {
            Runtime::Devenv(devenv) => assert_eq!(devenv.path, "."),
            _ => panic!("Expected Devenv runtime"),
        }
    }

    #[test]
    fn nix_runtime_uses_explicit_output_target() {
        let runtime = NixRuntime {
            flake: "github:example/project".to_string(),
            output: Some("devShells.x86_64-linux.ci".to_string()),
        };

        assert_eq!(
            nix_print_dev_env_args(&runtime),
            vec![
                "--extra-experimental-features",
                "nix-command flakes",
                "print-dev-env",
                "github:example/project#devShells.x86_64-linux.ci",
            ]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn runtimes_withhold_cache_credentials()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;

        const CREDENTIAL: &str = "CUENV_RUNTIME_TEST_CREDENTIAL";
        const SENTINEL: &str = "private-runtime-test-sentinel";
        if std::env::var(CREDENTIAL).as_deref() != Ok(SENTINEL) {
            let programs = tempfile::tempdir()?;
            let stub = r#"#!/bin/sh
test -z "${CUENV_RUNTIME_TEST_CREDENTIAL+x}" || exit 11
case "$*" in
    version) exit 0 ;;
    *print-dev-env*) ;;
    *) exit 12 ;;
esac
cat <<'SCRIPT'
test -z "${CUENV_RUNTIME_TEST_CREDENTIAL+x}" || exit 13
export CUENV_RUNTIME_TEST_VALUE=ready
SCRIPT
"#;
            for name in ["nix", "devenv"] {
                let path = programs.path().join(name);
                std::fs::write(&path, stub)?;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
            }
            let path = std::env::var_os("PATH").unwrap_or_default();
            let path = std::env::join_paths(
                std::iter::once(programs.path().to_path_buf()).chain(std::env::split_paths(&path)),
            )?;
            let child = std::process::Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "runtime::tests::runtimes_withhold_cache_credentials",
                ])
                .env("PATH", path)
                .env(CREDENTIAL, SENTINEL)
                .output()?;
            let output = String::from_utf8_lossy(&child.stdout);
            assert!(
                child.status.success() && output.contains("1 passed"),
                "{output}"
            );
            return Ok(());
        }

        let project = tempfile::tempdir()?;
        let withheld_env = BTreeSet::from([CREDENTIAL.to_owned()]);
        for runtime in [
            Runtime::Nix(NixRuntime::default()),
            Runtime::Devenv(DevenvRuntime::default()),
        ] {
            let environment =
                resolve_runtime_environment_withheld(project.path(), Some(&runtime), &withheld_env)
                    .await?;
            assert_eq!(environment["CUENV_RUNTIME_TEST_VALUE"], "ready");
            assert!(!environment.contains_key(CREDENTIAL));
        }
        assert_eq!(std::env::var(CREDENTIAL)?, SENTINEL);
        Ok(())
    }
}

#[cfg(test)]
mod scratch_properties {
    use super::*;
    use proptest::prelude::*;

    fn scratch_dir() -> impl Strategy<Value = String> {
        "[a-zA-Z0-9]{1,12}".prop_map(|suffix| format!("/tmp/nix-shell.{suffix}"))
    }

    proptest! {
        /// Two activations that differ only in their scratch directory leave
        /// the same environment, so they produce the same action key.
        #[test]
        fn activations_differing_only_in_scratch_dir_are_equal(
            first in scratch_dir(),
            second in scratch_dir(),
            rest in proptest::collection::hash_map("[A-Z_]{1,10}", "[ -~]{0,12}", 0..8),
        ) {
            let build = |dir: &str| {
                let mut environment = rest.clone();
                for name in NIX_SCRATCH_VARS {
                    environment.insert(name.to_string(), dir.to_string());
                }
                drop_activation_scratch(&mut environment);
                environment
            };
            let (a, b) = (build(&first), build(&second));
            prop_assert_eq!(&a, &b);
            prop_assert!(NIX_SCRATCH_VARS.iter().all(|name| !a.contains_key(*name)
                || rest.contains_key(*name)));
        }

        /// Dropping is idempotent and never touches a variable whose value is
        /// not a nix-shell scratch directory.
        #[test]
        fn only_scratch_values_are_dropped(
            environment in proptest::collection::hash_map("[A-Z_]{1,10}", "[ -~]{0,16}", 0..10),
        ) {
            let mut once = environment.clone();
            drop_activation_scratch(&mut once);
            let mut twice = once.clone();
            drop_activation_scratch(&mut twice);
            prop_assert_eq!(&once, &twice);
            for (name, value) in &environment {
                let scratch = NIX_SCRATCH_VARS.contains(&name.as_str())
                    && Path::new(value)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("nix-shell"));
                prop_assert_eq!(once.contains_key(name), !scratch);
            }
        }
    }
}
