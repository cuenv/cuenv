//! 1Password secret resolver backed by the `op` CLI

use super::cli::CliResolver;
use async_trait::async_trait;
use cuenv_secrets::{ResolveSecret, SecretError, SecretResolver, SecretSpec, SecureSecret};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};

/// Configuration for 1Password secret resolution
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OnePasswordConfig {
    /// Secret reference (e.g., `op://vault/item/field`)
    #[serde(rename = "ref")]
    pub reference: String,
}

impl OnePasswordConfig {
    /// Create a new 1Password secret config
    #[must_use]
    pub fn new(reference: impl Into<String>) -> Self {
        Self {
            reference: reference.into(),
        }
    }
}

/// Resolves secrets from 1Password through the `op` CLI.
///
/// The CLI must be installed and authenticated: sign in interactively, or set
/// `OP_SERVICE_ACCOUNT_TOKEN` (the CLI reads it itself) in CI. The first
/// resolution runs one `op whoami` preflight per credential scope; every
/// secret is then read with `op read`.
///
/// The `source` field in [`SecretSpec`] can be:
/// - A JSON-encoded [`OnePasswordConfig`]
/// - A simple reference string (e.g., `op://vault/item/field`)
#[derive(Debug, Default)]
pub struct OnePasswordResolver {
    /// One-time CLI auth preflight state for `op whoami`.
    cli: CliResolver,
}

impl OnePasswordResolver {
    /// Create a new 1Password resolver.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    fn with_patience(patience: super::cli::Patience) -> Self {
        Self {
            cli: CliResolver::with_patience(patience),
        }
    }

    /// Resolve a secret through the `op` CLI.
    async fn resolve_with_config(
        &self,
        request: ResolveSecret<'_>,
        config: &OnePasswordConfig,
    ) -> Result<String, SecretError> {
        if let Some(secret) = self
            .cli
            .ensure_authenticated(request, &config.reference)
            .await?
        {
            return Ok(secret);
        }
        self.cli.resolve(request, &config.reference).await
    }
}

#[async_trait]
impl SecretResolver for OnePasswordResolver {
    fn provider_name(&self) -> &'static str {
        "onepassword"
    }

    fn supports_native_batch(&self) -> bool {
        true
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
        let config = serde_json::from_str(&request.spec.source)
            .unwrap_or_else(|_| OnePasswordConfig::new(request.spec.source.clone()));
        self.resolve_with_config(request, &config).await
    }

    /// Resolve every secret concurrently; the auth preflight runs once.
    async fn resolve_batch(
        &self,
        secrets: &HashMap<String, SecretSpec>,
    ) -> Result<HashMap<String, SecureSecret>, SecretError> {
        let futures: Vec<_> = secrets
            .iter()
            .map(|(name, spec)| async move {
                let value = self.resolve(name, spec).await?;
                Ok::<_, SecretError>((name.clone(), SecureSecret::new(value)))
            })
            .collect();

        futures::future::try_join_all(futures)
            .await
            .map(|v| v.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    #[cfg(unix)]
    fn write_fake_op_shim(dir: &Path) -> std::path::PathBuf {
        let op_path = dir.join("op");
        let script = r#"#!/bin/sh
test -z "${CUENV_OP_TEST_CACHE_CREDENTIAL+x}" || exit 11
cmd="$1"
shift

case "$cmd" in
  whoami)
    printf "whoami\n" >> "$OP_TEST_LOG"
    if [ "x$OP_TEST_FAIL_WHOAMI" = "x1" ]; then
      printf "not signed in\n" >&2
      exit 1
    fi
    if [ "x$OP_TEST_FAIL_WHOAMI" = "x2" ]; then
      printf "whoami broke: token=LEAKED-STDERR-VALUE\n" >&2
      exit 5
    fi
    printf "test-user@example.com\n"
    exit 0
    ;;
  read)
    printf "read:%s\n" "$1" >> "$OP_TEST_LOG"
    if [ "x$OP_TEST_HANG_READ" = "x1" ]; then
      printf "%s\n" "$$" > "$OP_TEST_PIDFILE"
      exec sleep 30
    fi
    if [ "x$OP_TEST_EMPTY_READ" = "x1" ]; then
      exit 0
    fi
    if [ "x$OP_TEST_FAIL_READ" = "x1" ]; then
      printf "read failed: token=LEAKED-STDERR-VALUE\n" >&2
      exit 1
    fi
    printf "secret-for-%s\n" "$1"
    exit 0
    ;;
  *)
    printf "unsupported op command: %s\n" "$cmd" >&2
    exit 2
    ;;
esac
"#;

        fs::write(&op_path, script).unwrap();
        let mut perms = fs::metadata(&op_path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&op_path, perms).unwrap();
        op_path
    }

    #[cfg(unix)]
    fn prepend_path(dir: &Path) -> String {
        let mut parts = vec![dir.to_path_buf()];
        if let Some(current) = std::env::var_os("PATH") {
            parts.extend(std::env::split_paths(&current));
        }
        std::env::join_paths(parts)
            .unwrap()
            .to_string_lossy()
            .into_owned()
    }

    #[cfg(unix)]
    fn read_log_lines(path: &Path) -> Vec<String> {
        let content = fs::read_to_string(path).unwrap_or_default();
        content
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn test_onepassword_config_serialization() {
        let config = OnePasswordConfig {
            reference: "op://vault/item/password".to_string(),
        };

        let json = serde_json::to_string(&config).unwrap();
        assert!(json.contains("\"ref\""));

        let parsed: OnePasswordConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(config, parsed);
    }

    #[test]
    fn test_simple_config() {
        let config = OnePasswordConfig::new("op://Personal/GitHub/token");
        assert_eq!(config.reference, "op://Personal/GitHub/token");
    }

    #[test]
    fn test_config_new_from_string() {
        let config = OnePasswordConfig::new(String::from("op://vault/item/field"));
        assert_eq!(config.reference, "op://vault/item/field");
    }

    #[test]
    fn test_config_new_from_str_slice() {
        let ref_str = "op://vault/item/field";
        let config = OnePasswordConfig::new(ref_str);
        assert_eq!(config.reference, ref_str);
    }

    #[test]
    fn test_config_equality() {
        let config1 = OnePasswordConfig::new("op://vault/item/field");
        let config2 = OnePasswordConfig::new("op://vault/item/field");
        let config3 = OnePasswordConfig::new("op://other/item/field");

        assert_eq!(config1, config2);
        assert_ne!(config1, config3);
    }

    #[test]
    fn test_config_clone() {
        let config = OnePasswordConfig::new("op://vault/item/field");
        let cloned = config.clone();
        assert_eq!(config, cloned);
    }

    #[test]
    fn test_config_debug() {
        let config = OnePasswordConfig::new("op://vault/item/field");
        let debug = format!("{config:?}");
        assert!(debug.contains("OnePasswordConfig"));
        assert!(debug.contains("op://vault/item/field"));
    }

    #[test]
    fn test_config_deserialization_with_ref_key() {
        let json = r#"{"ref": "op://vault/item/field"}"#;
        let config: OnePasswordConfig = serde_json::from_str(json).unwrap();
        assert_eq!(config.reference, "op://vault/item/field");
    }

    #[test]
    fn test_config_deserialization_camel_case() {
        // Since serde uses camelCase, the field is "ref"
        let json = r#"{"ref": "op://example/test/password"}"#;
        let config: OnePasswordConfig = serde_json::from_str(json).unwrap();
        assert_eq!(config.reference, "op://example/test/password");
    }

    #[test]
    fn test_config_deserialization_missing_ref() {
        let json = r"{}";
        let result = serde_json::from_str::<OnePasswordConfig>(json);
        assert!(result.is_err());
    }

    #[test]
    fn test_config_with_special_characters() {
        let config = OnePasswordConfig::new("op://My Vault/My Item 2024/api-key_v1");
        assert!(config.reference.contains("My Vault"));
        assert!(config.reference.contains("api-key_v1"));
    }

    #[test]
    fn test_resolver_provider_name() {
        assert_eq!(OnePasswordResolver::new().provider_name(), "onepassword");
    }

    #[test]
    fn test_resolver_supports_native_batch() {
        assert!(OnePasswordResolver::new().supports_native_batch());
    }

    #[test]
    fn test_resolver_debug_output() {
        let debug = format!("{:?}", OnePasswordResolver::new());
        assert!(debug.contains("OnePasswordResolver"));
    }

    #[tokio::test]
    async fn test_resolve_batch_empty() {
        let empty: HashMap<String, SecretSpec> = HashMap::new();
        let result = OnePasswordResolver::new().resolve_batch(&empty).await;
        assert!(result.is_ok_and(|secrets| secrets.is_empty()));
    }

    #[test]
    fn test_config_roundtrip_serialization() {
        let original = OnePasswordConfig::new("op://vault/item/field");
        let json = serde_json::to_string(&original).unwrap();
        let parsed: OnePasswordConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(original, parsed);
    }

    #[test]
    fn test_config_empty_reference() {
        // Empty reference should be allowed at config level
        let config = OnePasswordConfig::new("");
        assert_eq!(config.reference, "");
    }

    #[test]
    fn test_config_unicode_reference() {
        let config = OnePasswordConfig::new("op://vault/项目/密码");
        assert_eq!(config.reference, "op://vault/项目/密码");
    }

    #[cfg(unix)]
    fn process_is_running(pid: &str) -> bool {
        std::process::Command::new("kill")
            .args(["-0", pid])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_op_that_never_answers_is_stopped_and_the_secret_fails() {
        let temp = tempfile::tempdir().unwrap();
        write_fake_op_shim(temp.path());
        let log_path = temp.path().join("op.log");
        let pid_path = temp.path().join("op.pid");
        let path = prepend_path(temp.path());
        let log_path_str = log_path.to_string_lossy().into_owned();
        let pid_path_str = pid_path.to_string_lossy().into_owned();

        let started = std::time::Instant::now();
        let outcome = temp_env::async_with_vars(
            [
                ("PATH", Some(path.as_str())),
                ("OP_TEST_LOG", Some(log_path_str.as_str())),
                ("OP_TEST_PIDFILE", Some(pid_path_str.as_str())),
                ("OP_TEST_HANG_READ", Some("1")),
                ("OP_SERVICE_ACCOUNT_TOKEN", None),
            ],
            async {
                let resolver = OnePasswordResolver::with_patience(super::super::cli::Patience {
                    notice_after: std::time::Duration::from_millis(100),
                    give_up_after: std::time::Duration::from_millis(600),
                });
                resolver
                    .resolve("API_KEY", &SecretSpec::new("op://vault/service/api_key"))
                    .await
            },
        )
        .await;

        let error = outcome
            .expect_err("a silent op must fail the secret")
            .to_string();
        assert!(error.contains("API_KEY"), "{error}");
        assert!(error.contains("did not answer"), "{error}");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "gave up after {:?}",
            started.elapsed()
        );
        // The runtime reaps the killed child in the background, so allow it a moment.
        let pid = fs::read_to_string(&pid_path).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while process_is_running(pid.trim()) && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(
            !process_is_running(pid.trim()),
            "the op process {} was left running",
            pid.trim()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_empty_value_is_accepted() {
        let temp = tempfile::tempdir().unwrap();
        write_fake_op_shim(temp.path());
        let log_path = temp.path().join("op.log");
        let path = prepend_path(temp.path());
        let log_path_str = log_path.to_string_lossy().into_owned();

        let value = temp_env::async_with_vars(
            [
                ("PATH", Some(path.as_str())),
                ("OP_TEST_LOG", Some(log_path_str.as_str())),
                ("OP_TEST_EMPTY_READ", Some("1")),
                ("OP_SERVICE_ACCOUNT_TOKEN", None),
            ],
            async {
                OnePasswordResolver::new()
                    .resolve("EMPTY_ON_PURPOSE", &SecretSpec::new("op://vault/service/f"))
                    .await
            },
        )
        .await
        .unwrap();

        assert_eq!(value, "");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_cli_preflight_runs_once_for_parallel_batch_reads() {
        let temp = tempfile::tempdir().unwrap();
        write_fake_op_shim(temp.path());
        let log_path = temp.path().join("op.log");
        let path = prepend_path(temp.path());
        let log_path_str = log_path.to_string_lossy().into_owned();

        temp_env::async_with_vars(
            [
                ("PATH", Some(path.as_str())),
                ("OP_TEST_LOG", Some(log_path_str.as_str())),
                ("OP_SERVICE_ACCOUNT_TOKEN", None),
            ],
            async {
                let resolver = OnePasswordResolver::new();
                let secrets = HashMap::from([
                    (
                        "API_KEY".to_string(),
                        SecretSpec::new("op://vault/service/api_key"),
                    ),
                    (
                        "DB_PASSWORD".to_string(),
                        SecretSpec::new("op://vault/service/db_password"),
                    ),
                    (
                        "JWT_SECRET".to_string(),
                        SecretSpec::new("op://vault/service/jwt_secret"),
                    ),
                ]);

                let secret_values = resolver.resolve_batch(&secrets).await.unwrap();
                assert_eq!(secret_values.len(), 3);
            },
        )
        .await;

        let lines = read_log_lines(&log_path);
        assert_eq!(
            lines.iter().filter(|line| *line == "whoami").count(),
            1,
            "expected exactly one auth preflight, got log lines: {lines:?}"
        );
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.starts_with("read:"))
                .count(),
            3,
            "expected one read per secret, got log lines: {lines:?}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cli_authentication_and_read_use_the_current_credential_scope()
    -> Result<(), Box<dyn std::error::Error>> {
        const CREDENTIAL: &str = "CUENV_OP_TEST_CACHE_CREDENTIAL";
        let temp = tempfile::tempdir()?;
        write_fake_op_shim(temp.path());
        let log = temp.path().join("op.log");
        let path = prepend_path(temp.path());
        let log_path = log.to_string_lossy();
        temp_env::async_with_vars(
            [
                ("PATH", Some(path.as_str())),
                ("OP_TEST_LOG", Some(log_path.as_ref())),
                ("OP_SERVICE_ACCOUNT_TOKEN", None),
                (CREDENTIAL, Some("private-cache-sentinel")),
            ],
            async {
                let resolver = OnePasswordResolver::new();
                let spec = SecretSpec::new("op://vault/service/api_key");
                assert!(resolver.resolve("API_KEY", &spec).await.is_err());
                let secret = resolver
                    .resolve_with_options(ResolveSecret {
                        name: "API_KEY",
                        spec: &spec,
                        withheld_env: &BTreeSet::from([CREDENTIAL.to_owned()]),
                    })
                    .await?;
                assert_eq!(secret, "secret-for-op://vault/service/api_key");
                Ok::<_, SecretError>(())
            },
        )
        .await?;
        assert_eq!(
            read_log_lines(&log),
            ["whoami", "read:op://vault/service/api_key"]
        );
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_cli_preflight_signed_out_bootstraps_then_runs_parallel_reads() {
        let temp = tempfile::tempdir().unwrap();
        write_fake_op_shim(temp.path());
        let log_path = temp.path().join("op.log");
        let path = prepend_path(temp.path());
        let log_path_str = log_path.to_string_lossy().into_owned();

        temp_env::async_with_vars(
            [
                ("PATH", Some(path.as_str())),
                ("OP_TEST_LOG", Some(log_path_str.as_str())),
                ("OP_TEST_FAIL_WHOAMI", Some("1")),
                ("OP_SERVICE_ACCOUNT_TOKEN", None),
            ],
            async {
                let resolver = OnePasswordResolver::new();
                let secrets = HashMap::from([
                    ("A".to_string(), SecretSpec::new("op://vault/item/a")),
                    ("B".to_string(), SecretSpec::new("op://vault/item/b")),
                ]);

                let result = resolver.resolve_batch(&secrets).await;
                assert!(result.is_ok(), "expected bootstrap read to recover auth");
                assert_eq!(result.unwrap().len(), 2);
            },
        )
        .await;

        let lines = read_log_lines(&log_path);
        assert_eq!(
            lines.iter().filter(|line| *line == "whoami").count(),
            1,
            "expected single preflight attempt, got log lines: {lines:?}"
        );
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.starts_with("read:"))
                .count(),
            2,
            "expected one read per secret after bootstrap auth, got log lines: {lines:?}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_cli_preflight_bootstrap_read_failure_fails_fast() {
        let temp = tempfile::tempdir().unwrap();
        write_fake_op_shim(temp.path());
        let log_path = temp.path().join("op.log");
        let path = prepend_path(temp.path());
        let log_path_str = log_path.to_string_lossy().into_owned();

        temp_env::async_with_vars(
            [
                ("PATH", Some(path.as_str())),
                ("OP_TEST_LOG", Some(log_path_str.as_str())),
                ("OP_TEST_FAIL_WHOAMI", Some("1")),
                ("OP_TEST_FAIL_READ", Some("1")),
                ("OP_SERVICE_ACCOUNT_TOKEN", None),
            ],
            async {
                let resolver = OnePasswordResolver::new();
                let secrets = HashMap::from([
                    ("A".to_string(), SecretSpec::new("op://vault/item/a")),
                    ("B".to_string(), SecretSpec::new("op://vault/item/b")),
                ]);

                let result = resolver.resolve_batch(&secrets).await;
                assert!(result.is_err());
                let err = result.unwrap_err().to_string();
                assert!(
                    err.contains("bootstrap secret read"),
                    "unexpected error: {err}"
                );
                assert!(err.contains("op signin"), "unexpected error: {err}");
                assert!(err.contains("exited with status 1"), "{err}");
                assert!(!err.contains("LEAKED-STDERR-VALUE"), "{err}");
                assert!(!err.contains("read failed: token"), "{err}");
            },
        )
        .await;

        let lines = read_log_lines(&log_path);
        assert_eq!(
            lines.iter().filter(|line| *line == "whoami").count(),
            1,
            "expected single preflight attempt, got log lines: {lines:?}"
        );
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.starts_with("read:"))
                .count(),
            1,
            "expected a single bootstrap read attempt before fail-fast, got log lines: {lines:?}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_cli_failures_report_the_exit_status_and_never_the_error_output() {
        let temp = tempfile::tempdir().unwrap();
        write_fake_op_shim(temp.path());
        let log_path = temp.path().join("op.log");
        let path = prepend_path(temp.path());
        let log_path_str = log_path.to_string_lossy().into_owned();

        // `op whoami` fails for a reason other than being signed out.
        let error = temp_env::async_with_vars(
            [
                ("PATH", Some(path.as_str())),
                ("OP_TEST_LOG", Some(log_path_str.as_str())),
                ("OP_TEST_FAIL_WHOAMI", Some("2")),
                ("OP_SERVICE_ACCOUNT_TOKEN", None),
            ],
            async {
                let resolver = OnePasswordResolver::new();
                let secrets =
                    HashMap::from([("A".to_string(), SecretSpec::new("op://vault/item/a"))]);
                resolver
                    .resolve_batch(&secrets)
                    .await
                    .unwrap_err()
                    .to_string()
            },
        )
        .await;
        assert!(error.contains("exited with status 5"), "{error}");
        assert!(!error.contains("LEAKED-STDERR-VALUE"), "{error}");
        assert!(!error.contains("whoami broke"), "{error}");

        // A single read fails.
        let error = temp_env::async_with_vars(
            [
                ("PATH", Some(path.as_str())),
                ("OP_TEST_LOG", Some(log_path_str.as_str())),
                ("OP_TEST_FAIL_READ", Some("1")),
                ("OP_SERVICE_ACCOUNT_TOKEN", None),
            ],
            async {
                let resolver = OnePasswordResolver::new();
                let spec = SecretSpec::new("op://vault/item/a");
                resolver.resolve("A", &spec).await.unwrap_err().to_string()
            },
        )
        .await;
        assert!(error.contains("exited with status 1"), "{error}");
        assert!(!error.contains("LEAKED-STDERR-VALUE"), "{error}");
        assert!(!error.contains("read failed: token"), "{error}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_cli_preflight_missing_op_reports_clear_error() {
        let empty_dir = tempfile::tempdir().unwrap();
        let path = empty_dir.path().to_string_lossy().into_owned();

        temp_env::async_with_vars(
            [
                ("PATH", Some(path.as_str())),
                ("OP_SERVICE_ACCOUNT_TOKEN", None),
            ],
            async {
                let resolver = OnePasswordResolver::new();
                let spec = SecretSpec::new("op://vault/item/password");

                let result = resolver.resolve("missing-op", &spec).await;
                assert!(result.is_err());
                let err = result.unwrap_err().to_string();
                assert!(err.contains("1Password CLI"), "unexpected error: {err}");
                assert!(err.contains("not found"), "unexpected error: {err}");
            },
        )
        .await;
    }
}
