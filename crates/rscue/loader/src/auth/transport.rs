//! Adds credentials to registry requests like Go `cue`'s `cueLoginsTransport`: a host with a
//! `cue login` token gets it (refreshed and written back when expired), and every request then
//! goes through `ociauth`, which may replace it with a cached token and answers Basic and Bearer
//! challenges with Docker credentials.

use std::collections::HashMap;
use std::fmt;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use chrono::Utc;
use serde::Deserialize;
use ureq::Agent;
use ureq::http::{Response, Uri};

use super::challenge::{self, Challenge};
use super::scope::Scope;
use super::{
    CueLogins, DockerConfig, Environment, ExecCredentialHelper, RegistryLogin, RegistryOAuth,
    auth_error, basic_auth, logins_path, server_duration,
};
use crate::LoaderError;
use crate::modload_error::registry_message;

/// The OAuth client ID `ociauth` sends with refresh grants.
const OCI_CLIENT_ID: &str = "cuelabs-ociauth";

/// Credential sources, loaded on first use so that commands that never reach a registry do not
/// fail on a bad config file.
struct Sources {
    docker: DockerConfig,
    logins_path: Option<PathBuf>,
    logins: Option<CueLogins>,
}

/// One host's credentials. Go layers the `cue login` token's transport over `ociauth`'s, so a
/// logged-in host has both, each under its own lock as in Go.
struct HostAuth {
    login: Mutex<Option<RegistryLogin>>,
    oci: Mutex<OciHost>,
}

/// A host's credentials, set up once on first use (Go `registry.initOnce`); the error is kept.
type HostSlot = Arc<OnceLock<Result<HostAuth, String>>>;

/// `ociauth`'s per-registry state.
#[derive(Default)]
struct OciHost {
    challenge: Option<Challenge>,
    tokens: Vec<ScopedToken>,
    refresh_token: String,
    /// A ready `Authorization: Basic` value from Docker credentials.
    basic_header: Option<String>,
}

struct ScopedToken {
    scope: Scope,
    token: String,
    /// `None` never expires.
    expires: Option<Instant>,
}

pub struct RegistryAuth {
    env: Environment,
    agent: Agent,
    sources: OnceLock<Result<Sources, String>>,
    hosts: Mutex<HashMap<String, HostSlot>>,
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

pub fn transport_error(uri: &Uri, error: &ureq::Error) -> String {
    if let Some(host) = uri.host() {
        match error {
            // rustls rejects the HTTP status line as an invalid TLS record.
            ureq::Error::Io(error)
                if uri.scheme_str() == Some("https")
                    && error.kind() == ErrorKind::InvalidData
                    && error.to_string()
                        == "received corrupt message of type InvalidContentType" =>
            {
                return "http: server gave HTTP response to HTTPS client".to_owned();
            }
            ureq::Error::Io(error) if error.kind() == ErrorKind::ConnectionRefused => {
                let port = uri.port_u16().unwrap_or_else(|| {
                    if uri.scheme_str() == Some("https") {
                        443
                    } else {
                        80
                    }
                });
                return format!("dial tcp {host}:{port}: connect: connection refused");
            }
            ureq::Error::HostNotFound => return format!("dial tcp: lookup {host}: no such host"),
            ureq::Error::Io(error) => {
                // ToSocketAddrs wraps getaddrinfo's error without preserving its code.
                let message = error.to_string();
                if let Some(reason) = message.strip_prefix("failed to lookup address information: ")
                {
                    let reason = match reason {
                        "nodename nor servname provided, or not known"
                        | "Name or service not known" => "no such host",
                        // Any other failure, such as an unreachable resolver, does
                        // not say whether the host exists.
                        reason => reason,
                    };
                    return format!("dial tcp: lookup {host}: {reason}");
                }
            }
            _ => {}
        }
    }
    error.to_string()
}

/// Arguments for [`send`].
pub struct RegistryAuthSendArgs<
    'a0,
    'a1,
    'a2,
    Impl0: FnMut(Option<&str>) -> Result<Response<ureq::Body>, LoaderError>,
> {
    /// The `scheme` argument.
    pub(crate) scheme: &'a0 str,
    /// The `host` argument.
    pub(crate) host: &'a1 str,
    /// The `required` argument.
    pub(crate) required: &'a2 Scope,
    /// The `send` argument.
    pub(crate) send: Impl0,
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

    /// Initializes credential sources when publish resolves a registry, including in dry runs.
    pub(crate) fn validate_config(&self) -> Result<(), LoaderError> {
        self.sources().map(|_| ()).map_err(auth_error)
    }

    fn sources(&self) -> Result<&Sources, String> {
        self.sources
            .get_or_init(|| {
                let helper = Arc::new(ExecCredentialHelper::new(self.env.clone()));
                let docker = DockerConfig::load(&self.env, helper).map_err(|error| {
                    let message = match error {
                        LoaderError::AuthError { message } => message,
                        error => error.to_string(),
                    };
                    format!("cannot load OCI auth configuration: {message}")
                })?;
                // Without a config directory there are no logins, as in Go.
                let logins_path = logins_path(&self.env).ok();
                let logins = match &logins_path {
                    Some(path) => CueLogins::read(path).map_err(|e| {
                        format!("cannot load CUE registry logins: {}", registry_message(&e))
                    })?,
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

    fn load_host(sources: &Sources, host: &str) -> Result<HostAuth, String> {
        let login = sources
            .logins
            .as_ref()
            .and_then(|logins| logins.registries.get(host))
            .cloned();
        let entry = sources
            .docker
            .entry_for_registry(host)
            .map_err(|e| format!("cannot acquire auth info for registry \"{host}\": {e}"))?;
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
            oci.basic_header = Some(basic_auth(&entry.username, &entry.password));
        }
        Ok(HostAuth {
            login: Mutex::new(login),
            oci: Mutex::new(oci),
        })
    }

    /// Sends a request needing `required` to `host`, adding credentials. `send` performs it with
    /// the given `Authorization` header value, and may be called twice.
    pub(crate) fn send(
        &self,
        RegistryAuthSendArgs {
            scheme,
            host,
            required,
            mut send,
        }: RegistryAuthSendArgs<
            '_,
            '_,
            '_,
            impl FnMut(Option<&str>) -> Result<Response<ureq::Body>, LoaderError>,
        >,
    ) -> Result<Response<ureq::Body>, LoaderError> {
        let sources = self.sources().map_err(auth_error)?;
        let slot = Arc::clone(lock(&self.hosts).entry(host.to_owned()).or_default());
        let auth = slot
            .get_or_init(|| Self::load_host(sources, host))
            .as_ref()
            .map_err(|e| registry_error(host, None, e.clone()))?;
        let login = self.login_header(scheme, host, &auth.login)?;
        // `ociauth`, below the login token, replaces it only when it has a header of its own.
        let header = lock(&auth.oci)
            .authorization(&self.agent, host, required)?
            .or(login);
        // A registry may revoke a token before its expiry. Evict only the token
        // actually sent, since another request may already have replaced it.
        let mut send = |header: Option<&str>| -> Result<_, LoaderError> {
            let response = send(header)?;
            if response.status() == 401
                && let Some(rejected) = header.and_then(|h| h.strip_prefix("Bearer "))
            {
                lock(&auth.oci).tokens.retain(|t| t.token != rejected);
            }
            Ok(response)
        };
        let response = send(header.as_deref())?;
        if response.status() != 401 {
            return Ok(response);
        }
        let headers = response.headers().get_all("www-authenticate");
        let Some(challenge) =
            challenge::from_headers(headers.iter().filter_map(|v| v.to_str().ok()))
        else {
            return Ok(response);
        };
        let (header, token_acquired) =
            lock(&auth.oci).answer_challenge(OciHostAnswerChallengeArgs {
                agent: &self.agent,
                host,
                challenge,
                required,
            })?;
        let Some(header) = header else {
            return Ok(response);
        };
        drop(response);
        let response = send(Some(&header))?;
        if response.status() == 401 && token_acquired {
            // A freshly issued token was rejected. Go treats this as a forbidden response.
            return Err(registry_error(
                host,
                Some(403),
                "403 Forbidden: unauthorized response with freshly acquired auth token",
            ));
        }
        Ok(response)
    }

    /// The `cue login` token for `host`, if any, refreshed (and stored) first if it has expired.
    fn login_header(
        &self,
        scheme: &str,
        host: &str,
        login: &Mutex<Option<RegistryLogin>>,
    ) -> Result<Option<String>, LoaderError> {
        let mut guard = lock(login);
        let Some(current) = guard.as_mut() else {
            return Ok(None);
        };
        if current.is_valid(Utc::now()) {
            return Ok(Some(current.authorization()));
        }
        *current = RegistryOAuth::with_agent(self.agent.clone(), scheme, host)
            .refresh(&current.refresh_token)?;
        let refreshed = current.clone();
        // Stored after the lock is released, as Go does: `update` waits on the file lock and
        // rereads the file, keeping changes other processes made meanwhile.
        drop(guard);
        if let Ok(Some(path)) = self.sources().map(|s| s.logins_path.as_ref()) {
            CueLogins::update(path, host, refreshed.clone())?;
        }
        Ok(Some(refreshed.authorization()))
    }
}

struct OciHostAnswerChallengeArgs<'a0, 'a1, 'a2> {
    agent: &'a0 Agent,
    host: &'a1 str,
    challenge: Challenge,
    required: &'a2 Scope,
}

struct OciHostAcquireAccessTokenArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    agent: &'a0 Agent,
    host: &'a1 str,
    challenge: &'a2 Challenge,
    required: &'a3 Scope,
    want: &'a4 Scope,
}

impl OciHost {
    /// The header to send up front (Go `setAuthorization`).
    fn authorization(
        &mut self,
        agent: &Agent,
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
        if challenge.scheme != "bearer" {
            return Ok(self.basic_header.clone());
        }
        if self.refresh_token.is_empty() {
            return Ok(None);
        }
        let token = self.acquire_access_token(OciHostAcquireAccessTokenArgs {
            agent,
            host,
            challenge: &challenge,
            required,
            want: &Scope::default(),
        })?;
        Ok(Some(format!("Bearer {token}")))
    }

    /// The header to retry with after a 401 challenge, and whether a token was acquired for it
    /// (Go `setAuthorizationFromChallenge`).
    fn answer_challenge(
        &mut self,
        OciHostAnswerChallengeArgs {
            agent,
            host,
            challenge,
            required,
        }: OciHostAnswerChallengeArgs<'_, '_, '_>,
    ) -> Result<(Option<String>, bool), LoaderError> {
        self.challenge = Some(challenge.clone());
        if challenge.scheme != "bearer" {
            return Ok((self.basic_header.clone(), false));
        }
        let scope = Scope::parse(challenge.params.get("scope").map_or("", String::as_str));
        let token = self.acquire_access_token(OciHostAcquireAccessTokenArgs {
            agent,
            host,
            challenge: &challenge,
            required: &scope,
            want: required,
        })?;
        Ok((Some(format!("Bearer {token}")), true))
    }

    /// Gets a token for `required ∪ want`, falling back to just `required` if that is refused
    /// (Go `acquireAccessToken`).
    fn acquire_access_token(
        &mut self,
        OciHostAcquireAccessTokenArgs {
            agent,
            host,
            challenge,
            required,
            want,
        }: OciHostAcquireAccessTokenArgs<'_, '_, '_, '_, '_>,
    ) -> Result<String, LoaderError> {
        let request = |scope: &Scope| {
            let credentials = TokenCredentials {
                refresh_token: &self.refresh_token,
                basic_header: self.basic_header.as_deref(),
            };
            token_request(TokenRequestArgs {
                agent,
                host,
                challenge,
                scope,
                credentials: &credentials,
            })
        };
        let mut scope = required.union(want);
        let token = match request(&scope) {
            Err(TokenRequestError::Status(401, _)) => {
                scope = required.clone();
                request(&scope)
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
            expires: Some(Instant::now() + server_duration(lifetime)),
        });
        Ok(access)
    }
}

/// What a token request authenticates with.
struct TokenCredentials<'a> {
    refresh_token: &'a str,
    basic_header: Option<&'a str>,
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
            Self::Status(status, message) => registry_error(host, Some(status), message),
            Self::Other(e) => e,
        }
    }
}

struct TokenRequestArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    agent: &'a0 Agent,
    host: &'a1 str,
    challenge: &'a2 Challenge,
    scope: &'a3 Scope,
    credentials: &'a4 TokenCredentials<'a5>,
}

/// Asks the challenge's realm for a token (Go `acquireToken`): a refresh grant when there is a
/// refresh token (falling back on 404), else a GET, with Basic credentials if any.
fn token_request(
    TokenRequestArgs {
        agent,
        host,
        challenge,
        scope,
        credentials,
    }: TokenRequestArgs<'_, '_, '_, '_, '_, '_>,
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
    if !credentials.refresh_token.is_empty() {
        // Form keys sorted, as Go's `url.Values.Encode` writes them.
        let mut form = vec![
            ("client_id", OCI_CLIENT_ID),
            ("grant_type", "refresh_token"),
            ("refresh_token", credentials.refresh_token),
            ("scope", scope_text.as_str()),
        ];
        if let Some(service) = service {
            form.push(("service", service));
        }
        match read_token(host, agent.post(realm).send_form(form)) {
            Err(TokenRequestError::Status(404, _)) => {}
            result => return result,
        }
    }
    let mut request = agent.get(realm);
    for scope in scope_text.split(' ') {
        request = request.query("scope", scope);
    }
    if let Some(service) = service {
        request = request.query("service", service);
    }
    if let Some(basic_header) = credentials.basic_header {
        request = request.header("Authorization", basic_header);
    }
    read_token(host, request.call())
}

fn read_token(
    host: &str,
    response: Result<Response<ureq::Body>, ureq::Error>,
) -> Result<WireToken, TokenRequestError> {
    let other =
        |status, message: String| TokenRequestError::Other(registry_error(host, status, message));
    let mut response = response.map_err(|e| other(None, format!("token endpoint error: {e}")))?;
    let status = response.status().as_u16();
    let body = super::read_limited(&mut response)
        .map_err(|e| other(Some(status), format!("error reading response body: {e}")))?;
    if status != 200 {
        return Err(TokenRequestError::Status(
            status,
            // Like Go's ociauth, token endpoint errors keep their raw body.
            crate::registry::http_error_raw_message(response.status(), &body, response.headers()),
        ));
    }
    serde_json::from_slice(&body).map_err(|e| {
        other(
            Some(status),
            format!("malformed JSON token in response: {e}"),
        )
    })
}

#[cfg(test)]
mod transport_error_tests {
    use super::transport_error;
    use std::io::Error;

    fn lookup_failure(reason: &str) -> String {
        let error = Error::other(format!("failed to lookup address information: {reason}"));
        transport_error(
            &"http://registry.invalid:1/v2/".parse().unwrap(),
            &ureq::Error::Io(error),
        )
    }

    #[test]
    fn an_unknown_host_is_reported_as_no_such_host() {
        assert_eq!(
            lookup_failure("Name or service not known"),
            "dial tcp: lookup registry.invalid: no such host"
        );
    }

    #[test]
    fn a_failed_lookup_keeps_its_reason() {
        assert_eq!(
            lookup_failure("Temporary failure in name resolution"),
            "dial tcp: lookup registry.invalid: Temporary failure in name resolution"
        );
    }
}
