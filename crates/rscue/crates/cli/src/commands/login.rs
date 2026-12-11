//! `rscue login`: stores a CUE registry token in `logins.json`, like Go `cue login`.

use rscue_loader::auth::{CueLogins, Environment, RegistryLogin, RegistryOAuth, logins_path};
use rscue_loader::{CueRegistryConfig, LoaderError};

use crate::args::LoginArgs;
use crate::error::CliError;
use crate::traits::{CliCommand, CliContext};

/// Executes `rscue login [registry] [--token TOKEN]`.
#[derive(Clone, Debug)]
pub struct LoginCommand {
    args: LoginArgs,
}

impl LoginCommand {
    pub fn new(args: LoginArgs) -> Self {
        Self { args }
    }
}

/// Go `cue login`'s token check: `^\w{2,10}v\d{1,3}_.+$`, e.g. `appv1_...`.
fn is_token_format(token: &str) -> bool {
    let bytes = token.as_bytes();
    let is_word = |b: &u8| b.is_ascii_alphanumeric() || *b == b'_';
    (2..=10).any(|prefix| {
        bytes.len() > prefix
            && bytes[..prefix].iter().all(is_word)
            && bytes[prefix] == b'v'
            && (1..=3).any(|digits| {
                let rest = &bytes[prefix + 1..];
                rest.len() > digits + 1
                    && rest[..digits].iter().all(u8::is_ascii_digit)
                    && rest[digits] == b'_'
                    && !rest[digits + 1..].contains(&b'\n')
            })
    })
}

/// A loader error's own message, without the category prefix `LoaderError` displays, so the
/// wording matches Go `cue login`.
fn plain_message(err: LoaderError) -> String {
    match err {
        LoaderError::AuthError { message } | LoaderError::RegistryError { message, .. } => message,
        other => other.to_string(),
    }
}

/// A failure reported as a plain message.
fn failure(text: String) -> CliError {
    CliError::Usage(text)
}

impl CliCommand for LoginCommand {
    fn name(&self) -> &'static str {
        "login"
    }

    fn execute(&self, ctx: &mut CliContext<'_>) -> Result<i32, CliError> {
        let config = match &self.args.registry {
            // An argument is a simple registry spec with no catch-all default, as in Go's
            // `ParseCUERegistry(arg, "")`.
            Some(registry) => CueRegistryConfig::parse_simple_with_default(registry, None)
                .map_err(|e| failure(plain_message(e)))?,
            None => CueRegistryConfig::from_env()
                .map_err(|e| failure(format!("bad value for registry: {}", plain_message(e))))?,
        };
        let hosts = config.hosts();
        let host = match hosts.as_slice() {
            [] => return Err(failure("no CUE registry to log into".into())),
            [host] => host,
            _ => return Err(failure("need a single CUE registry to log into".into())),
        };
        let env = Environment::process();
        let path = logins_path(&env).map_err(|e| {
            failure(format!(
                "cannot find the path to store CUE registry logins: {}",
                plain_message(e)
            ))
        })?;

        let mut login = match self.args.token.as_deref() {
            // `--token=""` is refused: it is an easy mistake via `--token=${UNSET_VAR}`.
            Some("") => return Err(failure("the --token flag needs a non-empty string".into())),
            // Registry-generated tokens carry no expiry, so none is stored.
            Some(token) if is_token_format(token) => RegistryLogin {
                access_token: token.to_owned(),
                ..RegistryLogin::default()
            },
            Some(_) => {
                return Err(failure(
                    "unknown token format, expected a prefix like appv1_".into(),
                ));
            }
            None => {
                let oauth = RegistryOAuth::new(&host.name, host.insecure);
                let device = oauth.device_authorization().map_err(|e| {
                    failure(format!(
                        "cannot start the OAuth2 device flow: {}",
                        plain_message(e)
                    ))
                })?;
                ctx.stdout.write_str(&format!(
                    "Enter the code {} via: {}\nOr just open: {}\n\n",
                    device.user_code, device.verification_uri, device.verification_uri_complete
                ))?;
                ctx.stdout.flush()?;
                oauth.device_access_token(&device).map_err(|e| {
                    failure(format!(
                        "cannot obtain the OAuth2 token: {}",
                        plain_message(e)
                    ))
                })?
            }
        };
        login.truncate_expiry_to_seconds();
        CueLogins::update(&path, &host.name, login).map_err(|e| {
            failure(format!(
                "cannot store CUE registry logins: {}",
                plain_message(e)
            ))
        })?;
        ctx.stdout.write_str(&format!(
            "Login for {} stored in {}\n",
            host.name,
            path.display()
        ))?;
        ctx.stdout.flush()?;
        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use super::is_token_format;

    #[test]
    fn token_format_matches_go_pattern() {
        for ok in [
            "appv1_x",
            "abcv12_x",
            "a_b_c_d_e_v123_secret",
            "1234567890v1_x",
        ] {
            assert!(is_token_format(ok), "{ok}");
        }
        for bad in [
            "appv1_",
            "av1_x",
            "appv1x",
            "app_x",
            "appv1234_x",
            "12345678901v1_x",
            "appv1_a\nb",
            "app-v1_x",
        ] {
            assert!(!is_token_format(bad), "{bad}");
        }
    }
}
