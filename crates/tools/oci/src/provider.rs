//! OCI tool provider implementation.
//!
//! Exposes [`OciToolProvider`], which implements [`ToolProvider`] for the
//! `ToolSource::Oci { image, path }` source kind. Resolves an image reference
//! to its platform-specific manifest digest, pulls the matching layers, and
//! extracts a single binary at the configured `path` to a content-addressed
//! cache directory.

use async_trait::async_trait;
use cuenv_core::Result;
use cuenv_tool_runtime::{
    Arch as CoreArch, FetchedTool, Os as CoreOs, Platform as CorePlatform, ProducedFile,
    ResolvedTool, ToolCacheEntry, ToolCacheKey, ToolOptions, ToolProvider, ToolResolveRequest,
    ToolSource,
};
use sha2::{Digest, Sha256};
use std::path::Path;
use tokio::io::AsyncReadExt;
use tracing::{debug, info};

use crate::cache::OciCache;

use crate::platform::Platform as OciPlatform;
use crate::registry::OciClient;

/// Tool provider that extracts binaries from OCI container images.
///
/// Configuration shape (from CUE `#Oci`):
///
/// ```cue
/// import "github.com/cuenv/cuenv/schema"
///
/// source: schema.#Oci & {
///     image: "ghcr.io/owner/image:{version}"
///     path:  "/usr/local/bin/tool"
/// }
/// ```
///
/// Both `image` and `path` support `{version}`, `{os}`, and `{arch}` template
/// variables, mirroring the URL and GitHub providers.
pub struct OciToolProvider {
    client: OciClient,
}

impl Default for OciToolProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl OciToolProvider {
    /// Create a new OCI tool provider.
    #[must_use]
    pub fn new() -> Self {
        Self {
            client: OciClient::new(),
        }
    }

    /// The cache entry for a resolved tool: one directory per image, path,
    /// version and platform. The binary lands at `<entry>/<binary_name>`, and
    /// the entry records the registry digest it was pulled at, so a tag that
    /// moved is pulled again and files of another image are never reused.
    fn cache_entry(resolved: &ResolvedTool, options: &ToolOptions) -> ToolCacheEntry {
        ToolCacheEntry::new(&ToolCacheKey {
            cache_root: &options.cache_dir(),
            name: &resolved.name,
            version: &resolved.version,
            platform: &resolved.platform.to_string(),
            source: &resolved.source,
        })
    }

    /// Translate a core platform to the OCI registry platform shape used by
    /// the lower-level [`OciClient`].
    fn to_oci_platform(platform: &CorePlatform) -> OciPlatform {
        let os = match platform.os {
            CoreOs::Darwin => "darwin",
            CoreOs::Linux => "linux",
        };
        let arch = match platform.arch {
            CoreArch::Arm64 => "arm64",
            CoreArch::X86_64 => "x86_64",
        };
        OciPlatform::new(os, arch)
    }

    /// Derive the binary's filesystem name from the path inside the image.
    fn binary_name_for(path: &str) -> &str {
        Path::new(path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("tool")
    }
}

#[async_trait]
impl ToolProvider for OciToolProvider {
    fn name(&self) -> &'static str {
        "oci"
    }

    fn description(&self) -> &'static str {
        "Extract binaries from OCI container images"
    }

    fn can_handle(&self, source: &ToolSource) -> bool {
        matches!(source, ToolSource::Oci { .. })
    }

    async fn resolve(&self, request: &ToolResolveRequest<'_>) -> Result<ResolvedTool> {
        let tool_name = request.tool_name;
        let version = request.version;
        let platform = request.platform;
        let config = request.config;

        let image_template = config
            .get("image")
            .and_then(|v| v.as_str())
            .ok_or_else(|| cuenv_core::Error::tool_resolution("Missing 'image' in OCI config"))?;
        let path_template = config
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or_else(|| cuenv_core::Error::tool_resolution("Missing 'path' in OCI config"))?;

        let image = platform.expand_template(image_template, version);
        let path = platform.expand_template(path_template, version);

        info!(%tool_name, %image, %version, %platform, "Resolving OCI tool");

        Ok(ResolvedTool {
            name: tool_name.to_string(),
            version: version.to_string(),
            platform: platform.clone(),
            source: ToolSource::Oci { image, path },
        })
    }

    async fn fetch(&self, resolved: &ResolvedTool, options: &ToolOptions) -> Result<FetchedTool> {
        let ToolSource::Oci { image, path } = &resolved.source else {
            return Err(cuenv_core::Error::tool_resolution(
                "OciToolProvider received non-OCI source".to_string(),
            ));
        };

        let binary_name = Self::binary_name_for(path);
        let oci_platform = Self::to_oci_platform(&resolved.platform);

        info!(
            tool = %resolved.name,
            %image,
            %path,
            "Fetching OCI tool"
        );

        // Resolve manifest digest for the requested platform.
        let resolved_image = self
            .client
            .resolve_digest(image, &oci_platform)
            .await
            .map_err(|e| {
                cuenv_core::Error::tool_resolution(format!(
                    "Failed to resolve OCI image '{image}': {e}"
                ))
            })?;

        let entry = Self::cache_entry(resolved, options);
        let final_path = entry.dir().join(binary_name);

        // A hit is this image's file, pulled at the digest the tag resolves to
        // now, still a regular executable file of the size it was recorded at.
        if !options.force_refetch
            && entry.cached_source_digest().as_deref() == Some(resolved_image.digest.as_str())
            && let Some(cached) = entry.cached_files()
            && let Some(cached_path) = cached.first()
        {
            debug!(?cached_path, "Tool already cached");
            let sha256 = compute_file_sha256(cached_path).await?;
            return Ok(FetchedTool {
                name: resolved.name.clone(),
                binary_path: cached_path.clone(),
                sha256,
            });
        }
        // Nothing of an earlier pull is trusted while this one changes files.
        entry.invalidate()?;

        // Pull layers via the shared blob cache and extract.
        let oci_cache = OciCache::default();
        oci_cache.ensure_dirs().map_err(|e| {
            cuenv_core::Error::tool_resolution(format!(
                "Failed to prepare OCI cache directories: {e}"
            ))
        })?;

        let layer_paths = self
            .client
            .pull_layers(&resolved_image, &oci_cache)
            .await
            .map_err(|e| {
                cuenv_core::Error::tool_resolution(format!(
                    "Failed to pull layers for '{image}': {e}"
                ))
            })?;

        if let Some(parent) = final_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        crate::extract::extract_from_layers(&layer_paths, path, &final_path).map_err(|e| {
            cuenv_core::Error::tool_resolution(format!(
                "Failed to extract '{path}' from '{image}': {e}"
            ))
        })?;

        ensure_executable(&final_path)?;
        entry.commit(
            &[ProducedFile {
                path: &final_path,
                executable: true,
            }],
            Some(&resolved_image.digest),
        )?;

        let sha256 = compute_file_sha256(&final_path).await?;
        info!(
            tool = %resolved.name,
            binary = ?final_path,
            %sha256,
            "Fetched OCI tool"
        );

        Ok(FetchedTool {
            name: resolved.name.clone(),
            binary_path: final_path,
            sha256,
        })
    }

    fn is_cached(&self, resolved: &ResolvedTool, options: &ToolOptions) -> bool {
        // The registry digest is not known without the network, so this
        // cannot say whether a moved tag would pull again; it says whether
        // this image's file, recorded by an earlier pull, is intact.
        matches!(resolved.source, ToolSource::Oci { .. })
            && Self::cache_entry(resolved, options).is_cached()
    }
}

/// Ensure a file is executable on Unix hosts.
fn ensure_executable(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(path)?.permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms)?;
    }
    let _ = path;
    Ok(())
}

/// Compute SHA256 hash of a file (lowercase hex, no algorithm prefix).
async fn compute_file_sha256(path: &Path) -> Result<String> {
    let mut file = tokio::fs::File::open(path).await?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 8192];

    loop {
        let n = file.read(&mut buffer).await?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }

    Ok(hex::encode(hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cuenv_tool_runtime::{Arch, Os, Platform};
    use std::path::PathBuf;
    use tempfile::TempDir;

    #[test]
    fn test_can_handle_oci_source() {
        let provider = OciToolProvider::new();
        let source = ToolSource::Oci {
            image: "ghcr.io/example/tool:1.0".to_string(),
            path: "/usr/bin/tool".to_string(),
        };
        assert!(provider.can_handle(&source));
    }

    #[test]
    fn test_cannot_handle_url_source() {
        let provider = OciToolProvider::new();
        let source = ToolSource::Url {
            url: "https://example.com/tool".to_string(),
            extract: vec![],
        };
        assert!(!provider.can_handle(&source));
    }

    #[test]
    fn test_provider_name_and_description() {
        let provider = OciToolProvider::new();
        assert_eq!(provider.name(), "oci");
        assert_ne!(provider.description(), "");
    }

    #[test]
    fn test_to_oci_platform_amd64_mapping() {
        let p = OciToolProvider::to_oci_platform(&Platform::new(Os::Linux, Arch::X86_64));
        // OciPlatform::to_oci_platform converts x86_64 -> amd64.
        assert_eq!(p.to_oci_platform(), "linux/amd64");

        let p = OciToolProvider::to_oci_platform(&Platform::new(Os::Darwin, Arch::Arm64));
        assert_eq!(p.to_oci_platform(), "darwin/arm64");
    }

    #[test]
    fn test_binary_name_for() {
        assert_eq!(
            OciToolProvider::binary_name_for("/usr/local/bin/weaver"),
            "weaver"
        );
        assert_eq!(OciToolProvider::binary_name_for("tool"), "tool");
        assert_eq!(OciToolProvider::binary_name_for("/bin/jq"), "jq");
    }

    #[tokio::test]
    async fn test_resolve_expands_templates_into_source() {
        let provider = OciToolProvider::new();
        let config = serde_json::json!({
            "type": "oci",
            "image": "ghcr.io/owner/{os}-{arch}:{version}",
            "path": "/opt/{os}/tool"
        });
        let platform = Platform::new(Os::Linux, Arch::Arm64);
        let request = ToolResolveRequest {
            tool_name: "demo",
            version: "9.9.9",
            platform: &platform,
            config: &config,
            token: None,
        };

        let resolved = provider.resolve(&request).await.unwrap();
        match resolved.source {
            ToolSource::Oci { image, path } => {
                assert_eq!(image, "ghcr.io/owner/linux-aarch64:9.9.9");
                assert_eq!(path, "/opt/linux/tool");
            }
            _ => panic!("expected OCI source"),
        }
    }

    #[tokio::test]
    async fn documentation_source_resolves_version_and_binary_path() {
        let provider = OciToolProvider::new();
        let config = serde_json::json!({
            "type": "oci",
            "image": "ghcr.io/owner/image:{version}",
            "path": "/usr/local/bin/tool"
        });
        let platform = Platform::new(Os::Linux, Arch::Arm64);
        let resolved = provider
            .resolve(&ToolResolveRequest {
                tool_name: "tool",
                version: "1.2.3",
                platform: &platform,
                config: &config,
                token: None,
            })
            .await
            .unwrap();

        match resolved.source {
            ToolSource::Oci { image, path } => {
                assert_eq!(image, "ghcr.io/owner/image:1.2.3");
                assert_eq!(path, "/usr/local/bin/tool");
            }
            _ => panic!("expected OCI source"),
        }
    }

    #[tokio::test]
    async fn test_resolve_requires_image_field() {
        let provider = OciToolProvider::new();
        let config = serde_json::json!({ "type": "oci", "path": "/bin/tool" });
        let platform = Platform::new(Os::Linux, Arch::X86_64);
        let request = ToolResolveRequest {
            tool_name: "demo",
            version: "1.0.0",
            platform: &platform,
            config: &config,
            token: None,
        };
        assert!(provider.resolve(&request).await.is_err());
    }

    #[tokio::test]
    async fn test_resolve_requires_path_field() {
        let provider = OciToolProvider::new();
        let config = serde_json::json!({ "type": "oci", "image": "ghcr.io/x/y:1" });
        let platform = Platform::new(Os::Linux, Arch::X86_64);
        let request = ToolResolveRequest {
            tool_name: "demo",
            version: "1.0.0",
            platform: &platform,
            config: &config,
            token: None,
        };
        assert!(provider.resolve(&request).await.is_err());
    }

    #[test]
    fn test_is_cached_false_when_cache_root_missing() {
        let provider = OciToolProvider::new();
        let temp = TempDir::new().unwrap();
        let options = ToolOptions::new().with_cache_dir(temp.path().join("does-not-exist"));
        let resolved = ResolvedTool {
            name: "tool".to_string(),
            version: "1.0".to_string(),
            platform: Platform::new(Os::Linux, Arch::Arm64),
            source: ToolSource::Oci {
                image: "ghcr.io/x/y:1".to_string(),
                path: "/usr/bin/tool".to_string(),
            },
        };
        assert!(!provider.is_cached(&resolved, &options));
    }

    fn oci_tool(image: &str, path: &str, platform: Platform) -> ResolvedTool {
        ResolvedTool {
            name: "tool".to_string(),
            version: "1.0".to_string(),
            platform,
            source: ToolSource::Oci {
                image: image.to_string(),
                path: path.to_string(),
            },
        }
    }

    fn pulled_like(resolved: &ResolvedTool, options: &ToolOptions, digest: &str) -> PathBuf {
        let entry = OciToolProvider::cache_entry(resolved, options);
        let binary = entry.dir().join("tool");
        std::fs::create_dir_all(entry.dir()).unwrap();
        std::fs::write(&binary, b"#!/bin/sh\n").unwrap();
        ensure_executable(&binary).unwrap();
        entry
            .commit(
                &[ProducedFile {
                    path: &binary,
                    executable: true,
                }],
                Some(digest),
            )
            .unwrap();
        binary
    }

    #[test]
    fn test_is_cached_true_when_this_image_was_pulled() {
        let provider = OciToolProvider::new();
        let temp = TempDir::new().unwrap();
        let options = ToolOptions::new().with_cache_dir(temp.path().to_path_buf());
        let resolved = oci_tool(
            "ghcr.io/x/y:1",
            "/usr/local/bin/tool",
            Platform::new(Os::Linux, Arch::Arm64),
        );
        assert!(!provider.is_cached(&resolved, &options));

        pulled_like(&resolved, &options, "sha256:abc");
        assert!(provider.is_cached(&resolved, &options));
        assert_eq!(
            OciToolProvider::cache_entry(&resolved, &options)
                .cached_source_digest()
                .as_deref(),
            Some("sha256:abc")
        );
    }

    #[test]
    fn a_binary_of_the_same_name_from_another_image_is_not_a_hit() {
        let provider = OciToolProvider::new();
        let temp = TempDir::new().unwrap();
        let options = ToolOptions::new().with_cache_dir(temp.path().to_path_buf());
        let arm = Platform::new(Os::Linux, Arch::Arm64);
        let pulled = oci_tool("ghcr.io/x/y:1", "/usr/local/bin/tool", arm.clone());
        pulled_like(&pulled, &options, "sha256:abc");

        // Another image, another path in the image and another platform are
        // each a different file, whatever its name.
        assert!(!provider.is_cached(
            &oci_tool("ghcr.io/other/image:1", "/usr/local/bin/tool", arm.clone()),
            &options
        ));
        assert!(!provider.is_cached(&oci_tool("ghcr.io/x/y:1", "/opt/tool", arm), &options));
        assert!(!provider.is_cached(
            &oci_tool(
                "ghcr.io/x/y:1",
                "/usr/local/bin/tool",
                Platform::new(Os::Linux, Arch::X86_64)
            ),
            &options
        ));
    }

    #[test]
    fn test_is_cached_false_when_the_binary_is_not_an_executable_file() {
        let provider = OciToolProvider::new();
        let temp = TempDir::new().unwrap();
        let options = ToolOptions::new().with_cache_dir(temp.path().to_path_buf());
        let resolved = oci_tool(
            "ghcr.io/x/y:1",
            "/usr/local/bin/tool",
            Platform::new(Os::Linux, Arch::Arm64),
        );
        let binary = pulled_like(&resolved, &options, "sha256:abc");

        std::fs::remove_file(&binary).unwrap();
        std::fs::create_dir(&binary).unwrap();
        assert!(!provider.is_cached(&resolved, &options));
    }

    #[test]
    fn test_is_cached_false_for_non_oci_source() {
        let provider = OciToolProvider::new();
        let temp = TempDir::new().unwrap();
        let options = ToolOptions::new().with_cache_dir(temp.path().to_path_buf());
        let resolved = ResolvedTool {
            name: "tool".to_string(),
            version: "1.0".to_string(),
            platform: Platform::new(Os::Linux, Arch::Arm64),
            source: ToolSource::Url {
                url: "https://example.com/tool".to_string(),
                extract: vec![],
            },
        };
        assert!(!provider.is_cached(&resolved, &options));
    }
}
