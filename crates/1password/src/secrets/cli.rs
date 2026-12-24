use cuenv_secrets::{ResolveSecret, SecretError};
use std::collections::{BTreeSet, HashMap};
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::Mutex;

/// How long an `op` call may take before cuenv says what it is waiting for,
/// and before it gives up.
///
/// `op` can wait on a person: the 1Password app asking to unlock or approve.
/// The limit leaves time for that, and stops a run that nobody will answer.
#[derive(Debug, Clone, Copy)]
pub(super) struct Patience {
    /// After this the person is told which variable is waiting.
    pub(super) notice_after: Duration,
    /// After this `op` is stopped and the secret fails.
    pub(super) give_up_after: Duration,
}

impl Default for Patience {
    fn default() -> Self {
        Self {
            notice_after: Duration::from_secs(5),
            give_up_after: Duration::from_secs(120),
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct CliResolver {
    auth_state: Mutex<HashMap<BTreeSet<String>, CliAuthState>>,
    patience: Patience,
}

#[derive(Debug, Clone, Default)]
enum CliAuthState {
    #[default]
    Unknown,
    Authenticated,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum AuthCheck {
    Authenticated,
    SignedOut,
    Failed(String),
}

enum CliCommandError {
    NotFound,
    Failed(String),
    /// `op` did not answer within the limit and was stopped.
    TimedOut(Duration),
    Other(std::io::Error),
}

impl CliResolver {
    #[cfg(test)]
    pub(super) fn with_patience(patience: Patience) -> Self {
        Self {
            patience,
            ..Self::default()
        }
    }

    /// Resolve a single reference through the `op` CLI.
    pub(super) async fn resolve(
        &self,
        request: ResolveSecret<'_>,
        reference: &str,
    ) -> Result<String, SecretError> {
        let name = request.name;
        tracing::debug!(name = name, reference = reference, "1Password CLI read");

        match self.read_reference(request, reference).await {
            Ok(secret) => Ok(secret),
            Err(CliCommandError::NotFound) => {
                Err(SecretError::resolution_failed(name, missing_op_message()))
            }
            Err(CliCommandError::Failed(details)) => Err(SecretError::resolution_failed(
                name,
                format!("op CLI failed: {details}"),
            )),
            Err(CliCommandError::TimedOut(limit)) => Err(SecretError::resolution_failed(
                name,
                timed_out_message(limit),
            )),
            Err(CliCommandError::Other(e)) => Err(SecretError::resolution_failed(
                name,
                format!("Failed to execute op CLI: {e}"),
            )),
        }
    }

    /// Ensure CLI auth is valid for the caller's environment policy.
    ///
    /// Returns `Some(secret_value)` when auth bootstrap consumed the current
    /// secret read, allowing caller to skip a second `op read` call.
    pub(super) async fn ensure_authenticated(
        &self,
        request: ResolveSecret<'_>,
        reference: &str,
    ) -> Result<Option<String>, SecretError> {
        let name = request.name;
        let mut states = self.auth_state.lock().await;
        let state = states.entry(request.withheld_env.clone()).or_default();
        match state {
            CliAuthState::Authenticated => return Ok(None),
            CliAuthState::Failed(message) => {
                return Err(SecretError::resolution_failed(name, message.clone()));
            }
            CliAuthState::Unknown => {}
        }

        match self.check_auth(request).await {
            Ok(AuthCheck::Authenticated) => {
                *state = CliAuthState::Authenticated;
                Ok(None)
            }
            Ok(AuthCheck::SignedOut) => {
                self.bootstrap_signed_out_session(request, reference, state)
                    .await
            }
            Ok(AuthCheck::Failed(details)) | Err(CliCommandError::Failed(details)) => fail_auth(
                name,
                state,
                format!(
                    "1Password CLI authentication check failed (`op whoami`). \
                    Run `op signin` and retry. Details: {details}"
                ),
            ),
            Err(CliCommandError::NotFound) => fail_auth(name, state, missing_op_message()),
            Err(CliCommandError::TimedOut(limit)) => {
                fail_auth(name, state, timed_out_message(limit))
            }
            Err(CliCommandError::Other(e)) => fail_auth(
                name,
                state,
                format!(
                    "Failed to execute 1Password CLI authentication check (`op whoami`): {e}. \
                    Run `op signin` and retry."
                ),
            ),
        }
    }

    async fn check_auth(&self, request: ResolveSecret<'_>) -> Result<AuthCheck, CliCommandError> {
        let output =
            command_output(Command::new("op").arg("whoami"), request, self.patience).await?;

        if output.status.success() {
            return Ok(AuthCheck::Authenticated);
        }

        // The error output is read to tell "signed out" from other failures,
        // but never quoted (see `exit_details`).
        if String::from_utf8_lossy(&output.stderr)
            .to_lowercase()
            .contains("not signed in")
        {
            Ok(AuthCheck::SignedOut)
        } else {
            Ok(AuthCheck::Failed(exit_details(output.status)))
        }
    }

    async fn bootstrap_signed_out_session(
        &self,
        request: ResolveSecret<'_>,
        reference: &str,
        state: &mut CliAuthState,
    ) -> Result<Option<String>, SecretError> {
        let name = request.name;
        match self.read_reference(request, reference).await {
            Ok(secret) => {
                *state = CliAuthState::Authenticated;
                Ok(Some(secret))
            }
            Err(CliCommandError::NotFound) => fail_auth(name, state, missing_op_message()),
            Err(CliCommandError::TimedOut(limit)) => {
                fail_auth(name, state, timed_out_message(limit))
            }
            Err(CliCommandError::Failed(details)) => fail_auth(
                name,
                state,
                format!(
                    "1Password CLI authentication check failed (`op whoami`) and \
                    bootstrap secret read failed. Run `op signin` and retry. \
                    Details: {details}"
                ),
            ),
            Err(CliCommandError::Other(e)) => fail_auth(
                name,
                state,
                format!(
                    "Failed to execute 1Password bootstrap secret read (`op read`): {e}. \
                    Run `op signin` and retry."
                ),
            ),
        }
    }

    async fn read_reference(
        &self,
        request: ResolveSecret<'_>,
        reference: &str,
    ) -> Result<String, CliCommandError> {
        let output = command_output(
            Command::new("op").args(["read", reference]),
            request,
            self.patience,
        )
        .await?;

        if output.status.success() {
            let secret = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if secret.is_empty() {
                // A field can be empty on purpose, so this is accepted; the
                // name is shown, never the value.
                cuenv_events::eprintln_redacted(&format!(
                    "Warning: 1Password returned an empty value for {}",
                    request.name
                ));
            }
            return Ok(secret);
        }

        Err(CliCommandError::Failed(exit_details(output.status)))
    }
}

/// Runs `op`, saying which secret is waited for when it is slow, and stopping
/// it (it is killed when the call is dropped) when it never answers.
async fn command_output(
    command: &mut Command,
    request: ResolveSecret<'_>,
    patience: Patience,
) -> Result<std::process::Output, CliCommandError> {
    request.withhold_from(command);
    command.kill_on_drop(true);
    let run = command.output();
    tokio::pin!(run);
    let answer = if let Ok(answer) = tokio::time::timeout(patience.notice_after, &mut run).await {
        answer
    } else {
        cuenv_events::eprintln_redacted(&format!(
            "Waiting for 1Password to resolve {}: unlock or approve the request in the 1Password app",
            request.name
        ));
        let remaining = patience.give_up_after.saturating_sub(patience.notice_after);
        match tokio::time::timeout(remaining, &mut run).await {
            Ok(answer) => answer,
            Err(_) => return Err(CliCommandError::TimedOut(patience.give_up_after)),
        }
    };
    answer.map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CliCommandError::NotFound
        } else {
            CliCommandError::Other(e)
        }
    })
}

fn fail_auth(
    name: &str,
    state: &mut CliAuthState,
    message: String,
) -> Result<Option<String>, SecretError> {
    *state = CliAuthState::Failed(message.clone());
    Err(SecretError::resolution_failed(name, message))
}

/// How a failed `op` run is described in an error: its exit status only.
///
/// The CLI's error output is deliberately not quoted: it can echo the
/// reference, the credentials in use or part of the secret, and nothing is
/// registered for redaction yet, because the secret was never resolved. Run
/// `op` yourself to see its output.
fn exit_details(status: std::process::ExitStatus) -> String {
    let exit = status.code().map_or_else(
        || "was terminated by a signal".to_string(),
        |code| format!("exited with status {code}"),
    );
    format!(
        "the 1Password CLI {exit}; its error output is not shown because it can contain secret \
         material (run `op` yourself to see it)"
    )
}

fn missing_op_message() -> String {
    "1Password CLI not found (`op` command unavailable). Install the 1Password CLI and retry."
        .to_string()
}

fn timed_out_message(limit: Duration) -> String {
    format!(
        "the 1Password CLI did not answer within {} seconds and was stopped. \
         Unlock 1Password or approve the request when it asks, or run `op signin`, and retry.",
        limit.as_secs()
    )
}
