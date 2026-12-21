//! OCI registry authentication with Go `cue` parity: `cue login` tokens from `logins.json`
//! (`internal/cueconfig`), falling back to Docker/OCI credentials (`ociauth`).

mod challenge;
pub mod docker;
pub mod logins;
pub mod oauth;
pub(crate) mod scope;
pub(crate) mod transport;

use std::collections::HashMap;
use std::io::Read;
use std::process::Command;
use std::sync::Arc;

use ureq::http::{Response, StatusCode};

pub use docker::{
    CredentialEntry, CredentialHelper, CredentialHelperError, DockerConfig, ExecCredentialHelper,
};
pub use logins::{CueLogins, RegistryLogin, config_dir, logins_path};
pub use oauth::{DeviceAuthorization, RegistryOAuth};

use crate::LoaderError;
use crate::module::go_quote;

/// Formats common JSON syntax errors in credential files using Go's wording.
fn json_syntax_error(bytes: &[u8], error: &serde_json::Error) -> Option<String> {
    if error.is_eof() {
        return Some("unexpected end of JSON input".to_owned());
    }
    let message = error.to_string();
    let line = bytes
        .split(|&byte| byte == b'\n')
        .nth(error.line().checked_sub(1)?)?;
    let column = error.column().checked_sub(1)?;
    let character = go_quote(&char::from(*line.get(column)?).to_string(), '\'');
    if message.starts_with("expected value at line ") {
        return Some(format!(
            "invalid character {character} looking for beginning of value"
        ));
    }
    if message.starts_with("expected ident at line ") {
        for literal in ["null", "true", "false"] {
            for length in 1..literal.len() {
                if line[..column].ends_with(&literal.as_bytes()[..length]) {
                    let expected = char::from(literal.as_bytes()[length]);
                    return Some(format!(
                        "invalid character {character} in literal {literal} (expecting '{expected}')"
                    ));
                }
            }
        }
    }
    None
}

/// The environment variables auth reads: this process's, or a fixed set (for tests and embedders).
#[derive(Clone, Default)]
pub struct Environment {
    /// `None` means the process environment.
    vars: Option<Arc<HashMap<String, String>>>,
}

/// Names only: values such as `DOCKER_AUTH_CONFIG` hold credentials.
impl std::fmt::Debug for Environment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.vars {
            Some(vars) => {
                let mut names: Vec<&str> = vars.keys().map(String::as_str).collect();
                names.sort_unstable();
                f.debug_tuple("Environment").field(&names).finish()
            }
            None => f.write_str("Environment(process)"),
        }
    }
}

impl Environment {
    /// This process's environment.
    #[must_use]
    pub fn process() -> Self {
        Self::default()
    }

    /// A fixed set of variables; anything else is unset. Child processes (credential helpers)
    /// get exactly these.
    pub fn from_vars<K: Into<String>, V: Into<String>>(
        vars: impl IntoIterator<Item = (K, V)>,
    ) -> Self {
        let vars = vars
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect();
        Self {
            vars: Some(Arc::new(vars)),
        }
    }

    /// A variable's value; empty counts as unset, as in Go `cue`.
    #[must_use]
    pub fn var(&self, key: &str) -> Option<String> {
        match &self.vars {
            Some(vars) => vars.get(key).cloned(),
            None => std::env::var(key).ok(),
        }
        .filter(|v| !v.is_empty())
    }

    /// Gives a child process this environment.
    fn apply(&self, command: &mut Command) {
        if let Some(vars) = &self.vars {
            command.env_clear().envs(vars.iter());
        }
    }
}

/// The HTTP client registry and token requests share.
pub(crate) fn http_agent() -> ureq::Agent {
    // ureq is built without a bundled crypto provider, so hand it the same aws-lc-rs provider
    // the rest of cuenv uses rather than relying on a process-wide default being installed.
    let tls = ureq::tls::TlsConfig::builder()
        .unversioned_rustls_crypto_provider(std::sync::Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .build();
    let config = ureq::Agent::config_builder()
        .tls_config(tls)
        .http_status_as_error(false)
        .timeout_global(Some(std::time::Duration::from_secs(30)))
        .user_agent("rscue-loader/0.1")
        .accept(ureq::config::AutoHeaderValue::None)
        // Keep Content-Encoding available for partial-response validation.
        .accept_encoding("gzip")
        .redirect_auth_headers(ureq::config::RedirectAuthHeaders::Never)
        .build();
    ureq::Agent::new_with_config(config)
}

/// A lifetime or interval in seconds sent by a server, capped at `i32::MAX` (about 68 years) as
/// Go's `oauth2` caps `expires_in`, so adding it to the current time cannot overflow.
pub(crate) fn server_duration(seconds: u64) -> std::time::Duration {
    std::time::Duration::from_secs(seconds.min(i32::MAX as u64))
}

/// An `Authorization: Basic` header value.
pub(crate) fn basic_auth(username: &str, password: &str) -> String {
    use base64::Engine as _;
    let credentials =
        base64::engine::general_purpose::STANDARD.encode(format!("{username}:{password}"));
    format!("Basic {credentials}")
}

/// Reads a token or OAuth response body, capped at 1 MiB like Go's `oauth2`.
fn read_limited(response: &mut Response<ureq::Body>) -> Result<Vec<u8>, ureq::Error> {
    read_http_body(response, 1 << 20)
}

/// Go's OCI client decompresses whole gzip responses. A partial response describes encoded bytes.
pub(crate) fn gzip_response(response: &Response<ureq::Body>) -> bool {
    response.status() != StatusCode::PARTIAL_CONTENT
        && response
            .headers()
            .get("content-encoding")
            .is_some_and(|value| value == "gzip")
}

pub(crate) fn read_http_body(
    response: &mut Response<ureq::Body>,
    limit: u64,
) -> Result<Vec<u8>, ureq::Error> {
    if !gzip_response(response) {
        return response.body_mut().with_config().limit(limit).read_to_vec();
    }
    let mut bytes = Vec::new();
    flate2::read::MultiGzDecoder::new(response.body_mut().as_reader())
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(ureq::Error::BodyExceedsLimit(limit));
    }
    Ok(bytes)
}

fn auth_error(message: impl Into<String>) -> LoaderError {
    LoaderError::AuthError {
        message: message.into(),
    }
}
