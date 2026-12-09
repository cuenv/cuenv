//! Secrets provider setup commands

use crate::cli::{CliError, SecretsProvider};
use cuenv_core::http;
use sha2::{Digest, Sha256};
use std::path::Path;

/// Default WASM URL for 1Password SDK v0.3.1
const ONEPASSWORD_WASM_URL: &str =
    "https://github.com/1Password/onepassword-sdk-go/raw/refs/tags/v0.3.1/internal/wasm/core.wasm";
/// SHA-256 of the default WASM module, lowercase hex. This is the same digest
/// `flake.nix` pins as `onepassword-wasm` (SRI `sha256-hY3SBC67...`); change
/// both together when the URL moves to another SDK tag.
const ONEPASSWORD_WASM_SHA256: &str =
    "858dd2042ebbf6f50d0e4a511237d4580690c42e66acf4217584ae50ac7e8f6a";
const ONEPASSWORD_WASM_FILE: &str = "onepassword-core.wasm";
const SHA256_HEX_LEN: usize = 64;
const BYTES_PER_MEBIBYTE: usize = 1024 * 1024;

/// Inputs of `cuenv secrets setup`.
#[derive(Debug, Clone, Copy)]
pub struct SecretsSetupOptions<'a> {
    /// Provider to set up.
    pub provider: SecretsProvider,
    /// Custom WASM download URL; requires `wasm_sha256`.
    pub wasm_url: Option<&'a str>,
    /// Expected SHA-256 (hex) of the module at `wasm_url`.
    pub wasm_sha256: Option<&'a str>,
}

/// A WASM module to download and the digest it must have.
#[derive(Debug, PartialEq, Eq)]
struct WasmSource<'a> {
    url: &'a str,
    sha256: String,
}

/// Execute the secrets setup command.
///
/// # Errors
///
/// Returns an error if the WASM file cannot be downloaded, does not match its
/// expected SHA-256, or cannot be saved.
pub fn execute_secrets_setup(options: SecretsSetupOptions<'_>) -> Result<(), CliError> {
    match options.provider {
        SecretsProvider::Onepassword => {
            setup_onepassword(&wasm_source(options.wasm_url, options.wasm_sha256)?)
        }
        SecretsProvider::Infisical => setup_infisical(),
    }
}

/// Choose the module to download. The built-in URL carries the pinned digest;
/// a custom URL must come with its own, because cuenv runs the module in
/// process with the service account token.
fn wasm_source<'a>(url: Option<&'a str>, sha256: Option<&str>) -> Result<WasmSource<'a>, CliError> {
    match (url, sha256) {
        (None, None) => Ok(WasmSource {
            url: ONEPASSWORD_WASM_URL,
            sha256: ONEPASSWORD_WASM_SHA256.to_string(),
        }),
        (Some(url), Some(sha256)) => Ok(WasmSource {
            url,
            sha256: normalize_sha256(sha256)?,
        }),
        (Some(_), None) => Err(CliError::config(
            "--wasm-url needs --wasm-sha256: cuenv only runs a 1Password WASM module whose SHA-256 it has verified",
        )),
        (None, Some(_)) => Err(CliError::config(
            "--wasm-sha256 only applies together with --wasm-url",
        )),
    }
}

/// Accept 64 hex digits in either case and return them lowercase.
fn normalize_sha256(value: &str) -> Result<String, CliError> {
    let value = value.trim();
    if value.len() == SHA256_HEX_LEN && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(value.to_ascii_lowercase())
    } else {
        Err(CliError::config(format!(
            "--wasm-sha256 must be {SHA256_HEX_LEN} hexadecimal digits (a SHA-256), got {} characters",
            value.len()
        )))
    }
}

/// The SHA-256 (lowercase hex) of `bytes` when it differs from `expected`.
fn digest_mismatch(bytes: &[u8], expected: &str) -> Option<String> {
    let actual = hex::encode(Sha256::digest(bytes));
    (actual != expected).then_some(actual)
}

/// Fail unless `bytes` hash to `expected` (lowercase hex).
fn verify_sha256(bytes: &[u8], expected: &str) -> Result<(), CliError> {
    match digest_mismatch(bytes, expected) {
        None => Ok(()),
        Some(actual) => Err(CliError::config(format!(
            "1Password WASM SDK SHA-256 mismatch: expected {expected}, got {actual}"
        ))),
    }
}

/// Write verified module bytes to `wasm_path` without ever leaving a partial
/// or unverified file there.
fn install_verified(wasm_path: &Path, bytes: &[u8], expected_sha256: &str) -> Result<(), CliError> {
    verify_sha256(bytes, expected_sha256)?;

    let directory = wasm_path
        .parent()
        .ok_or_else(|| CliError::config("WASM cache path has no parent directory"))?;
    let mut staged = tempfile::NamedTempFile::new_in(directory)
        .map_err(|e| CliError::config(format!("Failed to create temporary WASM file: {e}")))?;
    std::io::Write::write_all(&mut staged, bytes)
        .map_err(|e| CliError::config(format!("Failed to write WASM file: {e}")))?;
    staged
        .persist(wasm_path)
        .map_err(|e| CliError::config(format!("Failed to write WASM file: {}", e.error)))?;
    Ok(())
}

/// Set up 1Password by downloading the WASM SDK
fn setup_onepassword(source: &WasmSource<'_>) -> Result<(), CliError> {
    // Get cache directory
    let cache_dir = dirs::cache_dir()
        .ok_or_else(|| CliError::config("Could not determine cache directory"))?
        .join("cuenv")
        .join("wasm");

    // Create cache directory if it doesn't exist
    std::fs::create_dir_all(&cache_dir)
        .map_err(|e| CliError::config(format!("Failed to create cache directory: {e}")))?;

    let wasm_path = cache_dir.join(ONEPASSWORD_WASM_FILE);

    // A file already in the cache is trusted only if it has the expected
    // digest; an older cuenv stored whatever the download returned.
    if wasm_path.exists() {
        let existing = std::fs::read(&wasm_path)
            .map_err(|e| CliError::config(format!("Failed to read cached WASM file: {e}")))?;
        if let Some(actual) = digest_mismatch(&existing, &source.sha256) {
            return Err(CliError::config(format!(
                "The cached 1Password WASM SDK at {} has SHA-256 {actual}, not the expected {}. Delete it and run this command again.",
                wasm_path.display(),
                source.sha256
            )));
        }
        cuenv_events::println_redacted(&format!(
            "1Password WASM SDK already downloaded and verified at: {}",
            wasm_path.display()
        ));
        cuenv_events::println_redacted(
            "To re-download, delete the file and run this command again.",
        );
        return Ok(());
    }

    cuenv_events::println_redacted("Downloading 1Password WASM SDK...");
    cuenv_events::println_redacted(&format!("Source: {}", source.url));

    // Download the WASM file
    http::ensure_rustls_crypto_provider().map_err(|e| CliError::config(e.to_string()))?;
    let response = reqwest::blocking::get(source.url)
        .map_err(|e| CliError::config(format!("Failed to download WASM: {e}")))?;

    if !response.status().is_success() {
        return Err(CliError::config(format!(
            "Failed to download WASM: HTTP {}",
            response.status()
        )));
    }

    let bytes = response
        .bytes()
        .map_err(|e| CliError::config(format!("Failed to read response: {e}")))?;

    // Verify, then write to cache
    install_verified(&wasm_path, &bytes, &source.sha256)?;
    cuenv_events::println_redacted(&format!("Verified SHA-256 {}", source.sha256));

    let size_mb = format_download_size_mb(bytes.len());
    cuenv_events::println_redacted(&format!(
        "Downloaded {size_mb} MB to: {}",
        wasm_path.display()
    ));
    cuenv_events::println_redacted("");
    cuenv_events::println_redacted("1Password HTTP mode is now enabled!");
    cuenv_events::println_redacted("Set OP_SERVICE_ACCOUNT_TOKEN to use HTTP mode instead of CLI.");

    Ok(())
}

/// Set up Infisical by validating the authentication environment, with the
/// same precedence the resolver applies (see
/// `cuenv_secretspec::InfisicalAuthMethod`).
#[cfg(feature = "infisical")]
fn setup_infisical() -> Result<(), CliError> {
    use cuenv_secretspec::InfisicalAuthMethod;

    match InfisicalAuthMethod::from_process_env() {
        Ok(InfisicalAuthMethod::Universal) => {
            cuenv_events::println_redacted("Infisical Universal Auth environment detected.");
            cuenv_events::println_redacted(
                "cuenv will use INFISICAL_CLIENT_ID and INFISICAL_CLIENT_SECRET.",
            );
            Ok(())
        }
        Ok(InfisicalAuthMethod::Oidc) => {
            cuenv_events::println_redacted("Infisical OIDC Auth environment detected.");
            cuenv_events::println_redacted(
                "cuenv will use INFISICAL_MACHINE_IDENTITY_ID and INFISICAL_JWT.",
            );
            Ok(())
        }
        Ok(InfisicalAuthMethod::Token) => {
            cuenv_events::println_redacted("Infisical token environment detected.");
            cuenv_events::println_redacted("cuenv will use INFISICAL_TOKEN.");
            Ok(())
        }
        Err(error) if error.needs_native() => {
            cuenv_events::println_redacted("Infisical authentication environment detected.");
            cuenv_events::println_redacted(&format!("{error}."));
            Ok(())
        }
        Err(error) => Err(CliError::config(format!("{error}."))),
    }
}

#[cfg(not(feature = "infisical"))]
fn setup_infisical() -> Result<(), CliError> {
    Err(CliError::config(
        "This cuenv was built without Infisical support (the `infisical` feature).",
    ))
}

fn format_download_size_mb(byte_count: usize) -> String {
    let centi_mb = ((byte_count as u128) * 100 + (BYTES_PER_MEBIBYTE as u128 / 2))
        / BYTES_PER_MEBIBYTE as u128;

    format!("{}.{:02}", centi_mb / 100, centi_mb % 100)
}

#[cfg(test)]
mod tests {
    use super::{
        BYTES_PER_MEBIBYTE, ONEPASSWORD_WASM_SHA256, ONEPASSWORD_WASM_URL, WasmSource,
        format_download_size_mb, install_verified, normalize_sha256, verify_sha256, wasm_source,
    };
    use sha2::{Digest, Sha256};

    fn digest(bytes: &[u8]) -> String {
        hex::encode(Sha256::digest(bytes))
    }

    #[test]
    fn format_download_size_mb_keeps_two_decimal_places() {
        assert_eq!(format_download_size_mb(0), "0.00");
        assert_eq!(format_download_size_mb(1), "0.00");
        assert_eq!(format_download_size_mb(BYTES_PER_MEBIBYTE), "1.00");
        assert_eq!(format_download_size_mb(BYTES_PER_MEBIBYTE * 3 / 2), "1.50");
        assert_eq!(format_download_size_mb(BYTES_PER_MEBIBYTE - 1), "1.00");
    }

    #[test]
    fn pinned_digest_is_lowercase_sha256_hex() {
        assert_eq!(ONEPASSWORD_WASM_SHA256.len(), 64);
        assert!(
            ONEPASSWORD_WASM_SHA256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
    }

    #[test]
    fn default_source_uses_the_pinned_digest() {
        assert_eq!(
            wasm_source(None, None).unwrap(),
            WasmSource {
                url: ONEPASSWORD_WASM_URL,
                sha256: ONEPASSWORD_WASM_SHA256.to_string(),
            }
        );
    }

    #[test]
    fn custom_url_requires_an_explicit_digest() {
        let error = wasm_source(Some("https://example.com/core.wasm"), None).unwrap_err();
        assert!(error.to_string().contains("--wasm-sha256"), "{error}");
    }

    #[test]
    fn digest_without_a_custom_url_is_rejected() {
        assert!(wasm_source(None, Some(ONEPASSWORD_WASM_SHA256)).is_err());
    }

    #[test]
    fn custom_source_normalizes_the_digest_to_lowercase() {
        let upper = ONEPASSWORD_WASM_SHA256.to_ascii_uppercase();
        let source = wasm_source(Some("https://example.com/core.wasm"), Some(&upper)).unwrap();
        assert_eq!(source.sha256, ONEPASSWORD_WASM_SHA256);
    }

    #[test]
    fn malformed_digests_are_rejected() {
        assert!(normalize_sha256("").is_err());
        assert!(normalize_sha256("abc123").is_err());
        assert!(normalize_sha256(&"g".repeat(64)).is_err());
        assert!(normalize_sha256(&"a".repeat(65)).is_err());
    }

    #[test]
    fn verify_sha256_accepts_only_the_matching_digest() {
        let bytes = b"module bytes";
        assert!(verify_sha256(bytes, &digest(bytes)).is_ok());
        let error = verify_sha256(b"tampered bytes", &digest(bytes)).unwrap_err();
        assert!(error.to_string().contains("mismatch"), "{error}");
    }

    #[test]
    fn install_verified_writes_matching_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("onepassword-core.wasm");
        let bytes = b"\0asm module";

        install_verified(&path, bytes, &digest(bytes)).unwrap();

        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn install_verified_leaves_nothing_behind_on_mismatch() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("onepassword-core.wasm");

        let result = install_verified(&path, b"unexpected bytes", &digest(b"expected bytes"));

        assert!(result.is_err());
        assert!(!path.exists());
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }
}
