//! Secrets provider setup commands

use crate::cli::{CliError, SecretsProvider};
use std::path::{Path, PathBuf};

/// Execute the secrets setup command.
///
/// Nothing is downloaded: the secret providers are read through SecretSpec,
/// which uses the provider's own CLI or SDK. Setup checks the one thing a CI
/// job can be missing before the first secret is read.
///
/// # Errors
///
/// Returns an error if the provider cannot be used as configured.
pub fn execute_secrets_setup(provider: SecretsProvider) -> Result<(), CliError> {
    match provider {
        SecretsProvider::Onepassword => setup_onepassword(),
        SecretsProvider::Infisical => setup_infisical(),
    }
}

/// Set up 1Password by checking that the `op` CLI is installed.
///
/// cuenv reads 1Password secrets through the `op` command, which authenticates
/// with `OP_SERVICE_ACCOUNT_TOKEN`, a Connect server, or the desktop app.
fn setup_onepassword() -> Result<(), CliError> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    match find_executable("op", &path) {
        Some(op) => {
            cuenv_events::println_redacted(&format!("1Password CLI found at {}.", op.display()));
            if std::env::var_os("OP_SERVICE_ACCOUNT_TOKEN").is_some() {
                cuenv_events::println_redacted(
                    "cuenv will authenticate with OP_SERVICE_ACCOUNT_TOKEN.",
                );
            }
            Ok(())
        }
        None => Err(CliError::config(
            "The 1Password CLI (`op`) is not on PATH. cuenv reads 1Password secrets through \
             it; install it from https://developer.1password.com/docs/cli/get-started/ (in CI, \
             add a step that installs it before cuenv runs).",
        )),
    }
}

/// Find an executable called `name` in the `path` search list.
fn find_executable(name: &str, path: &std::ffi::OsStr) -> Option<PathBuf> {
    std::env::split_paths(path)
        .map(|directory| directory.join(name))
        .find(|candidate| is_executable_file(candidate))
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    path.is_file() || path.with_extension("exe").is_file()
}

/// Set up Infisical by validating the authentication environment, with the
/// same precedence the resolver applies (see
/// `cuenv_secretspec::InfisicalAuthMethod`).
#[cfg(feature = "infisical")]
fn setup_infisical() -> Result<(), CliError> {
    use cuenv_secretspec::InfisicalAuthMethod;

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
                "cuenv will use INFISICAL_MACHINE_IDENTITY_ID and INFISICAL_JWT.",
            );
            Ok(())
        }
        Ok(InfisicalAuthMethod::Token) => {
            cuenv_events::println_redacted("Infisical token environment detected.");
            cuenv_events::println_redacted("cuenv will use INFISICAL_TOKEN.");
            Ok(())
        }
        Err(error) if error.needs_native() => {
            cuenv_events::println_redacted("Infisical authentication environment detected.");
            cuenv_events::println_redacted(&format!("{error}."));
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
    use super::find_executable;
    use std::ffi::OsString;

    #[cfg(unix)]
    #[test]
    fn find_executable_returns_the_first_executable_match() {
        use std::os::unix::fs::PermissionsExt;

        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        // A non-executable file of the same name is skipped.
        std::fs::write(first.path().join("op"), "").unwrap();
        let executable = second.path().join("op");
        std::fs::write(&executable, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();

        let path = std::env::join_paths([first.path(), second.path()]).unwrap();
        assert_eq!(find_executable("op", &path), Some(executable));
    }

    #[test]
    fn find_executable_is_none_when_absent() {
        let empty = tempfile::tempdir().unwrap();
        let path = std::env::join_paths([empty.path()]).unwrap();
        assert_eq!(find_executable("op", &path), None);
        assert_eq!(find_executable("op", &OsString::new()), None);
    }
}
