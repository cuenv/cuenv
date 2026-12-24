//! Secrets provider setup commands

use crate::cli::{CliError, SecretsProvider};
use std::process::{Command, Stdio};

/// The program cuenv runs to read 1Password secrets.
const OP_PROGRAM: &str = "op";
/// Environment variable carrying a 1Password service account token.
const OP_SERVICE_ACCOUNT_TOKEN: &str = "OP_SERVICE_ACCOUNT_TOKEN";

/// How the `op` CLI authenticates, decided from the process environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OnePasswordAuth {
    /// `OP_SERVICE_ACCOUNT_TOKEN` is set, as in CI.
    ServiceAccount,
    /// No token: the user's own session or the desktop app integration.
    Interactive,
}

impl OnePasswordAuth {
    fn from_process_env() -> Self {
        match std::env::var_os(OP_SERVICE_ACCOUNT_TOKEN) {
            Some(token) if !token.is_empty() => Self::ServiceAccount,
            _ => Self::Interactive,
        }
    }
}

/// Execute the secrets setup command.
///
/// # Errors
///
/// Returns an error if the provider's tooling or credentials are not usable.
pub fn execute_secrets_setup(provider: SecretsProvider) -> Result<(), CliError> {
    match provider {
        SecretsProvider::Onepassword => {
            check_onepassword(OP_PROGRAM, OnePasswordAuth::from_process_env())
        }
        SecretsProvider::Infisical => setup_infisical(),
    }
}

/// Check that `op` is installed and, with a service account token, that the
/// token works. Without a token the check stops at the installed CLI: a user
/// may still be signed in through the 1Password desktop app, which only
/// `op read` can tell.
///
/// The CLI's error output is never quoted: it can echo credentials.
fn check_onepassword(program: &str, auth: OnePasswordAuth) -> Result<(), CliError> {
    let version = run_op(program, "--version")?;
    if !version.status.success() {
        return Err(CliError::config(format!(
            "`{program} --version` failed ({})",
            describe_exit(version.status)
        )));
    }
    cuenv_events::println_redacted(&format!(
        "1Password CLI {} found.",
        String::from_utf8_lossy(&version.stdout).trim()
    ));

    match auth {
        OnePasswordAuth::ServiceAccount => {
            let whoami = run_op(program, "whoami")?;
            if !whoami.status.success() {
                return Err(CliError::config(format!(
                    "`op whoami` failed with {OP_SERVICE_ACCOUNT_TOKEN} set ({}). Check that the \
                     token is valid and not revoked. Run `op whoami` yourself to see the details.",
                    describe_exit(whoami.status)
                )));
            }
            cuenv_events::println_redacted(&format!(
                "Authenticated with {OP_SERVICE_ACCOUNT_TOKEN}."
            ));
        }
        OnePasswordAuth::Interactive => {
            cuenv_events::println_redacted(&format!(
                "{OP_SERVICE_ACCOUNT_TOKEN} is not set; cuenv will use your signed-in `op` session."
            ));
        }
    }
    Ok(())
}

/// Run `program` with one argument; only a CLI that cannot start is an error.
fn run_op(program: &str, argument: &str) -> Result<std::process::Output, CliError> {
    Command::new(program)
        .arg(argument)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                CliError::config(
                    "1Password CLI not found (`op` command unavailable). cuenv reads 1Password \
                     secrets with the `op` CLI: install it from \
                     https://developer.1password.com/docs/cli/get-started/ and retry.",
                )
            } else {
                CliError::config(format!("Failed to execute `{program} {argument}`: {error}"))
            }
        })
}

fn describe_exit(status: std::process::ExitStatus) -> String {
    status.code().map_or_else(
        || "terminated by a signal".to_string(),
        |code| format!("exit status {code}"),
    )
}

/// Set up Infisical by validating the authentication environment, with the
/// same precedence the resolver applies (see
/// `cuenv_infisical::InfisicalAuthMethod`).
#[cfg(feature = "infisical")]
fn setup_infisical() -> Result<(), CliError> {
    use cuenv_infisical::InfisicalAuthMethod;

    match InfisicalAuthMethod::from_process_env() {
        Ok(InfisicalAuthMethod::Universal) => {
            cuenv_events::println_redacted("Infisical Universal Auth environment detected.");
            cuenv_events::println_redacted(
                "cuenv will use INFISICAL_CLIENT_ID and INFISICAL_CLIENT_SECRET.",
            );
            Ok(())
        }
        Ok(InfisicalAuthMethod::Oidc) => {
            cuenv_events::println_redacted("Infisical OIDC Auth environment detected.");
            cuenv_events::println_redacted(
                "cuenv will use INFISICAL_MACHINE_IDENTITY_ID and INFISICAL_AUTH_JWT.",
            );
            Ok(())
        }
        Ok(InfisicalAuthMethod::Token) => {
            cuenv_events::println_redacted("Infisical token environment detected.");
            cuenv_events::println_redacted("cuenv will use INFISICAL_TOKEN.");
            Ok(())
        }
        Err(error) => Err(CliError::config(format!("{error}."))),
    }
}

#[cfg(not(feature = "infisical"))]
fn setup_infisical() -> Result<(), CliError> {
    Err(CliError::config(
        "This cuenv was built without Infisical support (the `infisical` feature).",
    ))
}

#[cfg(test)]
mod tests {
    use super::{OnePasswordAuth, check_onepassword};

    #[test]
    fn missing_op_reports_how_to_install_it() {
        let error = check_onepassword("cuenv-no-such-op", OnePasswordAuth::Interactive)
            .unwrap_err()
            .to_string();
        assert!(error.contains("1Password CLI not found"), "{error}");
        assert!(error.contains("developer.1password.com"), "{error}");
    }

    #[cfg(unix)]
    mod with_fake_op {
        use super::super::{OnePasswordAuth, check_onepassword};
        use std::os::unix::fs::PermissionsExt;

        fn fake_op(directory: &std::path::Path, whoami_status: u8) -> String {
            let path = directory.join("op");
            std::fs::write(
                &path,
                format!(
                    "#!/bin/sh\ncase \"$1\" in\n  --version) echo 2.99.0 ;;\n  whoami) echo \"token=LEAKED\" >&2; exit {whoami_status} ;;\nesac\n"
                ),
            )
            .unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            wait_until_runnable(&path);
            path.to_string_lossy().into_owned()
        }

        /// Waits until `path` can be executed.
        ///
        /// A process another thread forks while this one has the script open
        /// for writing inherits that descriptor until it calls `exec`, and
        /// running the script in that window fails with "text file busy". The
        /// window closes by itself, so a few retries are enough.
        fn wait_until_runnable(path: &std::path::Path) {
            for _ in 0..5_000 {
                match std::process::Command::new(path).arg("--version").output() {
                    Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                    _ => return,
                }
            }
        }

        #[test]
        fn a_fake_cli_runs_while_other_threads_start_processes() {
            let failures = std::sync::atomic::AtomicUsize::new(0);
            std::thread::scope(|scope| {
                for _ in 0..16 {
                    scope.spawn(|| {
                        for _ in 0..40 {
                            let directory = tempfile::tempdir().unwrap();
                            let op = fake_op(directory.path(), 1);
                            if check_onepassword(&op, OnePasswordAuth::Interactive).is_err() {
                                failures.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            }
                        }
                    });
                }
            });
            assert_eq!(failures.load(std::sync::atomic::Ordering::SeqCst), 0);
        }

        #[test]
        fn interactive_setup_only_needs_the_cli() {
            let directory = tempfile::tempdir().unwrap();
            let op = fake_op(directory.path(), 1);
            assert!(check_onepassword(&op, OnePasswordAuth::Interactive).is_ok());
        }

        #[test]
        fn service_account_setup_requires_a_working_token() {
            let directory = tempfile::tempdir().unwrap();
            let working = fake_op(directory.path(), 0);
            assert!(check_onepassword(&working, OnePasswordAuth::ServiceAccount).is_ok());

            let broken_directory = tempfile::tempdir().unwrap();
            let broken = fake_op(broken_directory.path(), 1);
            let error = check_onepassword(&broken, OnePasswordAuth::ServiceAccount)
                .unwrap_err()
                .to_string();
            assert!(error.contains("exit status 1"), "{error}");
            assert!(!error.contains("LEAKED"), "{error}");
        }
    }
}
