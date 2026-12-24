use super::{
    ApiFailure, Authentication, GitHubToolProvider, RateLimitInfo, Release, ResolvedTool,
    ToolExtract, ToolOptions, ToolProvider, ToolSource,
};
use cuenv_tool_runtime::{Arch, Os, Platform};
use tempfile::TempDir;

fn with_token_env<R>(
    github_token: Option<&str>,
    gh_token: Option<&str>,
    test: impl FnOnce() -> R,
) -> R {
    temp_env::with_vars(
        [("GITHUB_TOKEN", github_token), ("GH_TOKEN", gh_token)],
        test,
    )
}

// ==========================================================================
// GitHubToolProvider construction and ToolProvider trait tests
// ==========================================================================

#[test]
fn test_provider_name() {
    let provider = GitHubToolProvider::new();
    assert_eq!(provider.name(), "github");
}

#[test]
fn test_provider_description() {
    let provider = GitHubToolProvider::new();
    assert_eq!(provider.description(), "Fetch tools from GitHub Releases");
}

#[test]
fn test_provider_default() {
    let provider = GitHubToolProvider::default();
    assert_eq!(provider.name(), "github");
}

#[test]
fn test_provider_new_defers_client_initialization() {
    let provider = GitHubToolProvider::new();
    assert!(provider.client.get().is_none());
}

#[test]
fn test_can_handle() {
    let provider = GitHubToolProvider::new();

    let github_source = ToolSource::GitHub {
        repo: "org/repo".into(),
        tag: "v1".into(),
        asset: "file.zip".into(),
        extract: vec![],
    };
    assert!(provider.can_handle(&github_source));

    let nix_source = ToolSource::Nix {
        flake: "nixpkgs".into(),
        package: "jq".into(),
        output: None,
    };
    assert!(!provider.can_handle(&nix_source));
}

#[test]
fn test_can_handle_github_with_path() {
    let provider = GitHubToolProvider::new();

    let source = ToolSource::GitHub {
        repo: "owner/repo".into(),
        tag: "v1.0.0".into(),
        asset: "archive.tar.gz".into(),
        extract: vec![ToolExtract::Bin {
            path: "bin/tool".into(),
            as_name: None,
        }],
    };
    assert!(provider.can_handle(&source));
}

// ==========================================================================
// cache entry tests
// ==========================================================================

fn resolved_from(asset: &str, extract: Vec<ToolExtract>, platform: Platform) -> ResolvedTool {
    ResolvedTool {
        name: "foundationdb".to_string(),
        version: "7.3.63".to_string(),
        platform,
        source: ToolSource::GitHub {
            repo: "apple/foundationdb".to_string(),
            tag: "7.3.63".to_string(),
            asset: asset.to_string(),
            extract,
        },
    }
}

fn arm_mac() -> Platform {
    Platform::new(Os::Darwin, Arch::Arm64)
}

/// Put `contents` where a fetch of `resolved` would have, as an executable.
fn fetched_like(resolved: &ResolvedTool, options: &ToolOptions, contents: &[u8]) {
    let entry = GitHubToolProvider::cache_entry(resolved, options);
    let binary = entry.dir().join("bin").join(&resolved.name);
    std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
    std::fs::write(&binary, contents).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    entry
        .commit(
            &[cuenv_tool_runtime::ProducedFile {
                path: &binary,
                executable: true,
            }],
            None,
        )
        .unwrap();
}

#[test]
fn test_cache_entry_layout_is_per_tool_version_and_source() {
    let temp_dir = TempDir::new().unwrap();
    let options = ToolOptions::new().with_cache_dir(temp_dir.path().to_path_buf());
    let resolved = resolved_from("a.pkg", vec![], arm_mac());

    let entry = GitHubToolProvider::cache_entry(&resolved, &options);

    assert!(
        entry
            .dir()
            .starts_with(temp_dir.path().join("github/foundationdb/7.3.63"))
    );
    assert_ne!(
        entry.dir(),
        GitHubToolProvider::cache_entry(&resolved_from("b.pkg", vec![], arm_mac()), &options).dir()
    );
    assert_ne!(
        entry.dir(),
        GitHubToolProvider::cache_entry(
            &resolved_from("a.pkg", vec![], Platform::new(Os::Linux, Arch::X86_64)),
            &options
        )
        .dir()
    );
}

#[test]
fn a_cache_hit_needs_this_source_and_platform() {
    let temp_dir = TempDir::new().unwrap();
    let options = ToolOptions::new().with_cache_dir(temp_dir.path().to_path_buf());
    let provider = GitHubToolProvider::new();
    let resolved = resolved_from("a.pkg", vec![], arm_mac());
    assert!(!provider.is_cached(&resolved, &options));

    fetched_like(&resolved, &options, b"binary");
    assert!(provider.is_cached(&resolved, &options));

    // The same name and version from another asset, another platform, or a
    // lockfile that now names another repository is a different tool.
    assert!(!provider.is_cached(&resolved_from("b.pkg", vec![], arm_mac()), &options));
    assert!(!provider.is_cached(
        &resolved_from("a.pkg", vec![], Platform::new(Os::Linux, Arch::Arm64)),
        &options
    ));
    let mut other_repository = resolved.clone();
    if let ToolSource::GitHub { repo, .. } = &mut other_repository.source {
        *repo = "someone/else".to_string();
    }
    assert!(!provider.is_cached(&other_repository, &options));
}

#[test]
fn a_cache_hit_is_refused_for_what_is_not_an_executable_file() {
    let temp_dir = TempDir::new().unwrap();
    let options = ToolOptions::new().with_cache_dir(temp_dir.path().to_path_buf());
    let provider = GitHubToolProvider::new();
    let resolved = resolved_from("a.pkg", vec![], arm_mac());
    fetched_like(&resolved, &options, b"binary");
    let binary = GitHubToolProvider::cache_entry(&resolved, &options)
        .dir()
        .join("bin")
        .join("foundationdb");

    // Files the old layout left, or a directory where the binary was.
    std::fs::remove_file(&binary).unwrap();
    std::fs::create_dir(&binary).unwrap();
    assert!(!provider.is_cached(&resolved, &options));
}

#[cfg(unix)]
#[test]
fn a_cache_hit_is_refused_when_the_binary_lost_its_executable_bit() {
    use std::os::unix::fs::PermissionsExt;

    let temp_dir = TempDir::new().unwrap();
    let options = ToolOptions::new().with_cache_dir(temp_dir.path().to_path_buf());
    let provider = GitHubToolProvider::new();
    let resolved = resolved_from("a.pkg", vec![], arm_mac());
    fetched_like(&resolved, &options, b"binary");
    let binary = GitHubToolProvider::cache_entry(&resolved, &options)
        .dir()
        .join("bin")
        .join("foundationdb");
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(!provider.is_cached(&resolved, &options));
}

#[test]
fn files_at_the_old_layout_are_not_a_hit() {
    let temp_dir = TempDir::new().unwrap();
    let options = ToolOptions::new().with_cache_dir(temp_dir.path().to_path_buf());
    let provider = GitHubToolProvider::new();
    let resolved = resolved_from("a.pkg", vec![], arm_mac());
    let old = temp_dir.path().join("github/foundationdb/7.3.63/bin");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("foundationdb"), b"whatever was there").unwrap();
    assert!(!provider.is_cached(&resolved, &options));
}

// ==========================================================================
// get_effective_token tests
// ==========================================================================

#[test]
fn test_get_effective_token_runtime_only() {
    with_token_env(None, None, || {
        let token = GitHubToolProvider::get_effective_token(Some("runtime-token"));
        assert_eq!(token, Some("runtime-token".to_string()));
    });
}

#[test]
fn test_get_effective_token_none() {
    with_token_env(None, None, || {
        let token = GitHubToolProvider::get_effective_token(None);
        assert!(token.is_none());
    });
}

#[test]
fn test_get_effective_token_github_token_priority() {
    with_token_env(Some("github-token"), Some("gh-token"), || {
        let token = GitHubToolProvider::get_effective_token(Some("runtime-token"));
        assert_eq!(token, Some("github-token".to_string()));
    });
}

#[test]
fn test_get_effective_token_gh_token_fallback() {
    with_token_env(None, Some("gh-token"), || {
        let token = GitHubToolProvider::get_effective_token(Some("runtime-token"));
        assert_eq!(token, Some("gh-token".to_string()));
    });
}

// ==========================================================================
// RateLimitInfo tests
// ==========================================================================

#[test]
fn test_rate_limit_info_from_headers() {
    use reqwest::header::{HeaderMap, HeaderValue};

    let mut headers = HeaderMap::new();
    headers.insert("x-ratelimit-limit", HeaderValue::from_static("60"));
    headers.insert("x-ratelimit-remaining", HeaderValue::from_static("0"));
    headers.insert("x-ratelimit-reset", HeaderValue::from_static("1735689600"));

    let info = RateLimitInfo::from_headers(&headers);
    assert_eq!(info.limit, Some(60));
    assert_eq!(info.remaining, Some(0));
    assert_eq!(info.reset, Some(1_735_689_600));
    assert!(info.is_exceeded());
}

#[test]
fn test_rate_limit_info_not_exceeded() {
    use reqwest::header::{HeaderMap, HeaderValue};

    let mut headers = HeaderMap::new();
    headers.insert("x-ratelimit-limit", HeaderValue::from_static("5000"));
    headers.insert("x-ratelimit-remaining", HeaderValue::from_static("4999"));

    let info = RateLimitInfo::from_headers(&headers);
    assert!(!info.is_exceeded());
}

#[test]
fn test_rate_limit_info_format_status() {
    let info = RateLimitInfo {
        limit: Some(60),
        remaining: Some(0),
        reset: None,
    };
    assert_eq!(
        info.format_status(),
        Some("0/60 requests remaining".to_string())
    );

    let info_partial = RateLimitInfo {
        limit: Some(60),
        remaining: None,
        reset: None,
    };
    assert_eq!(info_partial.format_status(), None);
}

#[test]
fn test_rate_limit_info_empty_headers() {
    let headers = reqwest::header::HeaderMap::new();
    let info = RateLimitInfo::from_headers(&headers);

    assert_eq!(info.limit, None);
    assert_eq!(info.remaining, None);
    assert_eq!(info.reset, None);
    assert!(!info.is_exceeded());
}

#[test]
fn test_rate_limit_info_default() {
    let info = RateLimitInfo::default();
    assert_eq!(info.limit, None);
    assert_eq!(info.remaining, None);
    assert_eq!(info.reset, None);
    assert!(!info.is_exceeded());
}

#[test]
fn test_rate_limit_info_format_status_missing_remaining() {
    let info = RateLimitInfo {
        limit: Some(60),
        remaining: None,
        reset: None,
    };
    assert!(info.format_status().is_none());
}

#[test]
fn test_rate_limit_info_format_status_missing_limit() {
    let info = RateLimitInfo {
        limit: None,
        remaining: Some(50),
        reset: None,
    };
    assert!(info.format_status().is_none());
}

#[test]
fn test_rate_limit_info_format_reset_duration_none() {
    let info = RateLimitInfo {
        limit: None,
        remaining: None,
        reset: None,
    };
    assert!(info.format_reset_duration().is_none());
}

#[test]
fn test_rate_limit_info_format_reset_duration_past() {
    // Use a timestamp in the past
    let info = RateLimitInfo {
        limit: None,
        remaining: None,
        reset: Some(0), // epoch
    };
    // Should return "now" for past timestamps
    assert_eq!(info.format_reset_duration(), Some("now".to_string()));
}

#[test]
fn test_rate_limit_info_invalid_header_values() {
    use reqwest::header::{HeaderMap, HeaderValue};

    let mut headers = HeaderMap::new();
    headers.insert(
        "x-ratelimit-limit",
        HeaderValue::from_static("not-a-number"),
    );
    headers.insert("x-ratelimit-remaining", HeaderValue::from_static("invalid"));

    let info = RateLimitInfo::from_headers(&headers);
    assert_eq!(info.limit, None);
    assert_eq!(info.remaining, None);
}

// ==========================================================================
// build_api_error tests
// ==========================================================================

#[test]
fn authentication_matches_token_presence() {
    assert!(matches!(
        Authentication::from_token(None),
        Authentication::Anonymous
    ));
    assert!(matches!(
        Authentication::from_token(Some("")),
        Authentication::Authenticated
    ));
}

#[test]
fn test_build_api_error_rate_limit_exceeded_unauthenticated() {
    let rate_limit = RateLimitInfo {
        limit: Some(60),
        remaining: Some(0),
        reset: Some(1_735_689_600),
    };

    let error = GitHubToolProvider::build_api_error(
        &ApiFailure {
            status: reqwest::StatusCode::FORBIDDEN,
            rate_limit: &rate_limit,
            authentication: Authentication::Anonymous,
        },
        "release owner/repo v1.0.0",
    );

    let msg = error.to_string();
    assert!(msg.contains("rate limit exceeded"));
    let cuenv_core::Error::Tool(cuenv_core::ToolError::Resolution {
        help: Some(help), ..
    }) = error
    else {
        panic!("expected a tool resolution error with help");
    };
    assert!(help.contains("Set GITHUB_TOKEN"));
}

#[test]
fn test_build_api_error_rate_limit_exceeded_authenticated() {
    let rate_limit = RateLimitInfo {
        limit: Some(5000),
        remaining: Some(0),
        reset: None,
    };

    let error = GitHubToolProvider::build_api_error(
        &ApiFailure {
            status: reqwest::StatusCode::FORBIDDEN,
            rate_limit: &rate_limit,
            authentication: Authentication::Authenticated,
        },
        "release owner/repo v1.0.0",
    );

    let msg = error.to_string();
    assert!(msg.contains("rate limit exceeded"));
    let cuenv_core::Error::Tool(cuenv_core::ToolError::Resolution {
        help: Some(help), ..
    }) = error
    else {
        panic!("expected a tool resolution error with help");
    };
    assert!(help.contains("Wait for the rate limit"));
}

#[test]
fn test_build_api_error_forbidden_not_rate_limit() {
    let rate_limit = RateLimitInfo {
        limit: Some(60),
        remaining: Some(30),
        reset: None,
    };

    let error = GitHubToolProvider::build_api_error(
        &ApiFailure {
            status: reqwest::StatusCode::FORBIDDEN,
            rate_limit: &rate_limit,
            authentication: Authentication::Anonymous,
        },
        "release owner/repo v1.0.0",
    );

    let msg = error.to_string();
    assert!(msg.contains("Access denied"));
}

#[test]
fn test_build_api_error_not_found() {
    let rate_limit = RateLimitInfo::default();

    let error = GitHubToolProvider::build_api_error(
        &ApiFailure {
            status: reqwest::StatusCode::NOT_FOUND,
            rate_limit: &rate_limit,
            authentication: Authentication::Anonymous,
        },
        "release owner/repo v999.0.0",
    );

    let msg = error.to_string();
    assert!(msg.contains("not found"));
    assert!(msg.contains("404"));
}

#[test]
fn test_build_api_error_unauthorized() {
    let rate_limit = RateLimitInfo::default();

    let error = GitHubToolProvider::build_api_error(
        &ApiFailure {
            status: reqwest::StatusCode::UNAUTHORIZED,
            rate_limit: &rate_limit,
            authentication: Authentication::Authenticated,
        },
        "release owner/repo v1.0.0",
    );

    let msg = error.to_string();
    assert!(msg.contains("Authentication failed"));
    assert!(msg.contains("401"));
}

#[test]
fn test_build_api_error_server_error() {
    let rate_limit = RateLimitInfo::default();

    let error = GitHubToolProvider::build_api_error(
        &ApiFailure {
            status: reqwest::StatusCode::INTERNAL_SERVER_ERROR,
            rate_limit: &rate_limit,
            authentication: Authentication::Anonymous,
        },
        "asset download",
    );

    let msg = error.to_string();
    assert!(msg.contains("HTTP 500"));
}

// ==========================================================================
// is_cached tests
// ==========================================================================

#[test]
fn test_is_cached_not_cached() {
    let provider = GitHubToolProvider::new();
    let temp_dir = TempDir::new().unwrap();
    let options = ToolOptions::new().with_cache_dir(temp_dir.path().to_path_buf());

    let resolved = ResolvedTool {
        name: "mytool".to_string(),
        version: "1.0.0".to_string(),
        platform: Platform::new(Os::Darwin, Arch::Arm64),
        source: ToolSource::GitHub {
            repo: "owner/repo".to_string(),
            tag: "v1.0.0".to_string(),
            asset: "mytool.tar.gz".to_string(),
            extract: vec![],
        },
    };

    assert!(!provider.is_cached(&resolved, &options));
}

#[test]
fn test_is_cached_cached() {
    let provider = GitHubToolProvider::new();
    let temp_dir = TempDir::new().unwrap();
    let options = ToolOptions::new().with_cache_dir(temp_dir.path().to_path_buf());

    let resolved = ResolvedTool {
        name: "mytool".to_string(),
        version: "1.0.0".to_string(),
        platform: Platform::new(Os::Darwin, Arch::Arm64),
        source: ToolSource::GitHub {
            repo: "owner/repo".to_string(),
            tag: "v1.0.0".to_string(),
            asset: "mytool.tar.gz".to_string(),
            extract: vec![],
        },
    };

    // What a fetch of this source leaves behind.
    fetched_like(&resolved, &options, b"binary");

    assert!(provider.is_cached(&resolved, &options));
}

#[test]
fn test_is_cached_library_path_uses_lib_directory() {
    let provider = GitHubToolProvider::new();
    let temp_dir = TempDir::new().unwrap();
    let options = ToolOptions::new().with_cache_dir(temp_dir.path().to_path_buf());

    let resolved = ResolvedTool {
        name: "foundationdb".to_string(),
        version: "7.3.63".to_string(),
        platform: Platform::new(Os::Darwin, Arch::Arm64),
        source: ToolSource::GitHub {
            repo: "apple/foundationdb".to_string(),
            tag: "7.3.63".to_string(),
            asset: "FoundationDB-7.3.63_arm64.pkg".to_string(),
            extract: vec![ToolExtract::Lib {
                path: "libfdb_c.dylib".to_string(),
                env: None,
            }],
        },
    };

    let entry = GitHubToolProvider::cache_entry(&resolved, &options);
    let library = entry.dir().join("lib").join("libfdb_c.dylib");
    std::fs::create_dir_all(library.parent().unwrap()).unwrap();
    std::fs::write(&library, b"library").unwrap();
    assert!(!provider.is_cached(&resolved, &options), "no marker yet");
    entry
        .commit(
            &[cuenv_tool_runtime::ProducedFile {
                path: &library,
                executable: false,
            }],
            None,
        )
        .unwrap();

    assert!(provider.is_cached(&resolved, &options));
}

// ==========================================================================
// Release and Asset struct tests
// ==========================================================================

#[test]
fn test_release_deserialization() {
    let json = r#"{
            "tag_name": "v1.0.0",
            "name": "release title",
            "assets": [
                {"name": "tool-linux.tar.gz", "browser_download_url": "https://example.com/linux.tar.gz"},
                {"name": "tool-darwin.tar.gz", "browser_download_url": "https://example.com/darwin.tar.gz"}
            ]
        }"#;

    let release: Release = serde_json::from_str(json).unwrap();
    assert_eq!(release.assets.len(), 2);
    assert_eq!(release.assets[0].name, "tool-linux.tar.gz");
    assert_eq!(
        release.assets[0].browser_download_url,
        "https://example.com/linux.tar.gz"
    );
}

#[test]
fn test_release_deserialization_empty_assets() {
    let json = r#"{"tag_name": "v0.1.0", "assets": []}"#;
    let release: Release = serde_json::from_str(json).unwrap();
    assert!(release.assets.is_empty());
}
