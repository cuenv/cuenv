//! Docker/OCI credential configuration, as read by Go `ociauth.LoadWithEnv`.

use std::collections::BTreeMap;
use std::fmt;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use rscue_core::{FileSystem, OsFileSystem, VfsErrorKind};
use serde::Deserialize;

use super::{Environment, auth_error};
use crate::LoaderError;
use crate::modload_error::read_error;
use crate::module::go_quote;

/// Credentials for one registry host. Any field may be empty.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct CredentialEntry {
    /// Exchanged for access tokens with a `refresh_token` grant (Docker `identitytoken`).
    pub refresh_token: String,
    /// Sent as a Bearer token for every scope (Docker `registrytoken`).
    pub access_token: String,
    pub username: String,
    pub password: String,
}

impl fmt::Debug for CredentialEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redact = |s: &str| if s.is_empty() { "" } else { "<redacted>" };
        f.debug_struct("CredentialEntry")
            .field("refresh_token", &redact(&self.refresh_token))
            .field("access_token", &redact(&self.access_token))
            .field("username", &self.username)
            .field("password", &redact(&self.password))
            .finish()
    }
}

/// Why a credential helper gave no credentials.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CredentialHelperError {
    /// The helper program does not exist. A `credsStore` helper then falls back to `auths`.
    NotFound(String),
    Failed(String),
}

impl fmt::Display for CredentialHelperError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(message) | Self::Failed(message) => f.write_str(message),
        }
    }
}

/// Runs a Docker credential helper (`docker-credential-<helper> get`).
pub trait CredentialHelper: Send + Sync {
    fn get(&self, helper: &str, server: &str) -> Result<CredentialEntry, CredentialHelperError>;
}

/// Runs `docker-credential-<helper>` from `PATH`, like Go `ociauth.ExecHelperWithEnv`.
#[derive(Clone, Debug, Default)]
pub struct ExecCredentialHelper {
    env: Environment,
}

impl ExecCredentialHelper {
    pub fn new(env: Environment) -> Self {
        Self { env }
    }
}

impl CredentialHelper for ExecCredentialHelper {
    fn get(&self, helper: &str, server: &str) -> Result<CredentialEntry, CredentialHelperError> {
        let mut command = Command::new(format!("docker-credential-{helper}"));
        command
            .arg("get")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        self.env.apply(&mut command);
        let mut child = command.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                CredentialHelperError::NotFound(format!("helper not found: {e}"))
            } else {
                CredentialHelperError::Failed(format!("cannot run auth helper: {e}"))
            }
        })?;
        if let Some(mut stdin) = child.stdin.take() {
            // A helper that exits without reading its input is reported by its exit status.
            let _ = stdin.write_all(server.as_bytes());
        }
        let output = child
            .wait_with_output()
            .map_err(|e| CredentialHelperError::Failed(format!("cannot run auth helper: {e}")))?;
        if !output.status.success() {
            // Go combines stdout and stderr into one buffer.
            let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
            text.push_str(&String::from_utf8_lossy(&output.stderr));
            let text = text.trim();
            if text == "credentials not found in native keychain" {
                return Ok(CredentialEntry::default());
            }
            return Err(CredentialHelperError::Failed(format!(
                "error getting credentials: {text}"
            )));
        }
        #[derive(Deserialize)]
        struct HelperCredentials {
            #[serde(default, alias = "username")]
            #[serde(rename = "Username")]
            username: String,
            #[serde(default, alias = "secret")]
            #[serde(rename = "Secret")]
            secret: String,
        }
        let creds: HelperCredentials = serde_json::from_slice(&output.stdout)
            .map_err(|e| CredentialHelperError::Failed(e.to_string()))?;
        Ok(if creds.username == "<token>" {
            CredentialEntry {
                refresh_token: creds.secret,
                ..CredentialEntry::default()
            }
        } else {
            CredentialEntry {
                username: creds.username,
                password: creds.secret,
                ..CredentialEntry::default()
            }
        })
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
struct ConfigData {
    #[serde(default)]
    auths: Option<BTreeMap<String, AuthConfig>>,
    #[serde(default, rename = "credsStore")]
    creds_store: String,
    #[serde(default, rename = "credHelpers")]
    cred_helpers: Option<BTreeMap<String, String>>,
}

impl ConfigData {
    fn merge(&mut self, later: Self) {
        let auths = self.auths.get_or_insert_with(BTreeMap::new);
        for (host, auth) in later.auths.into_iter().flatten() {
            auths.entry(host).or_insert(auth);
        }
        let helpers = self.cred_helpers.get_or_insert_with(BTreeMap::new);
        for (host, helper) in later.cred_helpers.into_iter().flatten() {
            helpers.entry(host).or_insert(helper);
        }
        if self.creds_store.is_empty() {
            self.creds_store = later.creds_store;
        }
    }
}

#[derive(Clone, Default, Deserialize)]
struct AuthConfig {
    /// URL-style keys this host entry was derived from.
    #[serde(skip)]
    derived_from: Vec<String>,
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    auth: String,
    #[serde(default)]
    identitytoken: String,
    #[serde(default)]
    registrytoken: String,
}

impl fmt::Debug for AuthConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthConfig")
            .field("derived_from", &self.derived_from)
            .field("username", &self.username)
            .finish_non_exhaustive()
    }
}

/// Docker credential configuration (`auths`, `credsStore`, `credHelpers`).
#[derive(Clone)]
pub struct DockerConfig {
    data: ConfigData,
    helper: Arc<dyn CredentialHelper>,
}

impl fmt::Debug for DockerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DockerConfig")
            .field("data", &self.data)
            .finish_non_exhaustive()
    }
}

impl DockerConfig {
    /// Merges inline Docker config, the Docker config file, and the Podman auth file, in order.
    /// Entries for the same host take precedence in the earliest source that defines them.
    pub fn load(env: &Environment, helper: Arc<dyn CredentialHelper>) -> Result<Self, LoaderError> {
        let mut data = ConfigData::default();
        if let Some(inline) = env.var("DOCKER_AUTH_CONFIG") {
            data = decode_config(inline.as_bytes()).map_err(|e| {
                auth_error(format!("invalid config content of $DOCKER_AUTH_CONFIG: {e}"))
            })?;
        }
        let docker = match env.var("DOCKER_CONFIG") {
            Some(dir) => (Some(dir), "config.json", "file at $DOCKER_CONFIG"),
            None => (
                env.var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }),
                ".docker/config.json",
                "file at ~/.docker/config.json",
            ),
        };
        let candidates = [
            docker,
            (
                env.var("XDG_RUNTIME_DIR"),
                "containers/auth.json",
                "file at $XDG_RUNTIME_DIR/containers/auth.json",
            ),
        ];
        for (dir, name, location) in candidates {
            let Some(dir) = dir else { continue };
            let path = PathBuf::from(dir).join(name);
            let bytes = match OsFileSystem.read_bytes(&path) {
                Ok(bytes) if bytes.is_empty() => continue,
                Ok(bytes) => bytes,
                Err(e) if e.kind == VfsErrorKind::NotFound => continue,
                Err(e) => {
                    let error = read_error(&path.to_string_lossy(), e);
                    return Err(auth_error(format!("read {location}: {error}")));
                }
            };
            let file = decode_config(&bytes)
                .map_err(|e| auth_error(format!("invalid config {location}: {e}")))?;
            data.merge(file);
        }
        Ok(Self { data, helper })
    }

    /// Credentials for `host` (a host name with optional port), like Go `EntryForRegistry`.
    pub fn entry_for_registry(&self, host: &str) -> Result<CredentialEntry, LoaderError> {
        let explicit = self
            .data
            .cred_helpers
            .as_ref()
            .and_then(|helpers| helpers.get(host));
        let helper = explicit.unwrap_or(&self.data.creds_store);
        if !helper.is_empty() {
            match self.helper.get(helper, host) {
                Ok(entry) => return Ok(entry),
                Err(CredentialHelperError::NotFound(_)) if explicit.is_none() => {}
                Err(e) => return Err(auth_error(e.to_string())),
            }
        }
        let Some(auth) = self.data.auths.as_ref().and_then(|auths| auths.get(host)) else {
            return Ok(CredentialEntry::default());
        };
        if !auth.identitytoken.is_empty() && !auth.username.is_empty() {
            return Err(auth_error("ambiguous auth credentials"));
        }
        if auth.derived_from.len() > 1 {
            return Err(auth_error(format!(
                "more than one auths entry for \"{host}\" ({})",
                auth.derived_from.join(", ")
            )));
        }
        Ok(CredentialEntry {
            refresh_token: auth.identitytoken.clone(),
            access_token: auth.registrytoken.clone(),
            username: auth.username.clone(),
            password: auth.password.clone(),
        })
    }
}

/// Decodes a config and adds host keys for URL-style `auths` keys, like Go `decodeConfigFile`.
fn decode_config(bytes: &[u8]) -> Result<ConfigData, String> {
    let mut data: ConfigData = serde_json::from_slice(bytes).map_err(|error| {
        let message = error.to_string();
        let reason = if error.is_eof() {
            "unexpected end of JSON input".to_owned()
        } else if message.starts_with("expected value at line ")
            && let Some(&byte) = bytes.split(|&byte| byte == b'\n')
                .nth(error.line().saturating_sub(1))
                .and_then(|line| line.get(error.column().saturating_sub(1)))
        {
            let character = go_quote(&char::from(byte).to_string(), '\'');
            format!("invalid character {character} looking for beginning of value")
        } else {
            message
        };
        format!("decode failed: {reason}")
    })?;
    let Some(auths) = data.auths.as_mut() else {
        return Ok(data);
    };
    let keys: Vec<String> = auths.keys().cloned().collect();
    for addr in keys {
        let mut config = auths[&addr].clone();
        if !config.auth.is_empty() {
            (config.username, config.password) = decode_auth(&config.auth)
                .map_err(|e| format!("cannot decode auth field for \"{addr}\": {e}"))?;
        }
        auths.insert(addr.clone(), config.clone());
        if !addr.contains("//") {
            continue;
        }
        let host = url_host(&addr);
        if host == addr {
            continue;
        }
        if let Some(existing) = auths.get(host) {
            if existing.derived_from.is_empty() {
                // An exact host key wins.
                continue;
            }
            config = existing.clone();
        }
        config.derived_from.push(addr.clone());
        config.derived_from.sort();
        auths.insert(host.to_owned(), config);
    }
    Ok(data)
}

fn url_host(url: &str) -> &str {
    let stripped = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .unwrap_or(url);
    stripped.split_once('/').map_or(stripped, |(host, _)| host)
}

fn decode_auth(auth: &str) -> Result<(String, String), String> {
    let bytes = STANDARD
        .decode(auth)
        .map_err(|_| "invalid base64-encoded string".to_owned())?;
    let text = String::from_utf8_lossy(&bytes);
    match text.split_once(':') {
        Some((user, pass)) if !user.is_empty() => {
            Ok((user.to_owned(), pass.trim_matches('\0').to_owned()))
        }
        _ => Err("no username found".to_owned()),
    }
}
