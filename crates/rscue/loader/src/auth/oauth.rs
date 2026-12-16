//! OAuth 2.0 against a CUE registry's login endpoints (Go `cueconfig.RegistryOAuthConfig` with
//! `golang.org/x/oauth2`): refreshing `cue login` tokens and the device authorization flow.

use std::fmt;
use std::time::Instant;

use chrono::Utc;
use serde::Deserialize;
use ureq::Agent;

use super::{RegistryLogin, auth_error, http_agent, read_limited, server_duration};
use crate::LoaderError;
use crate::module::go_quote;

/// `Authorization` for an empty client ID and secret, which `oauth2` tries first.
const EMPTY_CLIENT_BASIC: &str = "Basic Og==";

/// The OAuth endpoints of one CUE registry host.
#[derive(Clone, Debug)]
pub struct RegistryOAuth {
    agent: Agent,
    /// `http(s)://host`.
    base: String,
}

/// A started device authorization: show `user_code` and `verification_uri` to the user, then
/// call [`RegistryOAuth::device_access_token`].
#[derive(Clone)]
pub struct DeviceAuthorization {
    /// The device code.
    pub device_code: String,
    /// The user code.
    pub user_code: String,
    /// The verification uri.
    pub verification_uri: String,
    /// The verification uri complete.
    pub verification_uri_complete: String,
    /// The expires at.
    pub expires_at: Option<Instant>,
    /// Seconds between polls.
    pub interval: u64,
}

impl fmt::Debug for DeviceAuthorization {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceAuthorization")
            .field("device_code", &"<redacted>")
            .field("user_code", &self.user_code)
            .field("verification_uri", &self.verification_uri)
            .field("verification_uri_complete", &self.verification_uri_complete)
            .field("expires_at", &self.expires_at)
            .field("interval", &self.interval)
            .finish()
    }
}

/// A failed token request, displayed like Go's `oauth2.RetrieveError`.
#[derive(Debug)]
enum TokenError {
    Retrieve {
        status: u16,
        code: String,
        description: String,
        uri: String,
        body: String,
    },
    Other(String),
}

impl fmt::Display for TokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Retrieve {
                code,
                description,
                uri,
                ..
            } if !code.is_empty() => {
                write!(f, "oauth2: {}", go_quote(code, '"'))?;
                for extra in [description, uri] {
                    if !extra.is_empty() {
                        write!(f, " {}", go_quote(extra, '"'))?;
                    }
                }
                Ok(())
            }
            Self::Retrieve { status, body, .. } => {
                let reason = ureq::http::StatusCode::from_u16(*status)
                    .ok()
                    .and_then(|s| s.canonical_reason())
                    .unwrap_or_default();
                write!(
                    f,
                    "oauth2: cannot fetch token: {status} {reason}\nResponse: {body}"
                )
            }
            Self::Other(message) => f.write_str(message),
        }
    }
}

#[derive(Deserialize, Default)]
struct TokenJson {
    #[serde(default)]
    access_token: String,
    #[serde(default)]
    token_type: String,
    #[serde(default)]
    refresh_token: String,
    /// A number or a numeric string.
    #[serde(default)]
    expires_in: Option<serde_json::Value>,
    #[serde(default)]
    error: String,
    #[serde(default)]
    error_description: String,
    #[serde(default)]
    error_uri: String,
}

fn seconds(value: Option<&serde_json::Value>) -> u64 {
    match value {
        Some(serde_json::Value::Number(n)) => n.as_u64().unwrap_or(0),
        Some(serde_json::Value::String(s)) => s.parse().unwrap_or(0),
        _ => 0,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AuthInHeader {
    Yes,
    No,
}

/// The `Insecure` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Insecure {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

impl RegistryOAuth {
    /// The endpoints of `host` (`host[:port]`), over plain HTTP if `insecure`.
    #[must_use]
    pub fn new(host: &str, insecure: Insecure) -> Self {
        let insecure = matches!(insecure, Insecure::Yes);
        Self::with_agent(http_agent(), if insecure { "http" } else { "https" }, host)
    }

    pub(crate) fn with_agent(agent: Agent, scheme: &str, host: &str) -> Self {
        Self {
            agent,
            base: format!("{scheme}://{host}"),
        }
    }

    fn token_url(&self) -> String {
        format!("{}/login/oauth/token", self.base)
    }

    /// Exchanges a refresh token for a new token. Without a new refresh token in the response,
    /// the old one is kept.
    ///
    /// # Errors
    ///
    /// Returns an error if refresh fails.
    pub fn refresh(&self, refresh_token: &str) -> Result<RegistryLogin, LoaderError> {
        if refresh_token.is_empty() {
            return Err(auth_error(
                "oauth2: token expired and refresh token is not set",
            ));
        }
        self.retrieve_token(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
        ])
        .map_err(|e| auth_error(e.to_string()))
    }

    /// Starts the device flow at `/login/device/code` (RFC 8628 §3.1).
    ///
    /// # Errors
    ///
    /// Returns an error if device authorization fails.
    pub fn device_authorization(&self) -> Result<DeviceAuthorization, LoaderError> {
        #[derive(Deserialize)]
        struct Response {
            #[serde(default)]
            device_code: String,
            #[serde(default)]
            user_code: String,
            #[serde(default)]
            verification_uri: String,
            /// A common misspelling, used only without `verification_uri` (as Go's `oauth2`).
            #[serde(default)]
            verification_url: String,
            #[serde(default)]
            verification_uri_complete: String,
            #[serde(default)]
            expires_in: u64,
            #[serde(default)]
            interval: u64,
        }
        let started = Instant::now();
        let url = format!("{}/login/device/code", self.base);
        let mut response = self
            .agent
            .post(&url)
            .header("Accept", "application/json")
            .send_form([("client_id", "")])
            .map_err(|e| auth_error(e.to_string()))?;
        let status = response.status().as_u16();
        let body = read_limited(&mut response).map_err(|e| auth_error(e.to_string()))?;
        if !(200..300).contains(&status) {
            return Err(auth_error(retrieve_error(status, &body).to_string()));
        }
        let parsed: Response =
            serde_json::from_slice(&body).map_err(|e| auth_error(format!("unmarshal {e}")))?;
        Ok(DeviceAuthorization {
            device_code: parsed.device_code,
            user_code: parsed.user_code,
            verification_uri: if parsed.verification_uri.is_empty() {
                parsed.verification_url
            } else {
                parsed.verification_uri
            },
            verification_uri_complete: parsed.verification_uri_complete,
            expires_at: (parsed.expires_in > 0)
                .then(|| started + server_duration(parsed.expires_in)),
            interval: parsed.interval,
        })
    }

    /// Polls for the token until the user approves, the server refuses, or the code expires
    /// (RFC 8628 §3.4–3.5).
    ///
    /// # Errors
    ///
    /// Returns an error if device access token fails.
    pub fn device_access_token(
        &self,
        authorization: &DeviceAuthorization,
    ) -> Result<RegistryLogin, LoaderError> {
        // "If no value is provided, clients MUST use 5 as the default."
        let mut interval = if authorization.interval == 0 {
            5
        } else {
            authorization.interval
        };
        loop {
            let wait = server_duration(interval);
            if authorization
                .expires_at
                .is_some_and(|deadline| Instant::now() + wait > deadline)
            {
                return Err(auth_error("context deadline exceeded"));
            }
            std::thread::sleep(wait);
            let result = self.retrieve_token(&[
                ("client_id", ""),
                ("device_code", &authorization.device_code),
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ]);
            match result {
                Ok(token) => return Ok(token),
                Err(TokenError::Retrieve { code, .. }) if code == "authorization_pending" => {}
                Err(TokenError::Retrieve { code, .. }) if code == "slow_down" => interval += 5,
                Err(e) => return Err(auth_error(e.to_string())),
            }
        }
    }

    /// POSTs a token request, client credentials in the header first and in the form on failure,
    /// as `oauth2` does when it does not yet know the server's style.
    fn retrieve_token(&self, form: &[(&str, &str)]) -> Result<RegistryLogin, TokenError> {
        let mut token = self
            .token_request(form, AuthInHeader::Yes)
            .or_else(|_| self.token_request(form, AuthInHeader::No))?;
        if token.refresh_token.is_empty()
            && let Some((_, refresh)) = form.iter().find(|(k, _)| *k == "refresh_token")
        {
            (*refresh).clone_into(&mut token.refresh_token);
        }
        Ok(token)
    }

    fn token_request(
        &self,
        form: &[(&str, &str)],
        auth_in_header: AuthInHeader,
    ) -> Result<RegistryLogin, TokenError> {
        let auth_in_header = matches!(auth_in_header, AuthInHeader::Yes);
        let mut request = self.agent.post(self.token_url());
        if auth_in_header {
            request = request.header("Authorization", EMPTY_CLIENT_BASIC);
        }
        // An empty client ID stays in the form either way: Go's `oauth2` only adds the client
        // credentials, never removes fields the request already has.
        let form = form.iter().copied();
        let mut response = request
            .send_form(form)
            .map_err(|e| TokenError::Other(e.to_string()))?;
        let status = response.status().as_u16();
        let body = read_limited(&mut response)
            .map_err(|e| TokenError::Other(format!("oauth2: cannot fetch token: {e}")))?;
        let failed = !(200..300).contains(&status);
        let Ok(parsed) = serde_json::from_slice::<TokenJson>(&body) else {
            return Err(if failed {
                retrieve_error(status, &body)
            } else {
                TokenError::Other("oauth2: cannot parse json".to_owned())
            });
        };
        if failed || !parsed.error.is_empty() {
            return Err(TokenError::Retrieve {
                status,
                code: parsed.error,
                description: parsed.error_description,
                uri: parsed.error_uri,
                body: String::from_utf8_lossy(&body).into_owned(),
            });
        }
        if parsed.access_token.is_empty() {
            return Err(TokenError::Other(
                "oauth2: server response missing access_token".to_owned(),
            ));
        }
        let expires_in = seconds(parsed.expires_in.as_ref());
        Ok(RegistryLogin {
            access_token: parsed.access_token,
            token_type: parsed.token_type,
            refresh_token: parsed.refresh_token,
            expiry: (expires_in > 0).then(|| Utc::now() + server_duration(expires_in)),
        })
    }
}

fn retrieve_error(status: u16, body: &[u8]) -> TokenError {
    let parsed: TokenJson = serde_json::from_slice(body).unwrap_or_default();
    TokenError::Retrieve {
        status,
        code: parsed.error,
        description: parsed.error_description,
        uri: parsed.error_uri,
        body: String::from_utf8_lossy(body).into_owned(),
    }
}
