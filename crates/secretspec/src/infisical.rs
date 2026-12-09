//! Infisical, read through SecretSpec's `infisical` provider.

use crate::backend::{Backend, ProviderRequest};
use crate::withheld::conflicts;
use async_trait::async_trait;
use cuenv_secrets::{ResolveSecret, SecretError, SecretResolver, SecretSpec};
use secretspec::NativeAddress;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Configuration for resolving a single Infisical secret.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct InfisicalConfig {
    /// Infisical project ID.
    pub project_id: String,

    /// Infisical environment slug.
    pub environment: String,

    /// Secret name to read.
    pub secret_name: String,

    /// Secret folder path.
    #[serde(default = "default_secret_path")]
    pub secret_path: String,

    /// Infisical secret type. SecretSpec reads only `shared`; a `personal`
    /// secret is read by the native resolver.
    #[serde(rename = "type", default = "default_secret_type")]
    pub secret_type: String,

    /// Optional secret version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,

    /// Whether Infisical should expand secret references. SecretSpec always does.
    #[serde(default = "default_true")]
    pub expand_secret_references: bool,

    /// Whether Infisical should include imported secrets. SecretSpec does not
    /// change the server default, which includes them.
    #[serde(default = "default_true")]
    pub include_imports: bool,

    /// Optional API base URL. Falls back to `INFISICAL_API_URL`, then Infisical US cloud.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_url: Option<String>,
}

impl InfisicalConfig {
    /// Create a new Infisical secret config.
    #[must_use]
    pub fn new(
        project_id: impl Into<String>,
        environment: impl Into<String>,
        secret_name: impl Into<String>,
    ) -> Self {
        Self {
            project_id: project_id.into(),
            environment: environment.into(),
            secret_name: secret_name.into(),
            secret_path: default_secret_path(),
            secret_type: default_secret_type(),
            version: None,
            expand_secret_references: true,
            include_imports: true,
            api_url: None,
        }
    }

    /// Whether SecretSpec's provider cannot read this secret as configured:
    /// a personal secret, or reference expansion or imports turned off.
    fn needs_native(&self) -> bool {
        self.secret_type != "shared" || !self.expand_secret_references || !self.include_imports
    }

    /// Build the provider URI and address for this secret.
    ///
    /// `auth` is the authentication the environment selected.
    fn request(&self, auth: &AuthEnv) -> Result<ProviderRequest, String> {
        require_slug("projectId", &self.project_id)?;
        require_slug("environment", &self.environment)?;
        if self.secret_name.trim().is_empty() {
            return Err("Infisical secretName cannot be empty".to_string());
        }
        if self.secret_name.contains('/') {
            return Err(
                "Infisical secretName cannot contain '/'; put the folder in secretPath".to_string(),
            );
        }
        if self.secret_type != "shared" {
            return Err(
                "Infisical secret type 'personal' is not supported by the SecretSpec \
                 infisical provider; only 'shared' secrets can be read"
                    .to_string(),
            );
        }
        if !self.expand_secret_references {
            return Err(
                "Infisical expandSecretReferences=false is not supported: the SecretSpec \
                 infisical provider always expands secret references"
                    .to_string(),
            );
        }
        if !self.include_imports {
            return Err(
                "Infisical includeImports=false is not supported by the SecretSpec \
                 infisical provider"
                    .to_string(),
            );
        }

        let tls = if self.plain_http()? { "&tls=false" } else { "" };
        let uri = format!(
            "infisical://{}/{}?env={}{}{tls}",
            self.host()?,
            self.project_id,
            self.environment,
            auth.uri_query()?
        );

        let folder = self.secret_path.trim().trim_end_matches('/');
        let folder = match folder {
            "" => String::new(),
            path if path.starts_with('/') => path.to_string(),
            relative => format!("/{relative}"),
        };
        Ok(ProviderRequest {
            uri,
            address: NativeAddress {
                // A leading slash makes the folder absolute: SecretSpec reads
                // a relative item under its own folder prefix instead.
                item: format!("{folder}/{}", self.secret_name),
                version: self.version.map(|version| version.to_string()),
                ..NativeAddress::default()
            },
        })
    }

    /// The host SecretSpec should call: this secret's `apiUrl`, else the
    /// environment (SecretSpec reads `INFISICAL_API_URL` itself), else Cloud.
    fn host(&self) -> Result<String, String> {
        match self
            .api_url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
        {
            None => Ok(String::new()),
            Some(url) => {
                let (_, rest) = split_scheme(url)?;
                let host = rest.trim_end_matches('/');
                if host.is_empty() || host.contains('/') || host.contains('?') {
                    return Err(format!(
                        "Infisical apiUrl '{url}' must be a bare origin such as \
                         https://eu.infisical.com"
                    ));
                }
                Ok(host.to_string())
            }
        }
    }

    /// Whether `apiUrl` is plain `http`, so TLS must be turned off.
    fn plain_http(&self) -> Result<bool, String> {
        match self
            .api_url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
        {
            None => Ok(false),
            Some(url) => Ok(split_scheme(url)?.0 == "http"),
        }
    }
}

fn split_scheme(url: &str) -> Result<(&str, &str), String> {
    url.strip_prefix("https://")
        .map(|rest| ("https", rest))
        .or_else(|| url.strip_prefix("http://").map(|rest| ("http", rest)))
        .ok_or_else(|| format!("Infisical apiUrl '{url}' must start with https:// or http://"))
}

/// Values placed in the provider URI must not be able to add a URI component.
fn require_slug(field: &str, value: &str) -> Result<(), String> {
    let valid = !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    if valid {
        Ok(())
    } else {
        Err(format!(
            "Infisical {field} '{value}' must be a non-empty value of letters, digits, '-', '_' \
             and '.'"
        ))
    }
}

/// How cuenv authenticates to Infisical, chosen from the environment.
///
/// SecretSpec's provider reads the credential variables itself, so the
/// variable names are the ones it reads:
///
/// - Universal Auth: `INFISICAL_CLIENT_ID` and `INFISICAL_CLIENT_SECRET`.
/// - OIDC Auth: `INFISICAL_MACHINE_IDENTITY_ID` and `INFISICAL_JWT` (or
///   `INFISICAL_JWT_FILE`). The older `INFISICAL_AUTH_JWT` still works: a
///   read that finds it goes to the native resolver.
/// - Access token: `INFISICAL_TOKEN`.
///
/// Precedence, applied by [`InfisicalAuthMethod::detect`]:
///
/// 1. A partial login configuration is an error.
/// 2. Complete Universal Auth and complete OIDC Auth together is an error.
/// 3. `INFISICAL_TOKEN` together with a complete Universal Auth is read by the
///    native resolver: SecretSpec would prefer the token, where cuenv logs in.
/// 4. Complete OIDC Auth logs in; `INFISICAL_TOKEN` is then ignored.
/// 5. Otherwise `INFISICAL_TOKEN` is the access token.
/// 6. With none of these set, resolution fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InfisicalAuthMethod {
    /// Universal Auth: `INFISICAL_CLIENT_ID` and `INFISICAL_CLIENT_SECRET`.
    Universal,
    /// OIDC Auth: `INFISICAL_MACHINE_IDENTITY_ID` and `INFISICAL_JWT`.
    Oidc,
    /// A ready access token in `INFISICAL_TOKEN`.
    Token,
}

/// Why the environment does not select exactly one Infisical auth method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InfisicalAuthConfigError {
    /// Only one of the two Universal Auth variables is set.
    PartialUniversal,
    /// Only one of the two OIDC Auth variables is set.
    PartialOidc {
        /// Whether the identity ID is the one that is set.
        has_identity_id: bool,
    },
    /// Both Universal Auth and OIDC Auth are fully configured.
    Ambiguous,
    /// Universal Auth is configured and so is `INFISICAL_TOKEN`; the native
    /// resolver logs in and ignores the token.
    TokenWithUniversal,
    /// The earlier `INFISICAL_AUTH_JWT` variable is set; the native resolver reads it.
    LegacyJwt,
    /// `INFISICAL_ORGANIZATION_SLUG` is set; SecretSpec cannot log in to a
    /// sub-organization, so the native resolver does.
    OrganizationSlug,
    /// No credentials at all.
    Missing,
}

impl std::fmt::Display for InfisicalAuthConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PartialUniversal => {
                f.write_str("INFISICAL_CLIENT_ID and INFISICAL_CLIENT_SECRET must be set together")
            }
            Self::PartialOidc {
                has_identity_id: true,
            } => f.write_str(
                "INFISICAL_MACHINE_IDENTITY_ID is set but INFISICAL_JWT is not; \
                 OIDC Auth needs both (on GitHub Actions, add the #InfisicalOidc contributor, \
                 which grants id-token: write and exports the job's ID token)",
            ),
            Self::PartialOidc {
                has_identity_id: false,
            } => f.write_str(
                "INFISICAL_JWT is set but INFISICAL_MACHINE_IDENTITY_ID is not; \
                 OIDC Auth needs both",
            ),
            Self::Ambiguous => f.write_str(
                "both Universal Auth (INFISICAL_CLIENT_ID, INFISICAL_CLIENT_SECRET) and \
                 OIDC Auth (INFISICAL_MACHINE_IDENTITY_ID, INFISICAL_JWT) are set; \
                 unset one of them",
            ),
            Self::TokenWithUniversal => f.write_str(
                "INFISICAL_TOKEN and Universal Auth (INFISICAL_CLIENT_ID, \
                 INFISICAL_CLIENT_SECRET) are both set; Universal Auth logs in and the \
                 token is ignored",
            ),
            Self::LegacyJwt => f.write_str(
                "INFISICAL_AUTH_JWT is set; it is read by the native Infisical resolver \
                 (INFISICAL_JWT is the name the SecretSpec provider reads)",
            ),
            Self::OrganizationSlug => f.write_str(
                "INFISICAL_ORGANIZATION_SLUG is set; it is read by the native Infisical resolver",
            ),
            Self::Missing => f.write_str(
                "Set INFISICAL_CLIENT_ID and INFISICAL_CLIENT_SECRET (Universal Auth), \
                 INFISICAL_MACHINE_IDENTITY_ID and INFISICAL_JWT (OIDC Auth), \
                 or INFISICAL_TOKEN",
            ),
        }
    }
}

impl std::error::Error for InfisicalAuthConfigError {}

impl InfisicalAuthConfigError {
    /// Whether the native resolver, not SecretSpec, serves this environment.
    #[must_use]
    pub const fn needs_native(self) -> bool {
        matches!(
            self,
            Self::TokenWithUniversal | Self::LegacyJwt | Self::OrganizationSlug
        )
    }
}

impl InfisicalAuthMethod {
    /// Choose the auth method from environment variables read through
    /// `lookup`, which returns `None` for unset or blank variables.
    ///
    /// # Errors
    ///
    /// Returns an error for partial, ambiguous, unsupported or missing
    /// configuration; see the type documentation for the precedence rules.
    pub fn detect(
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, InfisicalAuthConfigError> {
        let has = |name: &str| lookup(name).is_some();
        if has("INFISICAL_AUTH_JWT") && !has("INFISICAL_JWT") {
            return Err(InfisicalAuthConfigError::LegacyJwt);
        }
        if has("INFISICAL_ORGANIZATION_SLUG") {
            return Err(InfisicalAuthConfigError::OrganizationSlug);
        }
        let universal = match (has("INFISICAL_CLIENT_ID"), has("INFISICAL_CLIENT_SECRET")) {
            (true, true) => true,
            (false, false) => false,
            _ => return Err(InfisicalAuthConfigError::PartialUniversal),
        };
        let has_jwt = has("INFISICAL_JWT") || has("INFISICAL_JWT_FILE");
        let oidc = match (has("INFISICAL_MACHINE_IDENTITY_ID"), has_jwt) {
            (true, true) => true,
            (false, false) => false,
            (has_identity_id, _) => {
                return Err(InfisicalAuthConfigError::PartialOidc { has_identity_id });
            }
        };
        match (universal, oidc) {
            (true, true) => Err(InfisicalAuthConfigError::Ambiguous),
            (true, false) if has("INFISICAL_TOKEN") => {
                Err(InfisicalAuthConfigError::TokenWithUniversal)
            }
            (true, false) => Ok(Self::Universal),
            (false, true) => Ok(Self::Oidc),
            (false, false) if has("INFISICAL_TOKEN") => Ok(Self::Token),
            (false, false) => Err(InfisicalAuthConfigError::Missing),
        }
    }

    /// Choose the auth method from the process environment.
    ///
    /// # Errors
    ///
    /// See [`InfisicalAuthMethod::detect`].
    pub fn from_process_env() -> Result<Self, InfisicalAuthConfigError> {
        Self::detect(env_var)
    }
}

/// The selected method plus the one value that goes in the URI.
struct AuthEnv {
    method: InfisicalAuthMethod,
    /// `INFISICAL_MACHINE_IDENTITY_ID`, an identifier rather than a credential.
    identity_id: Option<String>,
}

impl AuthEnv {
    fn from_process_env() -> Result<Self, InfisicalAuthConfigError> {
        let method = InfisicalAuthMethod::from_process_env()?;
        Ok(Self {
            method,
            identity_id: env_var("INFISICAL_MACHINE_IDENTITY_ID"),
        })
    }

    /// Query parameters selecting the auth method, starting with `&`.
    fn uri_query(&self) -> Result<String, String> {
        match (self.method, &self.identity_id) {
            (InfisicalAuthMethod::Oidc, Some(identity_id)) => {
                require_slug("machine identity ID", identity_id)?;
                Ok(format!("&auth=oidc&identity_id={identity_id}"))
            }
            (InfisicalAuthMethod::Oidc, None) => {
                Err("INFISICAL_MACHINE_IDENTITY_ID is required for OIDC Auth".to_string())
            }
            (InfisicalAuthMethod::Universal | InfisicalAuthMethod::Token, _) => Ok(String::new()),
        }
    }
}

/// Read a variable, trimming whitespace and treating an empty value as absent.
fn env_var(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Resolves secrets from Infisical using Universal Auth, OIDC Auth, or direct
/// access tokens.
///
/// SecretSpec's provider logs in once per provider URI and keeps the access
/// token for the life of the process, so one resolver serves a whole run.
///
/// Personal secrets, `expandSecretReferences: false`, `includeImports: false`,
/// `INFISICAL_ORGANIZATION_SLUG`, `INFISICAL_AUTH_JWT`, `INFISICAL_TOKEN`
/// beside Universal Auth, and a withheld `INFISICAL_*` variable the host sets
/// are read by the native resolver, which supports all of them.
pub struct InfisicalResolver {
    backend: Backend,
    native: cuenv_infisical::InfisicalResolver,
}

impl std::fmt::Debug for InfisicalResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InfisicalResolver").finish_non_exhaustive()
    }
}

impl InfisicalResolver {
    /// Create a new Infisical resolver.
    ///
    /// # Errors
    ///
    /// Returns an error if the native resolver's HTTP client cannot be built.
    pub fn try_new() -> Result<Self, SecretError> {
        Ok(Self {
            backend: Backend::default(),
            native: cuenv_infisical::InfisicalResolver::try_new()?,
        })
    }

    fn parse_config(name: &str, spec: &SecretSpec) -> Result<InfisicalConfig, SecretError> {
        serde_json::from_str(&spec.source).map_err(|e| {
            SecretError::resolution_failed(
                name,
                format!("Infisical resolver requires structured config: {e}"),
            )
        })
    }
}

#[async_trait]
impl SecretResolver for InfisicalResolver {
    fn provider_name(&self) -> &'static str {
        "infisical"
    }

    async fn resolve(&self, name: &str, spec: &SecretSpec) -> Result<String, SecretError> {
        self.resolve_with_options(ResolveSecret {
            name,
            spec,
            withheld_env: &BTreeSet::new(),
        })
        .await
    }

    async fn resolve_with_options(
        &self,
        request: ResolveSecret<'_>,
    ) -> Result<String, SecretError> {
        let config = Self::parse_config(request.name, request.spec)?;
        let auth = AuthEnv::from_process_env();
        if config.needs_native()
            || conflicts(request, &["INFISICAL_"])
            || auth.as_ref().is_err_and(|e| e.needs_native())
        {
            return self.native.resolve_with_options(request).await;
        }
        let auth =
            auth.map_err(|e| SecretError::resolution_failed(request.name, format!("{e}.")))?;
        let provider_request = config
            .request(&auth)
            .map_err(|message| SecretError::resolution_failed(request.name, message))?;
        self.backend.read(request.name, provider_request).await
    }

    /// With OIDC Auth, log in now, once per login, instead of when the first
    /// secret is read.
    ///
    /// The JWT is short-lived (a GitHub Actions ID token lasts about five
    /// minutes), while a run can resolve its first secret much later. The
    /// provider logs in on its first read and keeps the access token, so one
    /// read per login at the start of the run caches it for the rest.
    async fn prepare(&self, specs: &[SecretSpec]) -> Result<(), SecretError> {
        let auth = AuthEnv::from_process_env();
        if auth.as_ref().is_err_and(|e| e.needs_native()) {
            return self.native.prepare(specs).await;
        }
        let Ok(auth) = auth else {
            // Other configuration errors are reported when a secret is read.
            return Ok(());
        };
        if auth.method != InfisicalAuthMethod::Oidc {
            return Ok(());
        }
        let mut native_specs = Vec::new();
        let mut logins = BTreeSet::new();
        for spec in specs {
            let config = Self::parse_config("infisical", spec)?;
            if config.needs_native() {
                native_specs.push(spec.clone());
                continue;
            }
            let name = config.secret_name.clone();
            let Ok(request) = config.request(&auth) else {
                continue;
            };
            if !logins.insert(request.uri.clone()) {
                continue;
            }
            match self.backend.read(&name, request).await {
                Ok(_) | Err(SecretError::NotFound { .. }) => {}
                Err(e) => {
                    let reason = match e {
                        SecretError::ResolutionFailed { message, .. } => message,
                        other => other.to_string(),
                    };
                    return Err(SecretError::resolution_failed(
                        &name,
                        format!(
                            "Infisical OIDC Auth login at the start of the run failed: {reason}"
                        ),
                    ));
                }
            }
        }
        if native_specs.is_empty() {
            Ok(())
        } else {
            self.native.prepare(&native_specs).await
        }
    }
}

fn default_secret_path() -> String {
    "/".to_string()
}

fn default_secret_type() -> String {
    "shared".to_string()
}

const fn default_true() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn detect(vars: &[(&str, &str)]) -> Result<InfisicalAuthMethod, InfisicalAuthConfigError> {
        let vars: HashMap<&str, &str> = vars.iter().copied().collect();
        InfisicalAuthMethod::detect(|name| vars.get(name).map(|value| (*value).to_string()))
    }

    fn auth(method: InfisicalAuthMethod, identity: Option<&str>) -> AuthEnv {
        AuthEnv {
            method,
            identity_id: identity.map(str::to_string),
        }
    }

    #[test]
    fn universal_auth_is_detected() {
        assert_eq!(
            detect(&[
                ("INFISICAL_CLIENT_ID", "id"),
                ("INFISICAL_CLIENT_SECRET", "s")
            ]),
            Ok(InfisicalAuthMethod::Universal)
        );
    }

    #[test]
    fn oidc_needs_the_identity_and_a_jwt() {
        assert_eq!(
            detect(&[
                ("INFISICAL_MACHINE_IDENTITY_ID", "abc"),
                ("INFISICAL_JWT", "jwt")
            ]),
            Ok(InfisicalAuthMethod::Oidc)
        );
        assert_eq!(
            detect(&[
                ("INFISICAL_MACHINE_IDENTITY_ID", "abc"),
                ("INFISICAL_JWT_FILE", "/run/token")
            ]),
            Ok(InfisicalAuthMethod::Oidc)
        );
        assert_eq!(
            detect(&[("INFISICAL_MACHINE_IDENTITY_ID", "abc")]),
            Err(InfisicalAuthConfigError::PartialOidc {
                has_identity_id: true
            })
        );
        assert_eq!(
            detect(&[("INFISICAL_JWT", "jwt")]),
            Err(InfisicalAuthConfigError::PartialOidc {
                has_identity_id: false
            })
        );
    }

    #[test]
    fn the_old_jwt_variable_is_refused_with_a_rename_hint() {
        let error = detect(&[
            ("INFISICAL_MACHINE_IDENTITY_ID", "abc"),
            ("INFISICAL_AUTH_JWT", "jwt"),
        ])
        .unwrap_err();
        assert_eq!(error, InfisicalAuthConfigError::LegacyJwt);
        assert!(error.to_string().contains("INFISICAL_JWT"));
    }

    #[test]
    fn partial_universal_and_ambiguity_are_errors() {
        assert_eq!(
            detect(&[("INFISICAL_CLIENT_ID", "id")]),
            Err(InfisicalAuthConfigError::PartialUniversal)
        );
        assert_eq!(
            detect(&[
                ("INFISICAL_CLIENT_ID", "id"),
                ("INFISICAL_CLIENT_SECRET", "s"),
                ("INFISICAL_MACHINE_IDENTITY_ID", "abc"),
                ("INFISICAL_JWT", "jwt"),
            ]),
            Err(InfisicalAuthConfigError::Ambiguous)
        );
    }

    #[test]
    fn token_alone_is_used_and_loses_to_oidc_but_not_to_universal() {
        assert_eq!(
            detect(&[("INFISICAL_TOKEN", "t")]),
            Ok(InfisicalAuthMethod::Token)
        );
        assert_eq!(
            detect(&[
                ("INFISICAL_TOKEN", "t"),
                ("INFISICAL_MACHINE_IDENTITY_ID", "abc"),
                ("INFISICAL_JWT", "jwt")
            ]),
            Ok(InfisicalAuthMethod::Oidc)
        );
        assert_eq!(
            detect(&[
                ("INFISICAL_TOKEN", "t"),
                ("INFISICAL_CLIENT_ID", "id"),
                ("INFISICAL_CLIENT_SECRET", "s")
            ]),
            Err(InfisicalAuthConfigError::TokenWithUniversal)
        );
    }

    #[test]
    fn organization_slug_and_no_credentials_are_errors() {
        assert_eq!(
            detect(&[("INFISICAL_ORGANIZATION_SLUG", "acme")]),
            Err(InfisicalAuthConfigError::OrganizationSlug)
        );
        assert_eq!(detect(&[]), Err(InfisicalAuthConfigError::Missing));
    }

    #[test]
    fn root_secret_is_an_absolute_item_and_the_environment_is_pinned() {
        let config = InfisicalConfig::new("6575a392d7a5ef0555ade86b", "prod", "DATABASE_URL");
        let request = config
            .request(&auth(InfisicalAuthMethod::Universal, None))
            .unwrap();
        assert_eq!(
            request.uri,
            "infisical:///6575a392d7a5ef0555ade86b?env=prod"
        );
        assert_eq!(request.address.item, "/DATABASE_URL");
    }

    #[test]
    fn folder_path_is_joined_to_the_name() {
        let mut config = InfisicalConfig::new("proj", "dev", "KEY");
        config.secret_path = "/team/app/".to_string();
        let request = config
            .request(&auth(InfisicalAuthMethod::Token, None))
            .unwrap();
        assert_eq!(request.address.item, "/team/app/KEY");

        config.secret_path = "team".to_string();
        let request = config
            .request(&auth(InfisicalAuthMethod::Token, None))
            .unwrap();
        assert_eq!(request.address.item, "/team/KEY");
    }

    #[test]
    fn oidc_puts_the_identity_in_the_uri_and_never_a_credential() {
        let config = InfisicalConfig::new("proj", "prod", "KEY");
        let request = config
            .request(&auth(InfisicalAuthMethod::Oidc, Some("identity-1")))
            .unwrap();
        assert!(
            request
                .uri
                .ends_with("?env=prod&auth=oidc&identity_id=identity-1"),
            "{}",
            request.uri
        );
        assert!(!request.uri.contains("jwt"));
    }

    #[test]
    fn api_url_becomes_the_host_and_plain_http_turns_tls_off() {
        let mut config = InfisicalConfig::new("proj", "prod", "KEY");
        config.api_url = Some("https://eu.infisical.com/".to_string());
        let request = config
            .request(&auth(InfisicalAuthMethod::Token, None))
            .unwrap();
        assert!(
            request
                .uri
                .starts_with("infisical://eu.infisical.com/proj?")
        );
        assert!(!request.uri.contains("tls="));

        config.api_url = Some("http://localhost:8080".to_string());
        let request = config
            .request(&auth(InfisicalAuthMethod::Token, None))
            .unwrap();
        assert!(request.uri.starts_with("infisical://localhost:8080/proj?"));
        assert!(request.uri.ends_with("&tls=false"));
    }

    #[test]
    fn api_url_with_a_path_is_rejected() {
        let mut config = InfisicalConfig::new("proj", "prod", "KEY");
        config.api_url = Some("https://example.com/api".to_string());
        assert!(
            config
                .request(&auth(InfisicalAuthMethod::Token, None))
                .is_err()
        );
    }

    #[test]
    fn version_is_passed_through() {
        let mut config = InfisicalConfig::new("proj", "prod", "KEY");
        config.version = Some(3);
        let request = config
            .request(&auth(InfisicalAuthMethod::Token, None))
            .unwrap();
        assert_eq!(request.address.version.as_deref(), Some("3"));
    }

    #[test]
    fn unsupported_read_controls_are_rejected_not_ignored() {
        let token = auth(InfisicalAuthMethod::Token, None);

        let mut config = InfisicalConfig::new("proj", "prod", "KEY");
        config.secret_type = "personal".to_string();
        assert!(config.request(&token).unwrap_err().contains("personal"));

        let mut config = InfisicalConfig::new("proj", "prod", "KEY");
        config.expand_secret_references = false;
        assert!(config.request(&token).is_err());

        let mut config = InfisicalConfig::new("proj", "prod", "KEY");
        config.include_imports = false;
        assert!(config.request(&token).is_err());
    }

    #[test]
    fn values_that_could_add_uri_components_are_rejected() {
        let token = auth(InfisicalAuthMethod::Token, None);
        assert!(
            InfisicalConfig::new("proj/../x", "prod", "KEY")
                .request(&token)
                .is_err()
        );
        assert!(
            InfisicalConfig::new("proj", "prod&auth=jwt", "KEY")
                .request(&token)
                .is_err()
        );
        assert!(
            InfisicalConfig::new("proj", "prod", "a/b")
                .request(&token)
                .is_err()
        );
        assert!(
            InfisicalConfig::new("proj", "prod", " ")
                .request(&token)
                .is_err()
        );
    }

    #[test]
    fn config_reads_camel_case_json_with_defaults() {
        let config: InfisicalConfig =
            serde_json::from_str(r#"{"projectId":"p","environment":"prod","secretName":"KEY"}"#)
                .unwrap();
        assert_eq!(config.secret_path, "/");
        assert_eq!(config.secret_type, "shared");
        assert!(config.expand_secret_references && config.include_imports);
    }
}
