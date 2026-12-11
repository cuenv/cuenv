//! Adds credentials to registry requests like Go `cue`'s `cueLoginsTransport`: a host with a
//! `cue login` token gets it (refreshed and written back when expired); any other host goes
//! through `ociauth`, answering Basic and Bearer challenges with Docker credentials.

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::Utc;
use serde::Deserialize;
use ureq::Agent;
use ureq::http::Response;

use super::challenge::{self, Challenge};
use super::scope::Scope;
use super::{
    CueLogins, DockerConfig, Environment, ExecCredentialHelper, RegistryLogin, RegistryOAuth,
    logins_path,
};
use crate::LoaderError;

/// The OAuth client ID `ociauth` sends with refresh grants.
const OCI_CLIENT_ID: &str = "cuelabs-ociauth";

/// Credential sources, loaded on first use so that commands that never reach a registry do not
/// fail on a bad config file.
struct Sources {
    docker: DockerConfig,
    logins_path: Option<PathBuf>,
    logins: Option<CueLogins>,
}

enum HostAuth {
    /// A `cue login` token.
    Login(RegistryLogin),
    Oci(OciHost),
}

/// `ociauth`'s per-registry state.
#[derive(Default)]
struct OciHost {
    challenge: Option<Challenge>,
    tokens: Vec<ScopedToken>,
    refresh_token: String,
    basic: Option<String>,
}

struct ScopedToken {
    scope: Scope,
    token: String,
    /// `None` never expires.
    expires: Option<Instant>,
}

pub(crate) struct RegistryAuth {
    env: Environment,
    agent: Agent,
    sources: OnceLock<Result<Sources, String>>,
    hosts: Mutex<HashMap<String, Arc<Mutex<HostAuth>>>>,
}

impl fmt::Debug for RegistryAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegistryAuth").finish_non_exhaustive()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn registry_error(host: &str, status: Option<u16>, message: impl Into<String>) -> LoaderError {
    LoaderError::RegistryError {
        host: host.to_owned(),
        status,
        message: message.into(),
    }
}

impl RegistryAuth {
    pub(crate) fn new(env: Environment, agent: Agent) -> Self {
        Self {
            env,
            agent,
            sources: OnceLock::new(),
            hosts: Mutex::new(HashMap::new()),
        }
    }

    fn sources(&self) -> Result<&Sources, String> {
        self.sources
            .get_or_init(|| {
                let helper = Arc::new(ExecCredentialHelper::new(self.env.clone()));
                let docker = DockerConfig::load(&self.env, helper)
                    .map_err(|e| format!("cannot load OCI auth configuration: {e}"))?;
                // Without a config directory there are no logins, as in Go.
                let logins_path = logins_path(&self.env).ok();
                let logins = match &logins_path {
                    Some(path) => CueLogins::read(path)
                        .map_err(|e| format!("cannot load CUE registry logins: {e}"))?,
                    None => None,
                };
                Ok(Sources {
                    docker,
                    logins_path,
                    logins,
                })
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    fn host_auth(&self, host: &str) -> Result<Arc<Mutex<HostAuth>>, LoaderError> {
        if let Some(auth) = lock(&self.hosts).get(host) {
            return Ok(Arc::clone(auth));
        }
        let sources = self.sources().map_err(|e| registry_error(host, None, e))?;
        let login = sources
            .logins
            .as_ref()
            .and_then(|logins| logins.registries.get(host));
        let auth = match login {
            Some(login) => HostAuth::Login(login.clone()),
            None => {
                let entry = sources.docker.entry_for_registry(host).map_err(|e| {
                    registry_error(
                        host,
                        None,
                        format!("cannot acquire auth info for registry \"{host}\": {e}"),
                    )
                })?;
                let mut oci = OciHost {
                    refresh_token: entry.refresh_token,
                    ..OciHost::default()
                };
                if !entry.access_token.is_empty() {
                    oci.tokens.push(ScopedToken {
                        scope: Scope::unlimited(),
                        token: entry.access_token,
                        expires: None,
                    });
                }
                if !entry.username.is_empty() && !entry.password.is_empty() {
                    oci.basic = Some(basic(&entry.username, &entry.password));
                }
                HostAuth::Oci(oci)
            }
        };
        Ok(Arc::clone(
            lock(&self.hosts)
                .entry(host.to_owned())
                .or_insert_with(|| Arc::new(Mutex::new(auth))),
        ))
    }

    /// Sends a request needing `required` to `host`, adding credentials. `send` performs it with
    /// the given `Authorization` header value, and may be called twice.
    pub(crate) fn send(
        &self,
        scheme: &str,
        host: &str,
        required: &Scope,
        mut send: impl FnMut(Option<&str>) -> Result<Response<ureq::Body>, LoaderError>,
    ) -> Result<Response<ureq::Body>, LoaderError> {
        let auth = self.host_auth(host)?;
        let (header, is_login) = match &mut *lock(&auth) {
            HostAuth::Login(login) => (Some(self.login_header(scheme, host, login)?), true),
            HostAuth::Oci(oci) => (oci.authorization(self, host, required)?, false),
        };
        let response = send(header.as_deref())?;
        // A `cue login` token is sent as is; there is no challenge handling for it.
        if is_login || response.status() != 401 {
            return Ok(response);
        }
        let headers = response.headers().get_all("www-authenticate");
        let Some(challenge) =
            challenge::from_headers(headers.iter().filter_map(|v| v.to_str().ok()))
        else {
            return Ok(response);
        };
        let (header, token_acquired) = {
            let mut auth = lock(&auth);
            let HostAuth::Oci(oci) = &mut *auth else {
                unreachable!("login hosts return above");
            };
            oci.answer_challenge(self, host, challenge, required)?
        };
        let Some(header) = header else {
            return Ok(response);
        };
        drop(response);
        let response = send(Some(&header))?;
        if response.status() == 401 && token_acquired {
            return Err(registry_error(
                host,
                Some(401),
                "denied: unauthorized response with freshly acquired auth token",
            ));
        }
        Ok(response)
    }

    /// The `cue login` token for `host`, refreshed (and stored) first if it has expired.
    fn login_header(
        &self,
        scheme: &str,
        host: &str,
        login: &mut RegistryLogin,
    ) -> Result<String, LoaderError> {
        if !login.is_valid(Utc::now()) {
            let refreshed = RegistryOAuth::with_agent(self.agent.clone(), scheme, host)
                .refresh(&login.refresh_token)?;
            *login = refreshed;
            // Reload and update the file in case another process changed it meanwhile.
            if let Ok(Some(path)) = self.sources().map(|s| s.logins_path.as_ref()) {
                CueLogins::update(path, host, login.clone())?;
            }
        }
        Ok(login.authorization())
    }

    fn token_request(
        &self,
        host: &str,
        challenge: &Challenge,
        scope: &Scope,
        refresh_token: &str,
        basic: Option<&str>,
    ) -> Result<WireToken, TokenRequestError> {
        let realm = challenge
            .params
            .get("realm")
            .filter(|r| !r.is_empty())
            .ok_or_else(|| {
                TokenRequestError::Other(registry_error(
                    host,
                    None,
                    "malformed Www-Authenticate header (missing realm)",
                ))
            })?;
        let service = challenge.params.get("service").filter(|s| !s.is_empty());
        let scope_text = scope.to_string();
        if !refresh_token.is_empty() {
            // Form keys sorted, as Go's `url.Values.Encode` writes them.
            let mut form = vec![
                ("client_id", OCI_CLIENT_ID),
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token),
                ("scope", scope_text.as_str()),
            ];
            if let Some(service) = service {
                form.push(("service", service));
            }
            let response = self.agent.post(realm).send_form(form);
            match self.read_token(host, response) {
                Err(TokenRequestError::Status(404, _)) => {}
                result => return result,
            }
        }
        let mut request = self.agent.get(realm);
        for scope in scope_text.split(' ').filter(|s| !s.is_empty()) {
            request = request.query("scope", scope);
        }
        if let Some(service) = service {
            request = request.query("service", service);
        }
        if let Some(basic) = basic {
            request = request.header("Authorization", basic);
        }
        self.read_token(host, request.call())
    }

    fn read_token(
        &self,
        host: &str,
        response: Result<Response<ureq::Body>, ureq::Error>,
    ) -> Result<WireToken, TokenRequestError> {
        let mut response = response.map_err(|e| {
            TokenRequestError::Other(registry_error(
                host,
                None,
                format!("token endpoint error: {e}"),
            ))
        })?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .with_config()
            .limit(1 << 20)
            .read_to_vec()
            .map_err(|e| {
                TokenRequestError::Other(registry_error(
                    host,
                    Some(status),
                    format!("error reading response body: {e}"),
                ))
            })?;
        if status != 200 {
            return Err(TokenRequestError::Status(
                status,
                String::from_utf8_lossy(&body).into_owned(),
            ));
        }
        serde_json::from_slice(&body).map_err(|e| {
            TokenRequestError::Other(registry_error(
                host,
                Some(status),
                format!("malformed JSON token in response: {e}"),
            ))
        })
    }
}

#[derive(Deserialize)]
struct WireToken {
    #[serde(default)]
    token: String,
    #[serde(default)]
    access_token: String,
    #[serde(default)]
    refresh_token: String,
    #[serde(default)]
    expires_in: u64,
}

enum TokenRequestError {
    Status(u16, String),
    Other(LoaderError),
}

impl TokenRequestError {
    fn into_loader_error(self, host: &str) -> LoaderError {
        match self {
            Self::Status(status, body) => registry_error(
                host,
                Some(status),
                format!("token server returned HTTP {status}: {body}"),
            ),
            Self::Other(e) => e,
        }
    }
}

impl OciHost {
    /// The header to send up front (Go `setAuthorization`).
    fn authorization(
        &mut self,
        auth: &RegistryAuth,
        host: &str,
        required: &Scope,
    ) -> Result<Option<String>, LoaderError> {
        let now = Instant::now() + Duration::from_secs(1);
        self.tokens
            .retain(|t| t.expires.is_none_or(|expires| expires >= now));
        if let Some(token) = self.tokens.iter().find(|t| t.scope.contains(required)) {
            return Ok(Some(format!("Bearer {}", token.token)));
        }
        let Some(challenge) = self.challenge.clone() else {
            return Ok(None);
        };
        if !self.refresh_token.is_empty() && challenge.scheme == "bearer" {
            let token =
                self.acquire_access_token(auth, host, &challenge, required, &Scope::default())?;
            return Ok(Some(format!("Bearer {token}")));
        }
        if challenge.scheme != "bearer" {
            return Ok(self.basic.clone());
        }
        Ok(None)
    }

    /// The header to retry with after a 401 challenge, and whether a token was acquired for it
    /// (Go `setAuthorizationFromChallenge`).
    fn answer_challenge(
        &mut self,
        auth: &RegistryAuth,
        host: &str,
        challenge: Challenge,
        required: &Scope,
    ) -> Result<(Option<String>, bool), LoaderError> {
        self.challenge = Some(challenge.clone());
        if challenge.scheme == "bearer" {
            let scope = Scope::parse(challenge.params.get("scope").map_or("", String::as_str));
            let token = self.acquire_access_token(auth, host, &challenge, &scope, required)?;
            return Ok((Some(format!("Bearer {token}")), true));
        }
        Ok((self.basic.clone(), false))
    }

    /// Gets a token for `required ∪ want`, falling back to just `required` if that is refused
    /// (Go `acquireAccessToken`).
    fn acquire_access_token(
        &mut self,
        auth: &RegistryAuth,
        host: &str,
        challenge: &Challenge,
        required: &Scope,
        want: &Scope,
    ) -> Result<String, LoaderError> {
        let mut scope = required.union(want);
        let request = |scope: &Scope, oci: &Self| {
            auth.token_request(
                host,
                challenge,
                scope,
                &oci.refresh_token,
                oci.basic.as_deref(),
            )
        };
        let token = match request(&scope, self) {
            Err(TokenRequestError::Status(401, _)) => {
                scope = required.clone();
                request(&scope, self)
            }
            result => result,
        }
        .map_err(|e| e.into_loader_error(host))?;
        if !token.refresh_token.is_empty() {
            self.refresh_token = token.refresh_token;
        }
        let access = if token.token.is_empty() {
            token.access_token
        } else {
            token.token
        };
        if access.is_empty() {
            return Err(registry_error(
                host,
                None,
                "no access token found in auth server response",
            ));
        }
        let lifetime = if token.expires_in == 0 {
            60
        } else {
            token.expires_in
        };
        self.tokens.push(ScopedToken {
            scope,
            token: access.clone(),
            expires: Some(Instant::now() + Duration::from_secs(lifetime)),
        });
        Ok(access)
    }
}

fn basic(username: &str, password: &str) -> String {
    format!(
        "Basic {}",
        STANDARD.encode(format!("{username}:{password}"))
    )
}
