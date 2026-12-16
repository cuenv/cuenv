//! `cue login` tokens in `$CUE_CONFIG_DIR/logins.json` (Go `internal/cueconfig`).

use std::collections::BTreeMap;
use std::fmt;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Datelike, SecondsFormat, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::{Environment, auth_error};
use crate::LoaderError;
use crate::cache::{lock_file, robust};

/// Go's `oauth2` treats a token as expired this long before its expiry.
const EXPIRY_DELTA: chrono::TimeDelta = chrono::TimeDelta::seconds(10);

/// The logins file: one OAuth token per registry host.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CueLogins {
    #[serde(default, deserialize_with = "null_as_default")]
    /// The registries.
    pub registries: BTreeMap<String, RegistryLogin>,
}

/// One registry's token, mirroring Go's `oauth2.Token` fields.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryLogin {
    #[serde(default)]
    /// The access token.
    pub access_token: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    /// The token type.
    pub token_type: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    /// The refresh token.
    pub refresh_token: String,
    /// Absent means the token never expires.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_expiry",
        deserialize_with = "deserialize_expiry"
    )]
    pub expiry: Option<DateTime<Utc>>,
}

impl fmt::Debug for RegistryLogin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegistryLogin")
            .field("token_type", &self.token_type)
            .field("has_refresh_token", &!self.refresh_token.is_empty())
            .field("expiry", &self.expiry)
            .finish_non_exhaustive()
    }
}

impl RegistryLogin {
    /// Has an access token that is not about to expire (Go `oauth2.Token.Valid`).
    #[must_use]
    pub fn is_valid(&self, now: DateTime<Utc>) -> bool {
        !self.access_token.is_empty()
            && self
                .expiry
                .is_none_or(|expiry| expiry - EXPIRY_DELTA >= now)
    }

    /// Drops sub-second precision from the expiry: OAuth counts lifetimes in whole seconds, so
    /// finer units only add noise to the stored file (as `cue login` does).
    pub fn truncate_expiry_to_seconds(&mut self) {
        self.expiry = self
            .expiry
            .and_then(|t| DateTime::from_timestamp(t.timestamp(), 0));
    }

    /// The `Authorization` header value (Go `oauth2.Token.SetAuthHeader`).
    #[must_use]
    pub fn authorization(&self) -> String {
        let kind = match self.token_type.to_ascii_lowercase().as_str() {
            "" | "bearer" => "Bearer",
            "mac" => "MAC",
            "basic" => "Basic",
            _ => &self.token_type,
        };
        format!("{kind} {}", self.access_token)
    }
}

fn null_as_default<'de, D: Deserializer<'de>, T: Default + Deserialize<'de>>(
    deserializer: D,
) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[expect(
    clippy::ref_option,
    reason = "serde's serialize_with passes the field by reference as &Option<T>"
)]
fn serialize_expiry<S: Serializer>(
    expiry: &Option<DateTime<Utc>>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match expiry {
        Some(t) => serializer.serialize_str(&t.to_rfc3339_opts(SecondsFormat::AutoSi, true)),
        None => serializer.serialize_none(),
    }
}

fn deserialize_expiry<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<DateTime<Utc>>, D::Error> {
    let Some(text) = Option::<String>::deserialize(deserializer)? else {
        return Ok(None);
    };
    let time = DateTime::parse_from_rfc3339(&text)
        .map_err(serde::de::Error::custom)?
        .with_timezone(&Utc);
    // Go's zero time means "no expiry".
    Ok((time.year() > 1).then_some(time))
}

/// The directory for CUE configuration: `$CUE_CONFIG_DIR`, else `cue` in the OS config directory
/// (Go `os.UserConfigDir`).
///
/// # Errors
///
/// Returns an error if config dir fails.
pub fn config_dir(env: &Environment) -> Result<PathBuf, LoaderError> {
    if let Some(dir) = env.var("CUE_CONFIG_DIR") {
        return Ok(PathBuf::from(dir));
    }
    let base = if cfg!(windows) {
        env.var("APPDATA")
            .map(PathBuf::from)
            .ok_or("%AppData% is not defined")
    } else if cfg!(target_os = "macos") {
        env.var("HOME")
            .map(|home| {
                PathBuf::from(home)
                    .join("Library")
                    .join("Application Support")
            })
            .ok_or("$HOME is not defined")
    } else {
        match env.var("XDG_CONFIG_HOME") {
            Some(dir) if Path::new(&dir).is_absolute() => Ok(PathBuf::from(dir)),
            Some(_) => Err("path in $XDG_CONFIG_HOME is relative"),
            None => env
                .var("HOME")
                .map(|home| PathBuf::from(home).join(".config"))
                .ok_or("neither $XDG_CONFIG_HOME nor $HOME are defined"),
        }
    };
    base.map(|dir| dir.join("cue")).map_err(|e| {
        auth_error(format!(
            "cannot determine system config directory (consider setting $CUE_CONFIG_DIR): {e}"
        ))
    })
}

/// `logins.json` in [`config_dir`].
///
/// # Errors
///
/// Returns an error if logins path fails.
pub fn logins_path(env: &Environment) -> Result<PathBuf, LoaderError> {
    Ok(config_dir(env)?.join("logins.json"))
}

impl CueLogins {
    /// Reads a logins file; `None` if it does not exist. Every entry needs an access token.
    ///
    /// # Errors
    ///
    /// Returns an error if read fails.
    pub fn read(path: &Path) -> Result<Option<Self>, LoaderError> {
        let bytes = match robust(|| std::fs::read(path)) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io_error(path, e)),
        };
        let logins: Self = serde_json::from_slice(&bytes)
            .map_err(|e| auth_error(logins_decode_error(&bytes, path, e)))?;
        if let Some((host, _)) = logins
            .registries
            .iter()
            .find(|(_, login)| login.access_token.is_empty())
        {
            return Err(auth_error(format!(
                "invalid {}: missing access_token for registry {host}",
                path.display()
            )));
        }
        Ok(Some(logins))
    }

    /// Sets `host`'s login in the file at `path`, under `path.lock` so concurrent updates (from
    /// `rscue` or Go `cue`) are not lost, and returns the logins now stored.
    ///
    /// # Errors
    ///
    /// Returns an error if update fails.
    pub fn update(path: &Path, host: &str, login: RegistryLogin) -> Result<Self, LoaderError> {
        // A bare file name has an empty parent: the current directory, which exists.
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).map_err(|e| io_error(dir, e))?;
        }
        let lock_path = with_suffix(path, ".lock");
        let _lock = lock_file(&lock_path).map_err(|e| io_error(&lock_path, e))?;
        let mut logins = Self::read(path)?.unwrap_or_default();
        logins.registries.insert(host.to_owned(), login);
        logins.write_unlocked(path)?;
        Ok(logins)
    }

    /// Writes tab-indented JSON to `path.tmp` (mode `0600`), then renames it over `path`.
    fn write_unlocked(&self, path: &Path) -> Result<(), LoaderError> {
        let mut body = Vec::new();
        let formatter = serde_json::ser::PrettyFormatter::with_indent(b"\t");
        let mut serializer = serde_json::Serializer::with_formatter(&mut body, formatter);
        self.serialize(&mut serializer)
            .map_err(|e| auth_error(e.to_string()))?;
        body.push(b'\n');
        let tmp = with_suffix(path, ".tmp");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&tmp).map_err(|e| io_error(&tmp, e))?;
        file.write_all(&body).map_err(|e| io_error(&tmp, e))?;
        drop(file);
        robust(|| std::fs::rename(&tmp, path)).map_err(|e| io_error(path, e))
    }
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn logins_decode_error(bytes: &[u8], path: &Path, error: serde_json::Error) -> String {
    use serde_json::Value;

    if let Some(message) = super::json_syntax_error(bytes, &error) {
        return message;
    }
    if error.is_data()
        && let Ok(json) = serde_json::from_slice::<Value>(bytes)
    {
        let kind = match json.get("registries") {
            Some(Value::String(_)) => Some("string"),
            Some(Value::Bool(_)) => Some("bool"),
            Some(Value::Number(_)) => Some("number"),
            Some(Value::Array(_)) => Some("array"),
            _ => None,
        };
        if let Some(kind) = kind {
            return format!(
                "json: cannot unmarshal {kind} into Go struct field Logins.registries of type map[string]cueconfig.RegistryLogin"
            );
        }
    }
    format!("invalid {}: {error}", path.display())
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn io_error(path: &Path, err: std::io::Error) -> LoaderError {
    auth_error(format!("{}: {err}", path.display()))
}

/// `path` with `suffix` appended to its file name (`logins.json` → `logins.json.lock`).
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(suffix);
    path.with_file_name(name)
}
