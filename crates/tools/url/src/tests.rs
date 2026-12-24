use super::{ToolExtract, ToolProvider, ToolResolveRequest, ToolSource, UrlToolProvider};
use cuenv_tool_runtime::{Arch, Os, Platform};

#[test]
fn test_provider_name() {
    let provider = UrlToolProvider::new();
    assert_eq!(provider.name(), "url");
}

#[test]
fn test_provider_new_defers_client_initialization() {
    let provider = UrlToolProvider::new();
    assert!(provider.client.get().is_none());
}

#[test]
fn test_can_handle_url_source() {
    let provider = UrlToolProvider::new();
    let source = ToolSource::Url {
        url: "https://example.com/tool".to_string(),
        extract: vec![],
    };
    assert!(provider.can_handle(&source));
}

#[test]
fn test_cannot_handle_github_source() {
    let provider = UrlToolProvider::new();
    let source = ToolSource::GitHub {
        repo: "owner/repo".to_string(),
        tag: "v1.0.0".to_string(),
        asset: "tool.tar.gz".to_string(),
        extract: vec![],
    };
    assert!(!provider.can_handle(&source));
}

#[tokio::test]
async fn test_resolve_simple_url() {
    let provider = UrlToolProvider::new();
    let config = serde_json::json!({
        "type": "url",
        "url": "https://example.com/tool-{version}-{os}-{arch}.tar.gz"
    });
    let platform = Platform::new(Os::Linux, Arch::X86_64);
    let request = ToolResolveRequest {
        tool_name: "mytool",
        version: "1.0.0",
        platform: &platform,
        config: &config,
        token: None,
    };

    let resolved = provider.resolve(&request).await.unwrap();
    assert_eq!(resolved.name, "mytool");
    assert_eq!(resolved.version, "1.0.0");

    match &resolved.source {
        ToolSource::Url { url, extract } => {
            assert_eq!(url, "https://example.com/tool-1.0.0-linux-x86_64.tar.gz");
            assert_eq!(extract.as_slice(), []);
        }
        _ => panic!("Expected URL source"),
    }
}

#[tokio::test]
async fn test_resolve_url_with_path() {
    let provider = UrlToolProvider::new();
    let config = serde_json::json!({
        "type": "url",
        "url": "https://example.com/tool-{version}.tar.gz",
        "path": "tool-{version}/bin/tool"
    });
    let platform = Platform::new(Os::Linux, Arch::X86_64);
    let request = ToolResolveRequest {
        tool_name: "mytool",
        version: "2.0.0",
        platform: &platform,
        config: &config,
        token: None,
    };

    let resolved = provider.resolve(&request).await.unwrap();
    match &resolved.source {
        ToolSource::Url { url, extract } => {
            assert_eq!(url, "https://example.com/tool-2.0.0.tar.gz");
            assert_eq!(extract.len(), 1);
            match &extract[0] {
                ToolExtract::Bin { path, .. } => {
                    assert_eq!(path, "tool-2.0.0/bin/tool");
                }
                _ => panic!("Expected Bin extract"),
            }
        }
        _ => panic!("Expected URL source"),
    }
}

#[tokio::test]
async fn test_resolve_url_missing_url_field() {
    let provider = UrlToolProvider::new();
    let config = serde_json::json!({
        "type": "url"
    });
    let platform = Platform::new(Os::Linux, Arch::X86_64);
    let request = ToolResolveRequest {
        tool_name: "mytool",
        version: "1.0.0",
        platform: &platform,
        config: &config,
        token: None,
    };

    assert!(provider.resolve(&request).await.is_err());
}

// ==========================================================================
// cache hits
// ==========================================================================

fn resolved_url(url: &str, platform: Platform) -> super::ResolvedTool {
    super::ResolvedTool {
        name: "tool".to_string(),
        version: "1.0.0".to_string(),
        platform,
        source: ToolSource::Url {
            url: url.to_string(),
            extract: vec![],
        },
    }
}

fn fetched_like(
    resolved: &super::ResolvedTool,
    options: &super::ToolOptions,
) -> std::path::PathBuf {
    let entry = UrlToolProvider::cache_entry(resolved, options);
    let binary = entry.dir().join("bin").join("tool");
    std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
    std::fs::write(&binary, b"binary").unwrap();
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
    binary
}

#[test]
fn a_cache_hit_needs_this_url_and_platform() {
    let temp = tempfile::TempDir::new().unwrap();
    let options = super::ToolOptions::new().with_cache_dir(temp.path().to_path_buf());
    let provider = UrlToolProvider::new();
    let linux = Platform::new(Os::Linux, Arch::X86_64);
    let resolved = resolved_url("https://example.com/tool-linux.tar.gz", linux.clone());
    assert!(!provider.is_cached(&resolved, &options));

    fetched_like(&resolved, &options);
    assert!(provider.is_cached(&resolved, &options));

    // The same name and version from another URL or for another platform is
    // a different file.
    assert!(!provider.is_cached(
        &resolved_url("https://example.com/other.tar.gz", linux),
        &options
    ));
    assert!(!provider.is_cached(
        &resolved_url(
            "https://example.com/tool-linux.tar.gz",
            Platform::new(Os::Linux, Arch::Arm64)
        ),
        &options
    ));
}

#[test]
fn a_directory_or_a_dangling_link_is_not_a_cached_binary() {
    let temp = tempfile::TempDir::new().unwrap();
    let options = super::ToolOptions::new().with_cache_dir(temp.path().to_path_buf());
    let provider = UrlToolProvider::new();
    let resolved = resolved_url(
        "https://example.com/tool.tar.gz",
        Platform::new(Os::Linux, Arch::X86_64),
    );
    let binary = fetched_like(&resolved, &options);

    std::fs::remove_file(&binary).unwrap();
    std::fs::create_dir(&binary).unwrap();
    assert!(!provider.is_cached(&resolved, &options));
    std::fs::remove_dir(&binary).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(temp.path().join("missing"), &binary).unwrap();
        assert!(!provider.is_cached(&resolved, &options));
    }
}
